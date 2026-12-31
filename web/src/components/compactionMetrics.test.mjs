import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  compactionSummaryLine,
  formatCompressionRatio,
  formatMetricsTokenChange,
  formatTokensDelta,
  parseCompactionMetrics,
} from './compactionMetrics.ts';

function validPayload(overrides = {}) {
  return {
    session_id: 'sess-1',
    total_snapshots: 3,
    active_snapshots: 2,
    restored_snapshots: 1,
    total_events_compacted: 14,
    total_blobs_stored: 16,
    total_bytes_offloaded: 48120,
    snapshots_with_token_counts: 2,
    tokens_before_total: 4000,
    tokens_after_total: 1200,
    tokens_saved_total: 2800,
    compression_ratio: 0.3,
    edited_summaries_count: 1,
    reconciled: true,
    ...overrides,
  };
}

describe('parseCompactionMetrics', () => {
  it('parses a valid payload faithfully', () => {
    const input = validPayload();
    const parsed = parseCompactionMetrics(input);
    assert.deepEqual(parsed, input);
  });

  it('allows null compression_ratio and negative tokens_saved_total', () => {
    const input = validPayload({
      tokens_before_total: 500,
      tokens_after_total: 750,
      tokens_saved_total: -250,
      compression_ratio: null,
      edited_summaries_count: 0,
      reconciled: false,
    });
    const parsed = parseCompactionMetrics(input);
    assert.deepEqual(parsed, input);
  });

  it('allows an empty zero-snapshot session', () => {
    const input = validPayload({
      total_snapshots: 0,
      active_snapshots: 0,
      restored_snapshots: 0,
      total_events_compacted: 0,
      total_blobs_stored: 0,
      total_bytes_offloaded: 0,
      snapshots_with_token_counts: 0,
      tokens_before_total: 0,
      tokens_after_total: 0,
      tokens_saved_total: 0,
      compression_ratio: null,
      edited_summaries_count: 0,
      reconciled: true,
    });
    assert.deepEqual(parseCompactionMetrics(input), input);
  });

  it('returns null for non-objects and arrays', () => {
    for (const raw of [null, undefined, 0, 'metrics', true, []]) {
      assert.equal(parseCompactionMetrics(raw), null);
    }
  });

  it('returns null when any required field is missing', () => {
    const keys = Object.keys(validPayload());
    for (const key of keys) {
      const broken = validPayload();
      delete broken[key];
      assert.equal(parseCompactionMetrics(broken), null, `missing ${key}`);
    }
  });

  it('returns null for invalid session_id or reconciled flag', () => {
    assert.equal(parseCompactionMetrics(validPayload({ session_id: '' })), null);
    assert.equal(parseCompactionMetrics(validPayload({ session_id: 123 })), null);
    assert.equal(parseCompactionMetrics(validPayload({ reconciled: 'true' })), null);
    assert.equal(parseCompactionMetrics(validPayload({ reconciled: 1 })), null);
  });

  it('returns null for negative, float, NaN, Infinity, or string counts', () => {
    const countFields = [
      'total_snapshots',
      'active_snapshots',
      'restored_snapshots',
      'total_events_compacted',
      'total_blobs_stored',
      'total_bytes_offloaded',
      'snapshots_with_token_counts',
      'tokens_before_total',
      'tokens_after_total',
      'edited_summaries_count',
    ];
    for (const field of countFields) {
      for (const bad of [-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, '2', null]) {
        assert.equal(
          parseCompactionMetrics(validPayload({ [field]: bad })),
          null,
          `${field}=${String(bad)}`,
        );
      }
    }
  });

  it('returns null for non-integer or non-finite tokens_saved_total', () => {
    for (const bad of [1.25, -0.5, Number.NaN, Number.NEGATIVE_INFINITY, '100', null]) {
      assert.equal(parseCompactionMetrics(validPayload({ tokens_saved_total: bad })), null);
    }
  });

  it('allows zero compression_ratio when tokens_before_total > 0 and tokens_after_total == 0', () => {
    const input = validPayload({
      tokens_before_total: 1000,
      tokens_after_total: 0,
      tokens_saved_total: 1000,
      compression_ratio: 0,
    });
    assert.deepEqual(parseCompactionMetrics(input), input);
  });

  it('returns null for invalid compression_ratio values', () => {
    for (const bad of [-0.25, Number.NaN, Number.POSITIVE_INFINITY, '0.3', undefined]) {
      assert.equal(parseCompactionMetrics(validPayload({ compression_ratio: bad })), null);
    }
  });
});

