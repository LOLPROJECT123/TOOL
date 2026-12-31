import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildChoiceRequest,
  formatBrier,
  formatPct,
  MAX_LABEL_CHARS,
  MAX_LABELS,
  parseCalibration,
  parseChoiceLabels,
  parseDecision,
} from './decideLogic.ts';

describe('parseChoiceLabels', () => {
  it('parses comma- and newline-separated labels and trims whitespace', () => {
    assert.deepEqual(parseChoiceLabels(' bug, feature\nquestion , , docs\n'), [
      'bug',
      'feature',
      'question',
      'docs',
    ]);
  });

  it('rejects empty input', () => {
    const res = parseChoiceLabels('   , \n  ');
    assert.ok('error' in res);
  });

  it('rejects fewer than 2 labels', () => {
    const res = parseChoiceLabels('only-one');
    assert.ok('error' in res);
  });

  it('rejects duplicate labels after trimming', () => {
    const res = parseChoiceLabels('alpha, beta, alpha ');
    assert.ok('error' in res);
    assert.match(res.error, /alpha/);
  });

  it('accepts exactly MAX_LABELS and rejects more than MAX_LABELS', () => {
    const exact = Array.from({ length: MAX_LABELS }, (_, i) => `label_${i}`).join(', ');
    const ok = parseChoiceLabels(exact);
    assert.ok(Array.isArray(ok));
    assert.equal(ok.length, MAX_LABELS);

    const tooMany = Array.from({ length: MAX_LABELS + 1 }, (_, i) => `label_${i}`).join('\n');
    const bad = parseChoiceLabels(tooMany);
    assert.ok('error' in bad);
  });

  it('accepts a label of exactly MAX_LABEL_CHARS and rejects longer', () => {
    const exactLabel = 'a'.repeat(MAX_LABEL_CHARS);
    const ok = parseChoiceLabels(`${exactLabel}, other`);
    assert.ok(Array.isArray(ok));
    assert.equal(ok[0].length, MAX_LABEL_CHARS);

    const tooLong = 'a'.repeat(MAX_LABEL_CHARS + 1);
    const bad = parseChoiceLabels(`${tooLong}, other`);
    assert.ok('error' in bad);
  });
});

describe('buildChoiceRequest', () => {
  it('builds the exact POST /api/decide choice body shape', () => {
    const labels = ['urgent', 'later'];
    const req = buildChoiceRequest('Check this out', labels);
    assert.deepEqual(req, {
      input: 'Check this out',
      choice: {
        labels: ['urgent', 'later'],
      },
    });
    // Returns a copy of labels so external mutation cannot alter the request.
    labels.push('mutated');
    assert.deepEqual(req.choice.labels, ['urgent', 'later']);
  });
});

