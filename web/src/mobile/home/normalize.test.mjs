import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  normalizeDiscovery,
  normalizeEvents,
  normalizeSessions,
  parseInboxLanes,
  parseLocalOnlyPut,
  privacyShortLabel,
  replyMarks,
} from './normalize.ts';

describe('parseLocalOnlyPut', () => {
  it('parses valid boolean enabled payloads and optional strings', () => {
    assert.deepEqual(parseLocalOnlyPut({ enabled: true, source: 'env', error: 'locked' }), {
      enabled: true,
      source: 'env',
      error: 'locked',
    });
    assert.deepEqual(parseLocalOnlyPut({ enabled: false }), {
      enabled: false,
      source: null,
      error: null,
    });
  });

  it('fails closed (enabled: null) for malformed or non-boolean payloads', () => {
    for (const bad of [{}, null, undefined, [], 'true', 1, { enabled: 'false' }, { enabled: 0 }, { enabled: null }]) {
      const parsed = parseLocalOnlyPut(bad);
      assert.equal(parsed.enabled, null, `expected null enabled for ${JSON.stringify(bad)}`);
    }
  });

  it('guards non-string, empty, and whitespace source and error fields', () => {
    assert.deepEqual(parseLocalOnlyPut({ enabled: true, source: 123, error: { msg: 'x' } }), {
      enabled: true,
      source: null,
      error: null,
    });
    assert.deepEqual(parseLocalOnlyPut({ enabled: true, source: '', error: '   ' }), {
      enabled: true,
      source: null,
      error: null,
    });
  });
});

describe('normalizeDiscovery', () => {
  it('returns null for non-object inputs', () => {
    for (const bad of [null, undefined, [], 'ok', 42, false]) {
      assert.equal(normalizeDiscovery(bad), null);
    }
  });

  it('treats an answer without a list as unreadable, not as no models', () => {
    assert.equal(normalizeDiscovery({}), null);
    assert.equal(normalizeDiscovery({ local_models: null }), null);
    assert.equal(normalizeDiscovery({ local_models: 'bad' }), null);
    assert.deepEqual(normalizeDiscovery({ local_models: [] })?.local_models, []);
  });

  it('filters out invalid local_models rows while preserving valid ones', () => {
    const valid = { name: 'Qwen', source_runtime: 'ollama', quant: 'Q4_K_M' };
    const result = normalizeDiscovery({
      local_models: [
        null,
        undefined,
        [],
        'str',
        { name: 123, source_runtime: 'ollama' },
        { name: 'MissingRuntime' },
        valid,
      ],
    });
    assert.deepEqual(result?.local_models, [valid]);
  });
});

describe('normalizeSessions', () => {
  it('returns null when input is not an array', () => {
    for (const bad of [null, undefined, {}, 'sessions', 0]) {
      assert.equal(normalizeSessions(bad), null);
    }
  });

  it('filters invalid rows and coerces non-string display fields', () => {
    const result = normalizeSessions([
      null,
      undefined,
      [],
      { id: '' },
      { id: '   ' },
      { id: 123 },
      { id: 's1', title: 'Hello', model_id: 'm1', privacy_class: 'local_only' },
      { id: 's2', title: null, model_id: 99, privacy_class: undefined },
    ]);
    assert.equal(result?.length, 2);
    assert.equal(result?.[0].id, 's1');
    assert.equal(result?.[0].title, 'Hello');
    assert.equal(result?.[0].model_id, 'm1');
    assert.equal(result?.[0].privacy_class, 'local_only');
    assert.equal(result?.[1].id, 's2');
    assert.equal(result?.[1].title, 'Untitled');
    assert.equal(result?.[1].model_id, '');
    assert.equal(result?.[1].privacy_class, '');
  });
});

describe('normalizeEvents', () => {
  it('returns null when input is not an array', () => {
    for (const bad of [null, undefined, {}, 'events', 42]) {
      assert.equal(normalizeEvents(bad), null);
    }
  });

  it('filters out non-objects and rows without string id', () => {
    const ev = { id: 'e1', payload: { text: 'hi' } };
    assert.deepEqual(normalizeEvents([null, undefined, [], { id: 1 }, {}, ev]), [ev]);
  });
});

describe('parseInboxLanes', () => {
  it('parses valid finite non-negative waiting and working counts', () => {
    assert.deepEqual(
      parseInboxLanes({
        lanes: [
          { key: 'waiting', count: 0 },
          { key: 'working', count: 3 },
          { key: 'other', count: 99 },
        ],
      }),
      { waiting: 0, working: 3 },
    );
  });

  it('returns null for missing lanes, non-arrays, NaN, Infinity, negative, or non-number counts', () => {
    for (const bad of [
      null,
      undefined,
      [],
      {},
      { lanes: 'bad' },
      { lanes: [null] },
      { lanes: [{ key: 'waiting', count: 1 }] },
      { lanes: [{ key: 'waiting', count: NaN }, { key: 'working', count: 0 }] },
      { lanes: [{ key: 'waiting', count: Infinity }, { key: 'working', count: 0 }] },
      { lanes: [{ key: 'waiting', count: -1 }, { key: 'working', count: 0 }] },
      { lanes: [{ key: 'waiting', count: '1' }, { key: 'working', count: 0 }] },
      { lanes: [{ key: 'waiting', count: 1.5 }, { key: 'working', count: 0 }] },
      { lanes: [{ key: 'waiting', count: 2 ** 53 }, { key: 'working', count: 0 }] },
      { lanes: [{ key: 'waiting', count: 0 }, { key: 'working', count: 0.5 }] },
    ]) {
      assert.equal(parseInboxLanes(bad), null, `expected null for ${String(bad)}`);
    }
  });
});

describe('privacyShortLabel', () => {
  it('maps known privacy classes and falls back to Privacy unknown', () => {
    assert.equal(privacyShortLabel('local_only'), 'Local');
    assert.equal(privacyShortLabel('fleet'), 'Linked devices');
    assert.equal(privacyShortLabel('self_hosted'), 'My computers');
    assert.equal(privacyShortLabel('api_ok'), 'API OK');
    for (const unknown of [undefined, null, '', 123, 'other']) {
      assert.equal(privacyShortLabel(unknown), 'Privacy unknown');
    }
  });
});

describe('replyMarks', () => {
  const cut = 'Cut off · reached the length limit';
  const stopped = 'Stopped early · tokens and cost not reported';

  it('marks a cut off reply, also a copied one without metrics', () => {
    assert.deepEqual(replyMarks({ metrics: { cut_off: true } }), [cut]);
    assert.deepEqual(replyMarks({ cut_off: true }), [cut]);
    assert.deepEqual(replyMarks({ cut_off: true, metrics: { cut_off: true } }), [cut]);
  });

  it('marks a stopped reply', () => {
    assert.deepEqual(replyMarks({ stopped_early: true }), [stopped]);
    assert.deepEqual(replyMarks({ stopped_early: true, cut_off: true }), [stopped, cut]);
  });

  it('says nothing for a finished reply or no payload', () => {
    for (const payload of [{}, { cut_off: false, metrics: { cut_off: false } }, { metrics: null }, null, undefined, 'x']) {
      assert.deepEqual(replyMarks(payload), []);
    }
  });

  it('says what was shortened before sending, after how the reply ended', () => {
    const shortened = { messages: 1, current_message_long: false };
    const words = 'Sent shortened, to fit the window TOOL counts with: 1 earlier message or tool result';
    assert.deepEqual(replyMarks({ shortened }), [words]);
    assert.deepEqual(replyMarks({ cut_off: true, shortened }), [cut, words]);
  });
});
