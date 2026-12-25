import assert from 'node:assert/strict';
import test from 'node:test';
import {
  balanceCurrency,
  balanceDisplayValue,
  buildHistoryDays,
  compactSummary,
  effectiveContext,
  FORBIDDEN_MESSAGE,
  formatCurrencyAmount,
  formatMeterError,
  formatMoney,
  formatMoneyPeriodHeadline,
  formatPercent,
  formatResetAt,
  formatSince,
  formatSpeed,
  formatTokens,
  isKnown,
  KIND_LABEL,
  moneyPeriodNote,
  parseUsageHistoryResponse,
  parseUsageMeterResponse,
  providerLabel,
  remainingTokensValue,
  ringPercent,
  UNAVAILABLE_MESSAGE,
  validateBalanceInput,
  balanceFailure,
  settleBalanceWrite,
  unconfirmedText,
  balanceWarning,
  mayMoveFocus,
  popoverBounds,
  popoverFit,
  focusAfterDismiss,
  lowForNotice,
  popoverBoxes,
} from './format.ts';
import { readFileSync } from 'node:fs';

/** Matches the exact JSON shape returned by gateway/src/usage_meter/routes.rs. */
function makeRealResponse(overrides = {}) {
  return {
    session_id: 'chat-1',
    generated_at: '2026-12-23T09:00:00Z',
    context: {
      provider: 'anthropic',
      model: 'claude-sonnet-4',
      model_is_last_request: true,
      used: {
        kind: 'exact',
        value: 12000,
        source: 'provider reported',
        measured_at: '2026-12-23T08:59:00Z',
        unit: 'tokens',
      },
      total: {
        kind: 'estimated',
        value: 200000,
        source: 'price table',
        measured_at: '2026-12-23T08:59:00Z',
        unit: 'tokens',
      },
      percent: {
        kind: 'estimated',
        value: 6.0,
        source: "TOOL's estimate",
        measured_at: '2026-12-23T08:59:00Z',
        unit: 'percent',
      },
    },
    speed: {
      last_reply: {
        kind: 'estimated',
        value: 42.34,
        source: "TOOL's estimate",
        measured_at: '2026-12-23T08:59:00Z',
        unit: 'tokens_per_second',
      },
    },
    money: {
      currency: 'USD',
      chat: {
        no_cost: false,
        spent: {
          kind: 'estimated',
          value: 0.42,
          source: 'price table',
          measured_at: '2026-12-23T08:59:00Z',
          unit: 'USD',
          at_least: true,
        },
        reserved: { kind: 'unknown', unit: 'USD' },
        unconfirmed: { kind: 'unknown', unit: 'USD' },
        providers: [
          {
            provider: 'anthropic',
            no_cost: false,
            spent: {
              kind: 'estimated',
              value: 0.42,
              source: 'price table',
              measured_at: '2026-12-23T08:59:00Z',
              unit: 'USD',
              at_least: true,
            },
            reserved: { kind: 'unknown', unit: 'USD' },
            unconfirmed: { kind: 'unknown', unit: 'USD' },
          },
        ],
      },
      today: {
        date: '2026-12-23',
        no_cost: false,
        spent: {
          kind: 'exact',
          value: 1.5,
          source: 'spend ledger',
          measured_at: '2026-12-23T08:59:00Z',
          unit: 'USD',
        },
        reserved: {
          kind: 'exact',
          value: 0,
          source: 'spend ledger',
          measured_at: '2026-12-23T09:00:00Z',
          unit: 'USD',
        },
        unconfirmed: {
          kind: 'exact',
          value: 0,
          source: 'spend ledger',
          measured_at: '2026-12-23T09:00:00Z',
          unit: 'USD',
        },
        providers: [
          {
            provider: 'anthropic',
            no_cost: false,
            spent: {
              kind: 'exact',
              value: 1.5,
              source: 'spend ledger',
              measured_at: '2026-12-23T08:59:00Z',
              unit: 'USD',
            },
            reserved: { kind: 'exact', value: 0, source: 'spend ledger', measured_at: '2026-12-23T09:00:00Z', unit: 'USD' },
            unconfirmed: { kind: 'exact', value: 0, source: 'spend ledger', measured_at: '2026-12-23T09:00:00Z', unit: 'USD' },
          },
        ],
      },
      all_time: {
        since: '2026-12-01',
        no_cost: false,
        spent: {
          kind: 'exact',
          value: 18.25,
          source: 'spend ledger',
          measured_at: '2026-12-23T08:59:00Z',
          unit: 'USD',
          at_least: true,
        },
        reserved: { kind: 'exact', value: 0, source: 'spend ledger', measured_at: '2026-12-23T09:00:00Z', unit: 'USD' },
        unconfirmed: { kind: 'estimated', value: 0.12, source: 'spend ledger', measured_at: '2026-12-23T08:59:00Z', unit: 'USD' },
        providers: [],
      },
    },
    balances: [],
    plans: [
      { provider: 'claude', used: { kind: 'unknown', unit: 'percent' }, resets_at: { kind: 'unknown', unit: 'unix_seconds' } },
      { provider: 'openai', used: { kind: 'unknown', unit: 'percent' }, resets_at: { kind: 'unknown', unit: 'unix_seconds' } },
      { provider: 'gemini', used: { kind: 'unknown', unit: 'percent' }, resets_at: { kind: 'unknown', unit: 'unix_seconds' } },
    ],
    ...overrides,
  };
}

