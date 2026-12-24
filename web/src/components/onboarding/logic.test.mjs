import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  DISMISS_KEY,
  EMPTY_STATE_PRESETS,
  ERROR_STATE_PRESETS,
  FORBIDDEN_TEXT,
  UNKNOWN_MODEL_TEXT,
  clampStep,
  classifyReadinessError,
  createInitialReadiness,
  getEmptyStatePreset,
  getErrorStatePreset,
  isOnboardingDismissed,
  nextStep,
  parseHealthResult,
  parseLocalOnlyResult,
  parseStartingModelResult,
  prevStep,
  resolveReadinessError,
  setOnboardingDismissed,
} from './logic.ts';

function memoryStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => {
      map.set(key, String(value));
    },
    removeItem: (key) => {
      map.delete(key);
    },
    _map: map,
  };
}

function throwingStorage() {
  return {
    getItem: () => {
      throw new Error('storage disabled');
    },
    setItem: () => {
      throw new Error('storage quota exceeded');
    },
    removeItem: () => {
      throw new Error('storage disabled');
    },
  };
}

describe('parseHealthResult', () => {
  it('treats 200 ok as reachable', () => {
    const res = parseHealthResult(200, true, { status: 'ok' });
    assert.equal(res.status, 'reachable');
    assert.match(res.detail, /ok/i);
  });

  it('handles 403 with exact plain-language message', () => {
    const res = parseHealthResult(403, false, { error: 'nope' });
    assert.equal(res.status, 'forbidden');
    assert.equal(res.detail, FORBIDDEN_TEXT);
  });

  it('treats 0 and 500 as unreachable', () => {
    assert.equal(parseHealthResult(0, false, null).status, 'unreachable');
    assert.equal(parseHealthResult(503, false, null).status, 'unreachable');
  });

  it('treats 401 as unreachable with sign-in message', () => {
    const res = parseHealthResult(401, false, null);
    assert.equal(res.status, 'unreachable');
    assert.match(res.detail, /signed in/i);
  });

  it('treats HTTP 200 with malformed JSON errorMessage as unreachable instead of ready', () => {
    const res = parseHealthResult(200, true, null, 'Malformed JSON response');
    assert.equal(res.status, 'unreachable');
    assert.equal(res.detail, 'Could not read gateway health response.');
  });
});

describe('parseLocalOnlyResult', () => {
  it('reads on and off booleans honestly', () => {
    assert.deepEqual(parseLocalOnlyResult(200, { enabled: true }), { status: 'on', label: 'On' });
    assert.deepEqual(parseLocalOnlyResult(200, { enabled: false }), { status: 'off', label: 'Off' });
  });

  it('reports env lock as locked by host', () => {
    assert.deepEqual(parseLocalOnlyResult(200, { enabled: true, source: 'env' }), {
      status: 'locked_by_host',
      label: 'Locked by host',
    });
  });

  it('handles 403 consistently', () => {
    assert.deepEqual(parseLocalOnlyResult(403, null), {
      status: 'forbidden',
      label: FORBIDDEN_TEXT,
    });
  });

  it('never fakes off or false on malformed JSON, empty objects, or unreachable errors', () => {
    for (const [status, body] of [
      [0, null],
      [500, null],
      [200, null],
      [200, 'bad'],
      [200, []],
      [200, {}],
      [200, { enabled: 0 }],
      [200, { enabled: 'false' }],
    ]) {
      const res = parseLocalOnlyResult(status, body);
      assert.equal(res.status, 'unknown');
      assert.equal(res.label, 'Unknown');
    }
  });
});

describe('parseStartingModelResult', () => {
  it('formats model id and runtime when present', () => {
    assert.deepEqual(
      parseStartingModelResult(200, { model: { source_runtime: 'ollama', model_id: 'qwen3:8b' } }),
      { status: 'ready', label: 'qwen3:8b (ollama)' },
    );
  });

  it('formats model id when runtime is empty', () => {
    assert.deepEqual(
      parseStartingModelResult(200, { model: { source_runtime: '', model_id: 'local-default' } }),
      { status: 'ready', label: 'local-default' },
    );
  });

  it('explains builtin fallback honestly', () => {
    const plain = parseStartingModelResult(200, { model: null });
    assert.equal(plain.status, 'builtin');
    assert.match(plain.label, /built-in/i);

    const detected = parseStartingModelResult(200, { model: null, local_models: true });
    assert.equal(detected.status, 'builtin');
    assert.match(detected.label, /detected models/i);
  });

  it('handles 403 with exact forbidden sentence', () => {
    assert.deepEqual(parseStartingModelResult(403, null), {
      status: 'forbidden',
      label: FORBIDDEN_TEXT,
    });
  });

  it('returns unknown label on 404, errors, or malformed JSON', () => {
    for (const [status, body] of [
      [404, null],
      [500, null],
      [0, null],
      [200, null],
      [200, {}],
      [200, { model: 'bad' }],
      [200, { model: { model_id: '   ' } }],
    ]) {
      assert.deepEqual(parseStartingModelResult(status, body), {
        status: 'unknown',
        label: UNKNOWN_MODEL_TEXT,
      });
    }
  });
});

