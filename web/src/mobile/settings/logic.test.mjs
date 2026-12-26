import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  formatCount,
  formatTimestamp,
  formatTraceSummary,
  formatUsd,
  humanizeScope,
  localOnlyStateLabel,
  mergeBudgetSummary,
  normalizeHealth,
  normalizeLocalOnly,
  normalizePrincipals,
  normalizeSpendSummary,
  normalizeTraceStatus,
  normalizeVersion,
  summarizePrincipals,
  traceStateLabel,
} from './logic.ts';

describe('formatters never turn unreadable values into 0', () => {
  it('formats USD honestly', () => {
    assert.equal(formatUsd(null), 'Unreadable');
    assert.equal(formatUsd(Number.NaN), 'Unreadable');
    assert.equal(formatUsd(Number.POSITIVE_INFINITY), 'Unreadable');
    assert.equal(formatUsd(0), '$0.00');
    assert.equal(formatUsd(0.0025), '$0.0025');
    assert.equal(formatUsd(5), '$5.00');
  });

  it('formats counts honestly', () => {
    assert.equal(formatCount(null), 'Unreadable');
    assert.equal(formatCount(Number.NaN), 'Unreadable');
    assert.equal(formatCount(42.4), '42');
    assert.equal(formatCount(0), '0');
  });

  it('formats timestamps honestly', () => {
    assert.equal(formatTimestamp(null), 'Unknown');
    assert.equal(formatTimestamp(0), 'Unknown');
    assert.equal(formatTimestamp(-10), 'Unknown');
    assert.notEqual(formatTimestamp(1700000000), 'Unknown');
  });
});

describe('local-only read-only state labels', () => {
  it('normalizes valid db and env responses', () => {
    const env = normalizeLocalOnly({
      enabled: true,
      source: 'env',
      env_var: 'HARNESS_LOCAL_ONLY',
      note: 'Locked',
    });
    assert.deepEqual(env, {
      enabled: true,
      source: 'env',
      envVar: 'HARNESS_LOCAL_ONLY',
      note: 'Locked',
      lockedByEnv: true,
    });

    const db = normalizeLocalOnly({ enabled: false, source: null, env_var: 'HARNESS_LOCAL_ONLY', note: '' });
    assert.equal(db?.lockedByEnv, false);
    assert.equal(db?.enabled, false);
  });

  it('rejects malformed payloads', () => {
    assert.equal(normalizeLocalOnly(null), null);
    assert.equal(normalizeLocalOnly({ enabled: 'yes' }), null);
    assert.equal(normalizeLocalOnly([]), null);
  });

  it('shows Unknown instead of Off when unreadable or missing', () => {
    assert.equal(localOnlyStateLabel(null, false), 'Unknown — treating as on');
    assert.equal(localOnlyStateLabel(null, true), 'Unknown — treating as on');
    assert.equal(localOnlyStateLabel(null, false), 'Unknown — treating as on');
    assert.equal(localOnlyStateLabel(normalizeLocalOnly({ enabled: false }), false), 'Off');
    assert.equal(localOnlyStateLabel(normalizeLocalOnly({ enabled: true, source: 'env' }), false), 'On');
  });
});

describe('record timing status and unknown state', () => {
  it('keeps unreadable numeric fields null rather than 0', () => {
    const parsed = normalizeTraceStatus({ enabled: true, spans: 'bad', max_spans: null, dropped: undefined });
    assert.deepEqual(parsed, {
      enabled: true,
      spans: null,
      maxSpans: null,
      dropped: null,
    });
  });

  it('formats saved and unrecorded step counts honestly', () => {
    assert.equal(
      formatTraceSummary({ enabled: true, spans: 12, maxSpans: 500, dropped: 3 }),
      "Saved steps: 12 · Couldn't record: 3",
    );
    assert.equal(
      formatTraceSummary({ enabled: true, spans: null, maxSpans: 500, dropped: null }),
      'Saved steps: Unreadable · Missed steps: Unreadable',
    );
  });

  it('shows Unknown / Saving / Reading instead of Off when state is unknown', () => {
    assert.equal(traceStateLabel(null, false, false), 'Unknown');
    assert.equal(traceStateLabel(null, true, false), 'Reading…');
    assert.equal(traceStateLabel({ enabled: true, spans: 1, maxSpans: 10, dropped: 0 }, false, true), 'Saving…');
    assert.equal(traceStateLabel({ enabled: false, spans: 0, maxSpans: 10, dropped: 0 }, false, false), 'Off');
  });

  it('rejects malformed trace payload', () => {
    assert.equal(normalizeTraceStatus(null), null);
    assert.equal(normalizeTraceStatus({ enabled: 1 }), null);
  });
});