test('KIND_LABEL exposes Exact, Estimated, and Unknown', () => {
  assert.deepEqual(KIND_LABEL, {
    exact: 'Exact',
    estimated: 'Estimated',
    unknown: 'Unknown',
  });
});

test('unknown values are never formatted as zero', () => {
  assert.equal(formatTokens({ kind: 'unknown', unit: 'tokens' }), 'Unknown');
  assert.equal(formatTokens({ kind: 'unknown', value: 0, unit: 'tokens' }), 'Unknown');
  assert.equal(formatPercent({ kind: 'unknown', value: 0, unit: 'percent' }), 'Unknown');
  assert.equal(ringPercent({ kind: 'unknown', value: 0, unit: 'percent' }), null);
  assert.equal(formatSpeed({ kind: 'unknown', value: 0, unit: 'tokens_per_second' }), 'Unknown');
  assert.equal(formatMoney({ kind: 'unknown', value: 0, unit: 'USD' }, 'USD'), 'Unknown');
  assert.equal(formatResetAt({ kind: 'unknown', value: 0, unit: 'unix_seconds' }), 'Unknown');

  const remaining = remainingTokensValue(
    { kind: 'exact', value: 1000, unit: 'tokens' },
    { kind: 'unknown', unit: 'tokens' },
  );
  assert.deepEqual(remaining, { text: 'Unknown', kind: 'unknown' });
});

test('remainingTokensValue computes its own kind from used and total', () => {
  assert.deepEqual(
    remainingTokensValue(
      { kind: 'exact', value: 12000, unit: 'tokens' },
      { kind: 'exact', value: 200000, unit: 'tokens' },
    ),
    { text: '188,000', kind: 'exact' },
  );
  assert.deepEqual(
    remainingTokensValue(
      { kind: 'exact', value: 12000, unit: 'tokens' },
      { kind: 'estimated', value: 200000, unit: 'tokens' },
    ),
    { text: '188,000', kind: 'estimated' },
  );
});

test('tiny positive cost never rounds to zero', () => {
  assert.equal(formatCurrencyAmount(0.000018, 'USD'), 'less than $0.0001');
  assert.equal(formatCurrencyAmount(0.00005, 'EUR'), 'less than 0.0001 EUR');
  assert.equal(formatMoney({ kind: 'exact', value: 0, unit: 'USD' }, 'USD'), '$0.00');
});

test('at_least values are prefixed with >= symbol', () => {
  assert.equal(formatMoney({ kind: 'exact', value: 1.25, unit: 'USD', at_least: true }, 'USD'), '≥ $1.25');
  assert.equal(formatMoney({ kind: 'estimated', value: 0.0042, unit: 'USD', at_least: true }, 'USD'), '≥ $0.0042');
  assert.equal(formatTokens({ kind: 'estimated', value: 5000, unit: 'tokens', at_least: true }), '≥ 5,000');
  assert.equal(formatPercent({ kind: 'estimated', value: 25, unit: 'percent', at_least: true }), '≥ 25%');
  assert.equal(formatSpeed({ kind: 'exact', value: 30, unit: 'tokens_per_second', at_least: true }), '≥ 30.0 tok/s');
});

test('EUR balance preserves EUR currency instead of defaulting to USD', () => {
  const eurEntry = {
    provider: 'anthropic',
    reported: { kind: 'unknown', unit: 'USD' },
    entered: {
      amount: { kind: 'exact', value: 50, source: 'owner entered', measured_at: '2026-12-23T09:00:00Z', unit: 'EUR' },
      date: '2026-12-01',
    },
    remaining: { kind: 'unknown', unit: 'EUR' },
    note: 'Spending is recorded in US dollars, so it is not taken from a balance in EUR.',
  };
  assert.equal(balanceCurrency(eurEntry, 'USD'), 'EUR');
  assert.equal(formatMoney(eurEntry.entered.amount, 'USD'), '50.00 EUR');

});

/** A balance row as gateway/src/usage_meter/routes.rs writes it. */
function balanceRow(extra = {}, entered = { amount: 10, currency: 'USD' }) {
  return {
    provider: 'claude',
    reported: { kind: 'unknown', unit: 'USD' },
    entered: entered && {
      amount: { kind: 'exact', value: entered.amount, source: 'owner entered', measured_at: '2026-12-20T09:00:00Z', unit: entered.currency },
      date: '2026-12-20',
    },
    remaining: { kind: 'unknown', unit: entered ? entered.currency : 'USD' },
    ...extra,
  };
}