describe('step navigation and readiness defaults', () => {
  it('clamps step indices within 0..2', () => {
    assert.equal(clampStep(-5), 0);
    assert.equal(clampStep(0), 0);
    assert.equal(clampStep(1), 1);
    assert.equal(clampStep(2), 2);
    assert.equal(clampStep(9), 2);
    assert.equal(clampStep(Number.NaN), 0);
  });

  it('steps forward and backward without overflowing', () => {
    assert.equal(prevStep(0), 0);
    assert.equal(nextStep(0), 1);
    assert.equal(nextStep(1), 2);
    assert.equal(nextStep(2), 2);
    assert.equal(prevStep(2), 1);
  });

  it('initializes readiness to checking (never false/off)', () => {
    const init = createInitialReadiness();
    assert.equal(init.gateway, 'checking');
    assert.equal(init.localOnly, 'checking');
    assert.equal(init.startingModel, 'checking');
    assert.equal(init.checkedAt, null);
  });
});

describe('dismissal storage helper', () => {
  it('persists only the single dismissal key', () => {
    const store = memoryStorage();
    assert.equal(isOnboardingDismissed(store), false);
    assert.equal(setOnboardingDismissed(true, store), true);
    assert.equal(isOnboardingDismissed(store), true);
    assert.deepEqual([...store._map.keys()], [DISMISS_KEY]);
    assert.equal(setOnboardingDismissed(false, store), true);
    assert.equal(isOnboardingDismissed(store), false);
  });

  it('fails safely when storage is unavailable or throws', () => {
    assert.equal(isOnboardingDismissed(null), false);
    assert.equal(setOnboardingDismissed(true, null), false);

    const bad = throwingStorage();
    assert.equal(isOnboardingDismissed(bad), false);
    assert.equal(setOnboardingDismissed(true, bad), false);
    assert.equal(setOnboardingDismissed(false, bad), false);
  });
});

describe('empty state presets', () => {
  const requiredKeys = [
    'chat',
    'projects',
    'artifacts',
    'images',
    'library',
    'scheduled',
    'agent',
    'code',
    'plugins',
    'voice',
  ];

  it('contains all 10 required presets with honest plain copy', () => {
    assert.deepEqual(Object.keys(EMPTY_STATE_PRESETS).sort(), [...requiredKeys].sort());
    const forbiddenCopy = /\b(upgrade|paywall|subscribe|subscription|credit card|free trial|premium plan|pro plan)\b/i;
    const jargonCopy = /\blocalStorage\b|\/api\/|\/v1\//i;

    for (const key of requiredKeys) {
      const preset = getEmptyStatePreset(key);
      assert.equal(preset.key, key);
      assert.ok(preset.icon.trim().length > 0, `${key} icon missing`);
      assert.ok(preset.title.trim().length > 0, `${key} title missing`);
      assert.ok(preset.description.trim().length > 0, `${key} description missing`);
      assert.equal(preset.role, 'status');
      const combined = `${preset.title} ${preset.description} ${preset.note ?? ''}`;
      assert.equal(forbiddenCopy.test(combined), false, `${key} should not contain paywall copy`);
      assert.equal(jargonCopy.test(combined), false, `${key} should not contain jargon or route paths`);
    }
  });
});