describe('parseCalibration', () => {
  it('parses a valid calibration payload with enough=true', () => {
    const raw = {
      n: 32,
      enough: true,
      min_n: 30,
      brier: 0.142,
      bins: [
        { lo: 0.0, hi: 0.1, n: 0, stated: null, observed: null },
        { lo: 0.8, hi: 0.9, n: 12, stated: 0.85, observed: 0.75 },
      ],
      message: null,
      p_source: 'model-stated',
    };
    assert.deepEqual(parseCalibration(raw), raw);
  });

  it('parses a valid calibration payload with enough=false', () => {
    const raw = {
      n: 5,
      enough: false,
      min_n: 30,
      brier: null,
      bins: [{ lo: 0.5, hi: 0.6, n: 5, stated: 0.55, observed: 0.6 }],
      message: 'Not enough answers yet',
      p_source: 'model-stated',
    };
    assert.deepEqual(parseCalibration(raw), raw);
  });

  it('returns null for malformed payloads', () => {
    assert.equal(parseCalibration(null), null);
    assert.equal(parseCalibration([]), null);
    assert.equal(parseCalibration({}), null);
    assert.equal(
      parseCalibration({
        n: '30',
        enough: true,
        min_n: 30,
        brier: 0.2,
        bins: [],
        message: null,
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseCalibration({
        n: 30,
        enough: true,
        min_n: 30,
        brier: Number.NaN,
        bins: [],
        message: null,
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseCalibration({
        n: 1,
        enough: false,
        min_n: 30,
        brier: null,
        bins: [{ lo: 0, hi: 0.1, n: -1, stated: null, observed: null }],
        message: 'Not enough answers yet',
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseCalibration({
        n: 1,
        enough: false,
        min_n: 30,
        brier: null,
        bins: [],
        message: 'Not enough answers yet',
        p_source: '',
      }),
      null,
    );
    assert.equal(
      parseCalibration({
        n: 1,
        enough: false,
        min_n: 30,
        brier: null,
        bins: [],
        message: 123,
        p_source: 'model-stated',
      }),
      null,
    );
  });
});

describe('formatBrier', () => {
  it('formats null as Not enough answers yet and numbers to 3 decimal places', () => {
    assert.equal(formatBrier(null), 'Not enough answers yet');
    assert.equal(formatBrier(0), '0.000');
    assert.equal(formatBrier(0.25), '0.250');
    assert.equal(formatBrier(0.12345), '0.123');
  });
});

describe('formatPct', () => {
  it('formats null as em dash and numbers as rounded percentages', () => {
    assert.equal(formatPct(null), '—');
    assert.equal(formatPct(0), '0%');
    assert.equal(formatPct(0.846), '85%');
    assert.equal(formatPct(1), '100%');
  });
});

describe('parseDecision', () => {
  it('parses a valid choice answer', () => {
    const raw = {
      id: 'dec_abc123',
      value: 'bug',
      p_null: 0.15,
      abstained: false,
      abstain_reason: null,
      latency_ms: 42,
      provider: 'ollama',
      model: 'local-small',
      p_source: 'model-stated',
    };
    assert.deepEqual(parseDecision(raw), raw);
  });

  it('parses a valid abstained answer with null latency_ms', () => {
    const raw = {
      id: 'dec_def456',
      value: null,
      p_null: 0.8,
      abstained: true,
      abstain_reason: 'unsure',
      provider: 'ollama',
      model: 'local-small',
      p_source: 'model-stated',
    };
    assert.deepEqual(parseDecision(raw), {
      ...raw,
      latency_ms: null,
    });
  });

  it('returns null for malformed or missing fields', () => {
    assert.equal(parseDecision(null), null);
    assert.equal(parseDecision([]), null);
    assert.equal(parseDecision({}), null);
    assert.equal(
      parseDecision({
        id: '',
        value: 'bug',
        p_null: 0.1,
        abstained: false,
        abstain_reason: null,
        latency_ms: 10,
        provider: 'ollama',
        model: 'local-small',
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseDecision({
        id: 'dec_1',
        value: 123,
        p_null: 0.1,
        abstained: false,
        abstain_reason: null,
        latency_ms: 10,
        provider: 'ollama',
        model: 'local-small',
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseDecision({
        id: 'dec_1',
        value: 'bug',
        p_null: Number.NaN,
        abstained: false,
        abstain_reason: null,
        latency_ms: 10,
        provider: 'ollama',
        model: 'local-small',
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseDecision({
        id: 'dec_1',
        value: 'bug',
        p_null: 0.1,
        abstained: 'no',
        abstain_reason: null,
        latency_ms: 10,
        provider: 'ollama',
        model: 'local-small',
        p_source: 'model-stated',
      }),
      null,
    );
    assert.equal(
      parseDecision({
        id: 'dec_1',
        value: 'bug',
        p_null: 0.1,
        abstained: false,
        abstain_reason: null,
        latency_ms: 'fast',
        provider: 'ollama',
        model: 'local-small',
        p_source: 'model-stated',
      }),
      null,
    );
  });
});