const NOT_LEFT = {
  'more was used than entered': balanceRow({
    used_more_than_entered: true,
    note: 'More was used than the balance you entered. Enter the current balance.',
  }),
  'the clock was moved': balanceRow({
    note: "A call was recorded with an earlier time than the balance, so the remaining amount isn't certain. Enter the balance again.",
  }),
  'another currency': balanceRow(
    { note: 'Spending is recorded in US dollars, so it is not taken from a balance in EUR.' },
    { amount: 50, currency: 'EUR' },
  ),
  'nothing typed': balanceRow({}, null),
};

for (const [name, entry] of Object.entries(NOT_LEFT)) {
  test(`a balance is unknown, not the typed amount, when ${name}`, () => {
    const main = balanceDisplayValue(entry);
    assert.equal(main.kind, 'unknown');
    assert.equal(formatMoney(main, balanceCurrency(entry)), 'Unknown');
    const summary = compactSummary(makeRealResponse({ balances: [entry] }), { selectedProvider: 'claude' });
    assert.equal(summary.pills.some((p) => p.id === 'balance'), false);
  });
}

test('left comes from remaining, or from a known reported balance', () => {
  const remaining = { kind: 'estimated', value: 7.5, source: "TOOL's estimate", unit: 'USD' };
  const reported = { kind: 'exact', value: 8, source: 'provider reported', unit: 'USD' };
  assert.equal(balanceDisplayValue(balanceRow({ remaining, reported })), remaining);
  assert.equal(balanceDisplayValue(balanceRow({ reported })), reported);
  const summary = compactSummary(makeRealResponse({ balances: [balanceRow({ reported })] }));
  assert.equal(summary.pills.find((p) => p.id === 'balance')?.text, 'Claude: $8.00 left');
});

test('a tiny lower limit stays a lower limit', () => {
  const atLeast = (value, unit = 'USD') => formatMoney({ kind: 'estimated', value, unit, at_least: true }, unit);
  assert.equal(atLeast(0.00002), '≥ $0.00002');
  assert.equal(atLeast(0.000018), '≥ $0.000018');
  assert.equal(atLeast(0.0000999999), '≥ $0.000099');
  assert.equal(atLeast(0.000000001), '≥ $0.000000001');
  assert.equal(atLeast(0.00005, 'EUR'), '≥ 0.00005 EUR');
  assert.equal(formatMoney({ kind: 'estimated', value: 0.000018, unit: 'USD' }, 'USD'), 'less than $0.0001');
});

test('dates and provider names are in plain words', () => {
  assert.equal(formatSince('2026-12-01'), 'December 1, 2026');
  assert.equal(formatSince('2026-06-01T12:00:00+00:00'), 'June 1, 2026');
  assert.equal(formatSince(null), null);
  assert.equal(formatSince('soon'), null);
  assert.equal(providerLabel('local_builtin'), 'Built into Harness');
});

test('money headline reads spent field and handles no_cost', () => {
  const paid = formatMoneyPeriodHeadline({
    no_cost: false,
    spent: { kind: 'exact', value: 1.5, unit: 'USD' },
    providers: [],
  });
  assert.deepEqual(paid, { text: '$1.50', kind: 'exact', isNoCost: false });

  const local = formatMoneyPeriodHeadline({
    no_cost: true,
    spent: { kind: 'unknown', unit: 'USD' },
    providers: [{ provider: 'ollama', no_cost: true }],
  });
  assert.deepEqual(local, { text: 'No cost', kind: 'exact', isNoCost: true });
});