describe('principals normalization strips sensitive fields and uses plain wording', () => {
  it('names owner_session as Signed-in browser and translates scopes', () => {
    assert.equal(humanizeScope('read_approvals'), 'View approvals');
    assert.equal(humanizeScope('sandbox_exec'), 'Run commands in sandbox');
    assert.equal(humanizeScope('custom_scope'), 'custom scope');

    const parsed = normalizePrincipals([
      {
        id: 'dev-1',
        kind: 'device',
        name: 'My Phone',
        scopes: ['read_approvals', 'decide_approvals'],
        token: 'secret-should-never-appear',
        created_at: 1700000000,
        expires_at: 1800000000,
        revoked_at: null,
        active: true,
      },
      {
        id: 'own-1',
        kind: 'owner_session',
        created_at: 1700000005,
        expires_at: 1800000005,
        revoked_at: null,
        active: true,
      },
      {
        id: 'ag-1',
        kind: 'agent',
        agent_id: 'coder',
        caps: ['sandbox_exec'],
        created_at: 1700000010,
        expires_at: 1700000020,
        revoked_at: 1700000015,
        active: false,
      },
    ]);
    assert.ok(parsed);
    assert.equal(parsed.length, 3);
    assert.equal('token' in parsed[0], false);
    assert.equal(parsed[0].displayName, 'My Phone');
    assert.equal(parsed[0].scopeSummary, 'View approvals, Approve or deny');
    assert.equal(parsed[1].displayName, 'Signed-in browser');
    assert.equal(parsed[1].kindLabel, 'Signed-in browser');
    assert.equal(parsed[2].scopeSummary, 'Run commands in sandbox');
    assert.equal(parsed[2].revoked, true);
    assert.deepEqual(summarizePrincipals(parsed), {
      total: 3,
      active: 2,
      devices: 1,
      agents: 1,
      browsers: 1,
      other: 0,
    });
  });

  it('rejects malformed principals payload', () => {
    assert.equal(normalizePrincipals({ items: [] }), null);
    assert.equal(normalizePrincipals([{ id: 'only-id' }]), null);
  });
});

describe('spend and budget normalization', () => {
  it('keeps null/unreadable numbers null instead of 0', () => {
    const parsed = normalizeSpendSummary({
      budgets: [
        {
          provider: 'openai',
          spent_usd: null,
          cap_usd: 5,
          remaining_usd: 'bad',
          state: 'refusing',
          note: 'Ledger unreadable',
          cap_setting: 'HARNESS_BUDGET_CAP_OPENAI',
        },
      ],
      run_limits: { max_usd: 0.5, max_steps: 8 },
      run_limits_error: null,
      spent_includes: 'settled + reserved',
    });
    assert.ok(parsed);
    assert.equal(parsed.budgets[0].spentUsd, null);
    assert.equal(parsed.budgets[0].capUsd, 5);
    assert.equal(parsed.budgets[0].remainingUsd, null);
    assert.equal(formatUsd(parsed.budgets[0].spentUsd), 'Unreadable');
    assert.equal(parsed.runMaxUsd, 0.5);
    assert.equal(parsed.runMaxSteps, 8);
  });

  it('rejects malformed spend payload and merges fallback cleanly', () => {
    assert.equal(normalizeSpendSummary(null), null);
    assert.equal(normalizeSpendSummary({ budgets: 'bad' }), null);
    const fallback = normalizeSpendSummary({ budgets: [] });
    assert.equal(mergeBudgetSummary(null, fallback), fallback);
    assert.equal(mergeBudgetSummary(null, null), null);
  });
});

describe('version and health normalization', () => {
  it('normalizes valid version and health payloads', () => {
    assert.deepEqual(normalizeVersion({ name: 'harnessd', version: '0.1.0', license: 'Apache-2.0' }), {
      name: 'harnessd',
      version: '0.1.0',
      license: 'Apache-2.0',
      phase: null,
    });
    assert.equal(normalizeVersion({ name: 'harnessd' }), null);

    assert.deepEqual(normalizeHealth({ status: 'ok', bind: '127.0.0.1:8080', telemetry: false }), {
      status: 'ok',
      ok: true,
      bind: '127.0.0.1:8080',
      ts: null,
    });
    assert.equal(normalizeHealth({}), null);
  });
});