describe('error state presets', () => {
  const requiredErrorKeys = ['offline', 'forbidden', 'unreadable', 'timeout', 'not_available', 'stale'];

  it('contains all 6 required presets with honest titles, roles, and no jargon', () => {
    assert.deepEqual(Object.keys(ERROR_STATE_PRESETS).sort(), [...requiredErrorKeys].sort());
    const forbiddenCopy = /\b(upgrade|paywall|subscribe|subscription|credit card|free trial|premium plan|pro plan)\b/i;
    const jargonCopy = /\blocalStorage\b|\/api\/|\/v1\//i;

    assert.equal(ERROR_STATE_PRESETS.offline.title, "Can't reach Harness.");
    assert.equal(ERROR_STATE_PRESETS.offline.role, 'alert');
    assert.equal(ERROR_STATE_PRESETS.offline.primaryActionLabel, 'Retry');

    assert.equal(ERROR_STATE_PRESETS.forbidden.title, FORBIDDEN_TEXT);
    assert.equal(ERROR_STATE_PRESETS.forbidden.role, 'alert');

    assert.equal(ERROR_STATE_PRESETS.unreadable.title, 'Could not read this right now.');
    assert.equal(ERROR_STATE_PRESETS.unreadable.role, 'alert');
    assert.equal(ERROR_STATE_PRESETS.unreadable.primaryActionLabel, 'Retry');

    assert.equal(ERROR_STATE_PRESETS.timeout.title, 'That took too long to answer.');
    assert.equal(ERROR_STATE_PRESETS.timeout.role, 'alert');
    assert.equal(ERROR_STATE_PRESETS.timeout.primaryActionLabel, 'Retry');

    assert.equal(ERROR_STATE_PRESETS.not_available.title, 'Not available yet.');
    assert.equal(ERROR_STATE_PRESETS.not_available.role, 'status');
    assert.equal(ERROR_STATE_PRESETS.not_available.primaryActionLabel, 'Open the full layout');

    assert.equal(ERROR_STATE_PRESETS.stale.title, 'Showing an older copy.');
    assert.equal(ERROR_STATE_PRESETS.stale.role, 'status');
    assert.equal(ERROR_STATE_PRESETS.stale.primaryActionLabel, 'Refresh');

    for (const key of requiredErrorKeys) {
      const preset = getErrorStatePreset(key);
      assert.equal(preset.key, key);
      assert.ok(preset.icon.trim().length > 0, `${key} icon missing`);
      assert.ok(preset.title.trim().length > 0, `${key} title missing`);
      assert.ok(preset.description.trim().length > 0, `${key} description missing`);
      const combined = `${preset.title} ${preset.description} ${preset.note ?? ''}`;
      assert.equal(forbiddenCopy.test(combined), false, `${key} should not contain paywall copy`);
      assert.equal(jargonCopy.test(combined), false, `${key} should not contain jargon or route paths`);
    }
  });
});

describe('classifyReadinessError', () => {
  it('maps 403, timeout, offline, 5xx, and malformed responses honestly', () => {
    assert.equal(classifyReadinessError(403), 'forbidden');
    assert.equal(classifyReadinessError(403, 'Request timed out'), 'forbidden');
    assert.equal(classifyReadinessError(408), 'timeout');
    assert.equal(classifyReadinessError(504), 'timeout');
    assert.equal(classifyReadinessError(0, 'Request timed out'), 'timeout');
    assert.equal(classifyReadinessError(0, 'AbortError'), 'timeout');
    assert.equal(classifyReadinessError(0), 'offline');
    assert.equal(classifyReadinessError(0, 'Failed to fetch'), 'offline');
    assert.equal(classifyReadinessError(500), 'unreadable');
    assert.equal(classifyReadinessError(502, 'Bad gateway'), 'unreadable');
    assert.equal(classifyReadinessError(200, 'Malformed JSON response'), 'unreadable');
  });
});

describe('resolveReadinessError', () => {
  const okBase = {
    health: { status: 'reachable' },
    localOnly: { status: 'on' },
    startingModel: { status: 'ready' },
    healthRes: { status: 200 },
    localOnlyRes: { status: 200 },
    modelRes: { status: 200 },
  };

  it('returns null when all checks succeed', () => {
    assert.equal(resolveReadinessError(okBase), null);
  });

  it('reports unreadable when health returns HTTP 200 with malformed JSON', () => {
    assert.equal(
      resolveReadinessError({
        ...okBase,
        health: { status: 'unreachable' },
        healthRes: { status: 200, errorMessage: 'Malformed JSON response' },
      }),
      'unreadable',
    );
  });

  it('prioritizes 403 forbidden across any endpoint', () => {
    assert.equal(
      resolveReadinessError({
        ...okBase,
        localOnly: { status: 'forbidden' },
        healthRes: { status: 200, errorMessage: 'Malformed JSON response' },
      }),
      'forbidden',
    );
  });

  it('maps health timeout to timeout even when errorMessage is present', () => {
    assert.equal(
      resolveReadinessError({
        ...okBase,
        health: { status: 'unreachable' },
        healthRes: { status: 0, errorMessage: 'Request timed out' },
      }),
      'timeout',
    );
  });

  it('preserves secondary-endpoint status 0 as offline instead of unreadable', () => {
    assert.equal(
      resolveReadinessError({
        ...okBase,
        localOnlyRes: { status: 0, errorMessage: 'Failed to fetch' },
      }),
      'offline',
    );
    assert.equal(
      resolveReadinessError({
        ...okBase,
        modelRes: { status: 0, errorMessage: 'Failed to fetch' },
      }),
      'offline',
    );
  });
});