test('compactSummary hides unknown items and prefixes estimated values with "est."', () => {
  const empty = makeRealResponse({
    context: {
      provider: 'ollama',
      model: 'qwen2.5:7b',
      model_is_last_request: true,
      used: { kind: 'unknown', unit: 'tokens' },
      total: { kind: 'unknown', unit: 'tokens' },
      percent: { kind: 'unknown', unit: 'percent' },
    },
    speed: { last_reply: { kind: 'unknown', unit: 'tokens_per_second' } },
    money: {
      currency: 'USD',
      chat: { no_cost: false, spent: { kind: 'unknown', unit: 'USD' }, providers: [] },
      today: { no_cost: false, spent: { kind: 'unknown', unit: 'USD' }, providers: [] },
      all_time: { no_cost: false, spent: { kind: 'unknown', unit: 'USD' }, providers: [] },
    },
    balances: [],
  });

  const emptySummary = compactSummary(empty);
  assert.equal(emptySummary.ring, null);
  assert.equal(emptySummary.pills.length, 0);
  assert.equal(emptySummary.hasAnyKnown, false);

  const populated = makeRealResponse({
    balances: [
      {
        provider: 'openai',
        reported: { kind: 'unknown', unit: 'USD' },
        entered: { amount: { kind: 'exact', value: 20, unit: 'USD' }, date: '2026-12-20' },
        remaining: { kind: 'estimated', value: 12.5, source: "TOOL's estimate", unit: 'USD' },
      },
      {
        provider: 'anthropic',
        reported: { kind: 'unknown', unit: 'USD' },
        entered: { amount: { kind: 'exact', value: 40, unit: 'USD' }, date: '2026-12-20' },
        remaining: { kind: 'estimated', value: 30, source: "TOOL's estimate", unit: 'USD' },
      },
    ],
    plans: [
      {
        provider: 'openai',
        used: { kind: 'exact', value: 38, source: 'provider reported', unit: 'percent' },
        resets_at: { kind: 'exact', value: 1798020000, unit: 'unix_seconds' },
      },
    ],
  });

  const summary = compactSummary(populated, { selectedProvider: 'anthropic' });
  assert.equal(summary.ring, 6);
  assert.equal(summary.hasAnyKnown, true);
  assert.deepEqual(
    summary.pills.map((p) => [p.id, p.text]),
    [
      ['context', 'est. 6.0%'],
      ['speed', 'est. 42.3 tok/s'],
      ['money', 'est. ≥ $0.42'],
      ['balance', 'Anthropic: est. $30.00 left'],
      ['plan', '38% plan'],
    ],
  );
});

test('switching model invalidates last-request context metrics', () => {
  const data = makeRealResponse();
  const same = effectiveContext(data.context, 'claude-sonnet-4', 'anthropic');
  assert.equal(same.staleForSelectedModel, false);
  assert.equal(same.percent.kind, 'estimated');

  const switched = effectiveContext(data.context, 'gpt-4.1', 'openai');
  assert.equal(switched.staleForSelectedModel, true);
  assert.equal(switched.previousModel, 'claude-sonnet-4');
  assert.equal(switched.used.kind, 'unknown');
  assert.equal(switched.total.kind, 'unknown');
  assert.equal(switched.percent.kind, 'unknown');

  const summary = compactSummary(data, { selectedModel: 'gpt-4.1', selectedProvider: 'openai' });
  assert.equal(summary.ring, null);
  assert.equal(summary.pills.some((p) => p.id === 'context'), false);
});

test('buildHistoryDays fills empty dates between from and to newest-first', () => {
  const items = buildHistoryDays({
    from: '2026-12-20',
    to: '2026-12-23',
    currency: 'USD',
    rows: [
      {
        date: '2026-12-22',
        provider: 'anthropic',
        no_cost: false,
        spent: { kind: 'exact', value: 0.75, source: 'spend ledger', unit: 'USD' },
      },
    ],
  });
  assert.deepEqual(
    items.map((item) => [item.kind, item.date]),
    [
      ['empty', '2026-12-23'],
      ['row', '2026-12-22'],
      ['empty', '2026-12-21'],
      ['empty', '2026-12-20'],
    ],
  );
});

test('providerLabel formats azure_foundry, openai_compat, and claude plainly', () => {
  assert.equal(providerLabel('azure_foundry'), 'Azure Foundry');
  assert.equal(providerLabel('openai_compat'), 'OpenAI-compatible');
  assert.equal(providerLabel('claude'), 'Claude');
  assert.equal(providerLabel('anthropic'), 'Anthropic');
});

test('moneyPeriodNote returns non-empty note and ignores missing/empty values', () => {
  const base = {
    no_cost: false,
    spent: { kind: 'estimated', value: 0.42, unit: 'USD' },
    providers: [],
  };
  assert.equal(moneyPeriodNote(base), null);
  assert.equal(moneyPeriodNote({ ...base, note: '' }), null);
  assert.equal(moneyPeriodNote({ ...base, note: '   ' }), null);
  assert.equal(
    moneyPeriodNote({ ...base, note: 'Some replies may be missing or priced roughly.' }),
    'Some replies may be missing or priced roughly.',
  );
});

test('validateBalanceInput validates amount, date, and currency strictly', () => {
  assert.deepEqual(validateBalanceInput('25.5', '2026-12-23', 'eur'), {
    ok: true,
    value: { amount: 25.5, currency: 'EUR', date: '2026-12-23' },
  });
  assert.equal(validateBalanceInput('', '2026-12-23', 'USD').ok, false);
  assert.equal(validateBalanceInput('-5', '2026-12-23', 'USD').ok, false);
  assert.equal(validateBalanceInput('abc', '2026-12-23', 'USD').ok, false);
  assert.equal(validateBalanceInput('10', '2026-02-31', 'USD').ok, false);
  assert.equal(validateBalanceInput('10', '23-12-2026', 'USD').ok, false);
  assert.equal(validateBalanceInput('10', '2026-12-23', 'US').ok, false);
});

