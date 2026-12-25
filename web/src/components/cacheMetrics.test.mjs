import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { cacheLabel, prefixLabel, speedLabel } from './cacheMetrics.ts';

describe('speedLabel', () => {
  it('shows the number and says how it is known', () => {
    assert.equal(speedLabel(42.5, 'estimated'), '42.5 tok/s (estimated)');
    assert.equal(speedLabel(42.5, 'whole_reply'), '42.5 tok/s (reported)');
    assert.equal(speedLabel(50, 'engine_reported'), '50 tok/s (reported)');
  });

  it('gives no label when the source is missing or unknown', () => {
    assert.equal(speedLabel(42.5), '42.5 tok/s');
    assert.equal(speedLabel(42.5, ''), '42.5 tok/s');
    assert.equal(speedLabel(42.5, 'something_else'), '42.5 tok/s');
  });
});

describe('cacheLabel', () => {
  it('returns "cache not reported" when cache_reported is false or omitted', () => {
    assert.equal(
      cacheLabel({ cached_tokens: 0, cache_hit_rate: 0, cache_reported: false }),
      'cache not reported',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 0, cache_hit_rate: 0 }),
      'cache not reported',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 500, cache_hit_rate: 0.8, cache_write_tokens: 100, cache_reported: false }),
      'cache not reported',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 500, cache_hit_rate: 0.8 }),
      'cache not reported',
    );
  });

  it('formats hit rate and read tokens when cache_reported is true without writes', () => {
    assert.equal(
      cacheLabel({ cached_tokens: 1200, cache_hit_rate: 0.75, cache_reported: true }),
      'cache 75% (1200 read)',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 1200, cache_hit_rate: 0.754, cache_reported: true }),
      'cache 75% (1200 read)',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 1200, cache_hit_rate: 0.756, cache_reported: true }),
      'cache 76% (1200 read)',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 0, cache_hit_rate: 0, cache_reported: true }),
      'cache 0% (0 read)',
    );
  });

  it('includes cache_write_tokens only when positive and omits ", 0 written"', () => {
    assert.equal(
      cacheLabel({
        cached_tokens: 400,
        cache_hit_rate: 0.5,
        cache_write_tokens: 150,
        cache_reported: true,
      }),
      'cache 50% (400 read, 150 written)',
    );
    assert.equal(
      cacheLabel({
        cached_tokens: 400,
        cache_hit_rate: 0.5,
        cache_write_tokens: 0,
        cache_reported: true,
      }),
      'cache 50% (400 read)',
    );
  });
});

describe('prefixLabel', () => {
  it('returns null for undefined, null, or missing status', () => {
    assert.equal(prefixLabel(undefined), null);
    assert.equal(prefixLabel(null), null);
    assert.equal(prefixLabel({}), null);
    assert.equal(prefixLabel({ status: null }), null);
    assert.equal(prefixLabel({ status: undefined }), null);
  });

  it('formats first_request and stable statuses', () => {
    assert.equal(prefixLabel({ status: 'first_request' }), 'prefix: first request');
    assert.equal(prefixLabel({ status: 'stable' }), 'prefix: reused');
  });

  it('formats diverged status with each known reason and 1-based message index', () => {
    const cases = [
      ['model_changed', 'model changed'],
      ['system_changed', 'instructions changed'],
      ['message_changed', 'an earlier message changed'],
      ['history_shortened', 'earlier messages were removed'],
    ];
    for (const [reason, text] of cases) {
      assert.equal(
        prefixLabel({ status: 'diverged', divergence_index: 2, reason }),
        `prefix changed at message 3 (${text})`,
      );
    }
  });

  it('formats divergence_index 0 as message 1 and omits index when absent', () => {
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: 0, reason: 'system_changed' }),
      'prefix changed at message 1 (instructions changed)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', reason: 'model_changed' }),
      'prefix changed (model changed)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: null, reason: 'history_shortened' }),
      'prefix changed (earlier messages were removed)',
    );
  });

  it('uses (unknown) for unknown, missing, or null reasons', () => {
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: 1, reason: 'something_else' }),
      'prefix changed at message 2 (unknown)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: 1 }),
      'prefix changed at message 2 (unknown)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', reason: null }),
      'prefix changed (unknown)',
    );
  });
});
