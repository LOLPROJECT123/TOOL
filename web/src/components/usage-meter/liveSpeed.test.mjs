import assert from 'node:assert/strict';
import test from 'node:test';
import { compactSummary } from './format.ts';
import {
  BYTES_PER_ESTIMATED_TOKEN,
  estimateLiveTokPerSec,
  formatLiveSpeed,
  MAX_SANE_LIVE_TOK_PER_SEC,
  MIN_LIVE_CHARS,
  MIN_LIVE_ELAPSED_MS,
} from './liveSpeed.ts';

function makeMeterResponse(lastReplySpeed = { kind: 'estimated', value: 18.5, unit: 'tokens_per_second' }) {
  return {
    session_id: 'chat-1',
    generated_at: '2026-12-30T15:00:00Z',
    context: {
      provider: 'anthropic',
      model: 'claude-sonnet-4',
      model_is_last_request: true,
      used: { kind: 'exact', value: 1200, unit: 'tokens' },
      total: { kind: 'estimated', value: 200000, unit: 'tokens' },
      percent: { kind: 'estimated', value: 0.6, unit: 'percent' },
    },
    speed: { last_reply: lastReplySpeed },
    money: {
      currency: 'USD',
      chat: { no_cost: false, spent: { kind: 'unknown', unit: 'USD' }, providers: [] },
      today: { no_cost: false, spent: { kind: 'unknown', unit: 'USD' }, providers: [] },
      all_time: { no_cost: false, spent: { kind: 'unknown', unit: 'USD' }, providers: [] },
    },
    balances: [],
    plans: [],
  };
}

test('estimateLiveTokPerSec returns null when elapsed time is below threshold', () => {
  const text = 'a'.repeat(MIN_LIVE_CHARS);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 1000, nowMs: 1000 }), null);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 1000, nowMs: 1000 + MIN_LIVE_ELAPSED_MS - 1 }), null);
  assert.ok(estimateLiveTokPerSec({ text, firstChunkMs: 1000, nowMs: 1000 + MIN_LIVE_ELAPSED_MS }) !== null);
});

test('estimateLiveTokPerSec returns null when text is shorter than MIN_LIVE_CHARS', () => {
  const text = 'a'.repeat(MIN_LIVE_CHARS - 1);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 0, nowMs: 1000 }), null);
});

test('estimateLiveTokPerSec returns null on clock rollback', () => {
  const text = 'a'.repeat(MIN_LIVE_CHARS);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 2000, nowMs: 1500 }), null);
});

test('estimateLiveTokPerSec returns null on NaN or Infinity inputs', () => {
  const text = 'a'.repeat(MIN_LIVE_CHARS);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: Number.NaN, nowMs: 1000 }), null);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 0, nowMs: Number.NaN }), null);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 0, nowMs: Number.POSITIVE_INFINITY }), null);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: Number.NEGATIVE_INFINITY, nowMs: 1000 }), null);
});

test('estimateLiveTokPerSec returns null for extreme rates above MAX_SANE_LIVE_TOK_PER_SEC', () => {
  const bytesNeeded = (MAX_SANE_LIVE_TOK_PER_SEC + 1) * BYTES_PER_ESTIMATED_TOKEN;
  const text = 'a'.repeat(bytesNeeded);
  assert.equal(estimateLiveTokPerSec({ text, firstChunkMs: 0, nowMs: 1000 }), null);
});

test('estimateLiveTokPerSec uses UTF-8 byte length rather than JS string length', () => {
  // Each '€' is 1 UTF-16 code unit in JS .length, but 3 UTF-8 bytes.
  const text = '€'.repeat(20); // length 20, byteLength 60
  const rate = estimateLiveTokPerSec({ text, firstChunkMs: 0, nowMs: 1000 });
  const expected = 60 / BYTES_PER_ESTIMATED_TOKEN; // 15 tok/s
  assert.equal(rate, expected);
  assert.notEqual(rate, text.length / BYTES_PER_ESTIMATED_TOKEN);
});

test('formatLiveSpeed formats < 100 with one decimal, >= 100 as integer, and rejects invalid values', () => {
  assert.equal(formatLiveSpeed(42.34), '~42.3 tok/s (live est.)');
  assert.equal(formatLiveSpeed(99.94), '~99.9 tok/s (live est.)');
  assert.equal(formatLiveSpeed(99.96), '~100 tok/s (live est.)');
  assert.equal(formatLiveSpeed(100), '~100 tok/s (live est.)');
  assert.equal(formatLiveSpeed(142.7), '~143 tok/s (live est.)');
  assert.equal(formatLiveSpeed(0.04), null);
  assert.equal(formatLiveSpeed(0.05), '~0.1 tok/s (live est.)');
  assert.equal(formatLiveSpeed(null), null);
  assert.equal(formatLiveSpeed(undefined), null);
  assert.equal(formatLiveSpeed(0), null);
  assert.equal(formatLiveSpeed(-5), null);
  assert.equal(formatLiveSpeed(Number.NaN), null);
  assert.equal(formatLiveSpeed(Number.POSITIVE_INFINITY), null);
  assert.equal(formatLiveSpeed(MAX_SANE_LIVE_TOK_PER_SEC + 1), null);
});

test('compactSummary shows live speed only while sending with a valid liveTokPerSec', () => {
  const data = makeMeterResponse();

  const sendingSummary = compactSummary(data, undefined, { sending: true, liveTokPerSec: 42.34 });
  assert.deepEqual(
    sendingSummary.pills.find((p) => p.id === 'speed'),
    {
      id: 'speed',
      text: '~42.3 tok/s (live est.)',
      kind: 'estimated',
      srKind: 'Estimated',
      title: 'Live streaming speed: ~42.3 tok/s (live est.), counted by this page since the first words',
    },
  );

  const idleSummary = compactSummary(data, undefined, { sending: false, liveTokPerSec: 42.34 });
  assert.equal(idleSummary.pills.find((p) => p.id === 'speed')?.text, 'est. 18.5 tok/s');

  const omittedSummary = compactSummary(data);
  assert.equal(omittedSummary.pills.find((p) => p.id === 'speed')?.text, 'est. 18.5 tok/s');

  const invalidLiveSummary = compactSummary(data, undefined, { sending: true, liveTokPerSec: null });
  assert.equal(invalidLiveSummary.pills.find((p) => p.id === 'speed')?.text, 'est. 18.5 tok/s');

  const nullDataSending = compactSummary(null, undefined, { sending: true, liveTokPerSec: 25 });
  assert.deepEqual(nullDataSending, {
    ring: null,
    ringKind: 'unknown',
    pills: [
      {
        id: 'speed',
        text: '~25.0 tok/s (live est.)',
        kind: 'estimated',
        srKind: 'Estimated',
        title: 'Live streaming speed: ~25.0 tok/s (live est.), counted by this page since the first words',
      },
    ],
    hasAnyKnown: true,
  });

  const nullDataIdle = compactSummary(null, undefined, { sending: false, liveTokPerSec: 25 });
  assert.deepEqual(nullDataIdle, { ring: null, ringKind: 'unknown', pills: [], hasAnyKnown: false });
});