test('formatMeterError returns honest 403 and 404 messages', () => {
  assert.equal(formatMeterError(403), FORBIDDEN_MESSAGE);
  assert.equal(formatMeterError(403), 'This device may not do this.');
  assert.equal(formatMeterError(404), UNAVAILABLE_MESSAGE);
  assert.equal(formatMeterError(401), 'Not signed in.');
  assert.equal(formatMeterError(0), "Can't reach Harness.");
  assert.equal(formatMeterError(500, 'Server busy'), 'Server busy');
});

test('isKnown rejects unexpected kinds and non-finite numbers', () => {
  assert.equal(isKnown({ kind: 'exact', value: 12, unit: 'tokens' }), true);
  assert.equal(isKnown({ kind: 'estimated', value: 0, unit: 'USD' }), true);
  assert.equal(isKnown({ kind: 'unknown', value: 5, unit: 'tokens' }), false);
  assert.equal(isKnown({ kind: 'approx', value: 5, unit: 'tokens' }), false);
  assert.equal(isKnown({ kind: 'exact', value: Number.NaN, unit: 'tokens' }), false);
});

test('string guards protect providerLabel, balanceCurrency, and formatMoney from non-strings', () => {
  assert.equal(providerLabel(null), 'Unknown provider');
  assert.equal(providerLabel(42), 'Unknown provider');
  assert.equal(
    balanceCurrency({
      provider: 'openai',
      reported: { kind: 'unknown', unit: 123 },
      entered: null,
      remaining: { kind: 'unknown', unit: null },
    }, 99),
    'USD',
  );
  assert.equal(formatMoney({ kind: 'exact', value: 3.5, unit: 999 }, null), '$3.50');
});

test('parseUsageMeterResponse rejects missing/non-object payloads and sanitizes malformed nested entries', () => {
  assert.equal(parseUsageMeterResponse(null), null);
  assert.equal(parseUsageMeterResponse('oops'), null);
  assert.equal(parseUsageMeterResponse([]), null);
  assert.equal(parseUsageMeterResponse({}), null);

  const parsed = parseUsageMeterResponse({
    session_id: 123,
    generated_at: '2026-12-23T09:00:00Z',
    context: {
      provider: 42,
      model: 'claude-sonnet-4',
      model_is_last_request: 'yes',
      used: { kind: 'bogus', value: 99, unit: 123 },
      total: 'bad',
      percent: { kind: 'exact', value: Number.POSITIVE_INFINITY, unit: 'percent' },
    },
    speed: { last_reply: { kind: 'exact', value: 'fast', unit: 'tokens_per_second' } },
    money: {
      currency: 456,
      chat: {
        no_cost: false,
        spent: { kind: 'exact', value: 0.5, unit: 'USD' },
        providers: [null, { provider: 77 }, { provider: 'anthropic', spent: { kind: 'bad', value: 1 } }],
      },
      today: null,
      all_time: {},
    },
    balances: 'not-an-array',
    plans: [null, { provider: '  ' }, { provider: 'openai', used: { kind: 'bad', value: 50 }, resets_at: null }],
  });

  assert.ok(parsed);
  assert.equal(parsed.context.provider, '');
  assert.deepEqual(parsed.context.used, { kind: 'unknown', unit: 'tokens' });
  assert.deepEqual(parsed.context.total, { kind: 'unknown', unit: 'tokens' });
  assert.deepEqual(parsed.context.percent, { kind: 'unknown', unit: 'percent' });
  assert.deepEqual(parsed.speed.last_reply, { kind: 'unknown', unit: 'tokens_per_second' });
  assert.equal(parsed.money.currency, 'USD');
  assert.equal(parsed.money.chat.providers.length, 1);
  assert.equal(parsed.money.chat.providers[0].provider, 'anthropic');
  assert.deepEqual(parsed.money.chat.providers[0].spent, { kind: 'unknown', unit: 'USD' });
  assert.deepEqual(parsed.balances, []);
  assert.equal(parsed.plans.length, 1);
  assert.deepEqual(parsed.plans[0].used, { kind: 'unknown', unit: 'percent' });
  assert.deepEqual(parsed.plans[0].resets_at, { kind: 'unknown', unit: 'unix_seconds' });
});

test('parseUsageHistoryResponse rejects non-objects and filters malformed rows', () => {
  assert.equal(parseUsageHistoryResponse(null), null);
  assert.equal(parseUsageHistoryResponse([]), null);
  assert.equal(parseUsageHistoryResponse({ from: '2026-12-01' }), null);

  assert.equal(
    parseUsageHistoryResponse({
      from: '2026-12-01',
      to: '2026-12-02',
      currency: 'USD',
      rows: 'bad',
    }),
    null,
  );
  assert.equal(
    parseUsageHistoryResponse({
      from: '2026-12-01',
      to: '2026-12-02',
      currency: 'USD',
    }),
    null,
  );

  const history = (rows) =>
    parseUsageHistoryResponse({ from: '2026-12-01', to: '2026-12-02', currency: 'EUR', rows });
  const good = { date: '2026-12-02', provider: 'anthropic', spent: { kind: 'invalid', value: 10, unit: 'EUR' } };
  assert.deepEqual(history([good])?.rows[0].spent, { kind: 'unknown', unit: 'EUR' });
});