describe('formatTokensDelta', () => {
  it('distinguishes saved, unchanged, and grew', () => {
    assert.equal(formatTokensDelta(2800), `Saved ${(2800).toLocaleString()} tokens`);
    assert.equal(formatTokensDelta(0), 'No net token change');
    assert.equal(formatTokensDelta(-250), 'Grew by 250 tokens');
  });
});

describe('formatCompressionRatio', () => {
  it('formats null, zero, and positive finite ratios honestly', () => {
    assert.equal(formatCompressionRatio(null), 'Not enough data');
    assert.equal(formatCompressionRatio(0), '0.00x');
    assert.equal(formatCompressionRatio(0.3), '0.30x');
    assert.equal(formatCompressionRatio(1.256), '1.26x');
  });
});

describe('formatMetricsTokenChange', () => {
  it('distinguishes no active token counts and unrecorded token counts from zero net change', () => {
    const restoredOnly = parseCompactionMetrics(
      validPayload({
        total_snapshots: 2,
        active_snapshots: 0,
        restored_snapshots: 2,
        snapshots_with_token_counts: 0,
        tokens_before_total: 0,
        tokens_after_total: 0,
        tokens_saved_total: 0,
        compression_ratio: null,
      }),
    );
    assert.equal(formatMetricsTokenChange(restoredOnly), 'No active token counts');
    assert.equal(
      compactionSummaryLine(restoredOnly),
      '2 compactions (0 active, 2 restored, 1 owner-edited) · reconciled · No active token counts',
    );

    const activeUnrecorded = parseCompactionMetrics(
      validPayload({
        total_snapshots: 1,
        active_snapshots: 1,
        restored_snapshots: 0,
        snapshots_with_token_counts: 0,
        tokens_before_total: 0,
        tokens_after_total: 0,
        tokens_saved_total: 0,
        compression_ratio: null,
        edited_summaries_count: 0,
      }),
    );
    assert.equal(formatMetricsTokenChange(activeUnrecorded), 'Token counts not recorded');
    assert.equal(
      compactionSummaryLine(activeUnrecorded),
      '1 compaction (1 active, 0 restored) · reconciled · Token counts not recorded',
    );
  });

  it('delegates to formatTokensDelta when token counts are recorded', () => {
    const m = parseCompactionMetrics(validPayload({ tokens_saved_total: 0 }));
    assert.equal(formatMetricsTokenChange(m), 'No net token change');
  });
});

describe('compactionSummaryLine', () => {
  it('summarizes zero compactions concisely', () => {
    const m = parseCompactionMetrics(
      validPayload({
        total_snapshots: 0,
        active_snapshots: 0,
        restored_snapshots: 0,
        edited_summaries_count: 0,
        tokens_saved_total: 0,
        compression_ratio: null,
      }),
    );
    assert.equal(compactionSummaryLine(m), 'No compactions recorded in this chat.');
  });

  it('includes counts, owner-edited summaries, reconciliation state, and token delta', () => {
    const m = parseCompactionMetrics(validPayload());
    assert.equal(
      compactionSummaryLine(m),
      `3 compactions (2 active, 1 restored, 1 owner-edited) · reconciled · Saved ${(2800).toLocaleString()} tokens`,
    );
  });

  it('uses singular wording and omits owner-edited when zero', () => {
    const m = parseCompactionMetrics(
      validPayload({
        total_snapshots: 1,
        active_snapshots: 1,
        restored_snapshots: 0,
        edited_summaries_count: 0,
        tokens_saved_total: -120,
        reconciled: false,
      }),
    );
    assert.equal(
      compactionSummaryLine(m),
      '1 compaction (1 active, 0 restored) · not reconciled · Grew by 120 tokens',
    );
  });
});