test('one unreadable history row refuses the whole answer, so no day says "no paid calls" for it', () => {
  const history = (rows) =>
    parseUsageHistoryResponse({ from: '2026-12-01', to: '2026-12-02', currency: 'USD', rows });
  const good = { date: '2026-12-02', provider: 'anthropic', no_cost: false };
  assert.ok(history([good]));
  for (const bad of [
    null,
    'row',
    { provider: 'anthropic' },
    { date: '2026-12-01' },
    { date: '2026-12-01', provider: 123 },
    { date: '2026-12-01', provider: ' ' },
    { date: 'yesterday', provider: 'anthropic' },
    { date: '2026-11-30', provider: 'anthropic' },
    { date: '2026-12-03', provider: 'anthropic' },
  ]) {
    assert.equal(history([good, bad]), null, JSON.stringify(bad));
  }
});

/** Every field the gateway can send, each with a value that is not a default. */
function completeAnswer() {
  const at = '2026-12-23T08:59:00Z';
  const usd = (value, extra = {}) => ({ kind: 'estimated', value, source: 'spend ledger', measured_at: at, unit: 'USD', ...extra });
  const unknown = (unit) => ({ kind: 'unknown', unit });
  const line = () => ({
    provider: 'anthropic',
    no_cost: false,
    spent: usd(1.5, { at_least: true }),
    reserved: usd(0.25),
    unconfirmed: unknown('USD'),
    unconfirmed_calls: 3,
  });
  const period = () => ({
    no_cost: false,
    spent: usd(1.5, { at_least: true }),
    reserved: usd(0.25),
    unconfirmed: usd(0.12),
    unconfirmed_calls: 2,
    providers: [line(), { provider: 'ollama', no_cost: true }],
  });
  return {
    ...makeRealResponse(),
    money: {
      currency: 'EUR',
      chat: { ...period(), note: 'The real amount can be lower or higher.' },
      today: { ...period(), date: '2026-12-23' },
      all_time: { ...period(), since: '2026-12-01', no_cost: true },
    },
    balances: [
      {
        provider: 'claude',
        reported: usd(8),
        entered: { amount: { ...usd(10), source: 'owner entered' }, date: '2026-12-20' },
        remaining: usd(7.5),
        used_more_than_entered: true,
        note: 'Calls without a confirmed cost are not taken off.',
      },
      { provider: 'openai', reported: unknown('USD'), entered: null, remaining: unknown('USD') },
    ],
  };
}

test('a complete, valid meter answer passes through unchanged', () => {
  assert.deepEqual(parseUsageMeterResponse(completeAnswer()), completeAnswer());
});

test('a count of unconfirmed calls is kept when it is a whole number or null', () => {
  const unknownCount = completeAnswer();
  unknownCount.money.chat.unconfirmed_calls = null;
  unknownCount.money.chat.providers[0].unconfirmed_calls = null;
  assert.deepEqual(parseUsageMeterResponse(unknownCount).money.chat, unknownCount.money.chat);
  for (const bad of [-1, 1.5, '3']) {
    const answer = completeAnswer();
    answer.money.chat.unconfirmed_calls = bad;
    assert.equal('unconfirmed_calls' in parseUsageMeterResponse(answer).money.chat, false, String(bad));
  }
  const rows = [{ date: '2026-12-02', provider: 'anthropic', unconfirmed_calls: 4 }];
  const history = parseUsageHistoryResponse({ from: '2026-12-01', to: '2026-12-02', rows });
  assert.equal(history.rows[0].unconfirmed_calls, 4);
});

test('"at least" figures are rounded down, never up', () => {
  const money = (value) => formatMoney({ kind: 'estimated', value, unit: 'USD', at_least: true }, 'USD');
  assert.equal(money(1.239), '≥ $1.23');
  assert.equal(money(0.00999999), '≥ $0.0099');
  assert.equal(money(1.29), '≥ $1.29');
  assert.equal(money(0.29), '≥ $0.29');
  assert.equal(formatMoney({ kind: 'estimated', value: 1.239, unit: 'USD' }, 'USD'), '$1.24');
  assert.equal(formatPercent({ kind: 'estimated', value: 25.7, unit: 'percent', at_least: true }), '≥ 25%');
  assert.equal(formatPercent({ kind: 'estimated', value: 6.19, unit: 'percent', at_least: true }), '≥ 6.1%');
  assert.equal(formatSpeed({ kind: 'estimated', value: 30.19, unit: 'tokens_per_second', at_least: true }), '≥ 30.1 tok/s');
  assert.equal(formatTokens({ kind: 'estimated', value: 4999.6, unit: 'tokens', at_least: true }), '≥ 4,999');
});

test('an unknown unconfirmed amount with a count says how many calls', () => {
  const unknown = { kind: 'unknown', unit: 'USD' };
  assert.equal(unconfirmedText({ unconfirmed: unknown, unconfirmed_calls: 3 }, 'USD'), 'unknown (3 calls)');
  assert.equal(unconfirmedText({ unconfirmed: unknown, unconfirmed_calls: 1 }, 'USD'), 'unknown (1 call)');
  assert.equal(unconfirmedText({ unconfirmed: unknown, unconfirmed_calls: 0 }, 'USD'), null);
  assert.equal(unconfirmedText({ unconfirmed: unknown }, 'USD'), null);
  assert.equal(unconfirmedText({}, 'USD'), null);
  assert.equal(unconfirmedText({ unconfirmed: unknown, unconfirmed_calls: null }, 'USD'), 'count unknown');
  const known = { kind: 'exact', value: 0.5, unit: 'USD' };
  assert.equal(unconfirmedText({ unconfirmed: known, unconfirmed_calls: 3 }, 'USD'), '$0.50');
  assert.equal(unconfirmedText({ unconfirmed: { ...known, value: 0 } }, 'USD'), null);
});

test('the focus moves after a save only when nothing else has it', () => {
  const body = {};
  const pressed = {};
  const otherField = {};
  assert.equal(mayMoveFocus(body, body, pressed), true);
  assert.equal(mayMoveFocus(null, body, pressed), true);
  assert.equal(mayMoveFocus(pressed, body, pressed), true);
  assert.equal(mayMoveFocus(otherField, body, pressed), false);
  assert.equal(mayMoveFocus(otherField, body, null), false);
});

test('a press or a key since the save began keeps it from taking the focus', () => {
  const body = {};
  const confirmClear = {};
  // The clear-confirm path: the button keeps or takes back the focus.
  assert.equal(mayMoveFocus(body, body, confirmClear, false), true);
  assert.equal(mayMoveFocus(confirmClear, body, confirmClear, true), true);
  // Pressed or typed elsewhere since: the page stays as it is.
  assert.equal(mayMoveFocus(body, body, confirmClear, true), false);
  assert.equal(mayMoveFocus(null, body, null, true), false);
});

test('after Dismiss only a strip that shows, in the same chat, takes the focus', () => {
  let focused = 0;
  const strip = (rects) => ({ focus: () => focused++, getClientRects: () => ({ length: rects }) });
  assert.equal(focusAfterDismiss(strip(1), 'a', 'a'), true);
  assert.equal(focused, 1);
  // Hidden on a low page, another chat, not dismissed, or no strip (forbidden).
  assert.equal(focusAfterDismiss(strip(0), 'a', 'a'), false);
  assert.equal(focusAfterDismiss(strip(1), 'a', 'b'), false);
  assert.equal(focusAfterDismiss(strip(1), null, null), false);
  assert.equal(focusAfterDismiss(null, 'a', 'a'), false);
  assert.equal(focused, 1);
});

test('the popover stays under the top of the page, coming down over the strip if it must', () => {
  const page = { top: 0, height: 800 };
  assert.deepEqual(popoverFit(324.5, page), { maxHeight: 'min(36rem, 308px)', bottom: '' });
  assert.deepEqual(popoverFit(700, page), { maxHeight: 'min(36rem, 560px)', bottom: '' });
  assert.deepEqual(popoverFit(112, page), { maxHeight: 'min(36rem, 96px)', bottom: '' });
  // Less room than the heading and button need: down by the missing amount.
  for (const [anchorTop, down] of [[111, 1], [80, 32], [40, 72]]) {
    assert.deepEqual(popoverFit(anchorTop, { top: 0, height: 300 }), {
      maxHeight: 'min(36rem, 96px)',
      bottom: `calc(100% + 0.5rem - ${down}px)`,
    });
  }
  // A phone keyboard moves the page down: room is counted from its top.
  assert.deepEqual(popoverFit(500, { top: 200, height: 320 }), { maxHeight: 'min(36rem, 224px)', bottom: '' });
  assert.equal(popoverFit(280, { top: 200, height: 320 }).bottom, 'calc(100% + 0.5rem - 32px)');
});

test('the popover is measured again when the chat\'s main box changes, as with the tab bar', () => {
  const inside = (...there) => ({ closest: (selector) => (there.includes(selector) ? selector : null) });
  assert.deepEqual(popoverBoxes(inside('.m-root', '.m-home-dock', '.m-main')), ['.m-root', '.m-home-dock', '.m-main']);
  assert.deepEqual(popoverBoxes(inside('.m-root')), ['.m-root']);
  assert.deepEqual(popoverBoxes(inside()), []);
});

test('under 31 lines of visible text the notice gets the strip\'s room', () => {
  for (const [height, rem] of [[390, 16], [414, 16], [430, 16], [400, 16], [480, 16], [568, 32], [500, 32], [400, 16]]) {
    assert.equal(lowForNotice(height, rem), true, `${height}/${rem}`);
  }
  for (const [height, rem] of [[496, 16], [568, 16], [768, 16], [1024, 32]]) {
    assert.equal(lowForNotice(height, rem), false, `${height}/${rem}`);
  }
});

test('unconfirmed calls of one chat are said to be unknown only where something was paid for', () => {
  const amount = { kind: 'unknown', unit: 'USD' };
  const chat = (providers, more = {}) => ({ unconfirmed: amount, unconfirmed_calls: null, providers, ...more });
  const said = unconfirmedText(chat([{ no_cost: true }, { no_cost: false }]), 'USD');
  assert.equal(said, "Unconfirmed calls aren't known for one chat");
  // No paid reply yet, a local chat, or no field at all: nothing, and never 0.
  assert.equal(unconfirmedText(chat([]), 'USD'), null);
  assert.equal(unconfirmedText(chat([{ no_cost: true }]), 'USD'), null);
  assert.equal(unconfirmedText(chat([{ no_cost: false }], { no_cost: true }), 'USD'), null);
  assert.equal(unconfirmedText(chat([{ no_cost: false }], { unconfirmed: undefined }), 'USD'), null);
});

test("the gateway's own sentence about a used-up balance is said once", () => {
  const rust = readFileSync(new URL('../../../../gateway/src/usage_meter/routes.rs', import.meta.url), 'utf8');
  const sentence = /row\["used_more_than_entered"\] = json!\(true\);\s*Some\("([^"]+)"/.exec(rust)?.[1];
  assert.ok(sentence, 'the sentence is no longer where this test looks');
  const card = balanceWarning(balanceRow({ used_more_than_entered: true, note: sentence }));
  assert.deepEqual(card, { warning: sentence, note: null });
});

test('a card says once that more was used than was entered', () => {
  const note = 'More was used than the balance you entered. Enter the current balance.';
  assert.deepEqual(balanceWarning(balanceRow({ used_more_than_entered: true, note })), { warning: note, note: null });
  assert.deepEqual(balanceWarning(balanceRow({ used_more_than_entered: true })), {
    warning: 'Recorded spend is higher than the balance you entered.',
    note: null,
  });
  assert.deepEqual(balanceWarning(balanceRow({ used_more_than_entered: true, note: 'Other.' })), {
    warning: 'Recorded spend is higher than the balance you entered.',
    note: 'Other.',
  });
  assert.deepEqual(balanceWarning(balanceRow({ note: 'Other.' })), { warning: null, note: 'Other.' });
  assert.deepEqual(balanceWarning(balanceRow()), { warning: null, note: null });
});

async function settle(write, open) {
  const seen = [];
  await settleBalanceWrite(
    write,
    {
      stillOpen: () => open,
      saved: () => seen.push('saved'),
      succeeded: () => seen.push('succeeded'),
      failed: (reason) => seen.push(`failed: ${reason}`),
      failedAway: (reason) => seen.push(`failed away: ${reason}`),
    },
    'Could not save balance.',
  );
  return seen;
}

test('a saved balance reaches the meter even when its editor was closed or left', async () => {
  assert.deepEqual(await settle(async () => {}, false), ['saved']);
  assert.deepEqual(await settle(async () => {}, true), ['saved', 'succeeded']);
});

test('a failed save is told to the editor, or to the meter once the editor is gone', async () => {
  const fail = async () => {
    throw new Error("Can't reach Harness.");
  };
  assert.deepEqual(await settle(fail, true), ["failed: Can't reach Harness."]);
  assert.deepEqual(await settle(fail, false), ["failed away: Can't reach Harness."]);
  assert.deepEqual(await settle(async () => Promise.reject('odd'), false), ['failed away: Could not save balance.']);
  assert.deepEqual(balanceFailure('clear', 'openai', 'Server busy'), {
    provider: 'openai',
    message: 'Could not clear the balance for OpenAI. Server busy',
  });
});

test('the popover may use the phone layout or else the chat column, not the whole page', () => {
  const inside = (...there) => ({ closest: (selector) => (there.includes(selector) ? selector : null) });
  assert.equal(popoverBounds(inside('.m-root', '.chat-wrap')), '.m-root');
  assert.equal(popoverBounds(inside('.chat-wrap', '.composer-dock')), '.chat-wrap');
  assert.equal(popoverBounds(inside()), null);
  assert.deepEqual(popoverBoxes(inside('.chat-wrap', '.composer-dock')), ['.chat-wrap', '.composer-dock']);
  // Under a top bar 49 high: room is counted from the column's top.
  assert.deepEqual(popoverFit(452, { top: 49, height: 751 }), { maxHeight: 'min(36rem, 387px)', bottom: '' });
});
