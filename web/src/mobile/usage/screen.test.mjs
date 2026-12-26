// "Usage and limits" on the real screen, with a stand-in gateway.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { answer, elements, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Usage } = await import('./UsageScreen.tsx');
const { signedOut } = await import('../shell/reach.ts');

const CAPS = 'GET /api/spend/summary';
const NOTES = 'GET /api/spend/account-notes';
const REPORT = 'GET /api/usage-report?days=30';
const HISTORY = 'GET /api/usage-meter/history?days=30';
const LIST = 'GET /api/provider-balances';
const LOCK = 'GET /api/settings/local-only';
const ASK = 'POST /api/provider-balances/deepseek/refresh';

const budget = (more) => ({
  provider: 'deepseek', spent_usd: 1.25, cap_usd: 5, remaining_usd: 3.75, state: 'ok', note: '', ...more,
});
const value = (v, more) => ({ kind: 'exact', value: v, unit: 'USD', ...more });
const day = (more) => ({
  date: '2026-12-24', provider: 'deepseek', no_cost: false, spent: value(0.5), reserved: value(0),
  unconfirmed: value(0.75, { kind: 'estimated' }), unconfirmed_calls: 2, ...more,
});
const history = (rows) => ({ from: '2026-12-23', to: '2026-12-24', currency: 'USD', rows });
const report = (actor) => ({
  days: 30,
  by_actor: {
    rows: [{ kind: 'you', name: null, calls: 3, settled_usd: 0.25, unconfirmed_calls: 1, unconfirmed_usd_max: 0.5, not_readable: 0, ...actor }],
    groups_left_out: 0, older_rows_left_out: false,
  },
  by_chat: {
    rows: [{ kind: 'chat', title: 'Trip plan', calls: 2, not_reported_calls: 1, input_tokens: 1000, cached_tokens: 400, not_readable: 0 }],
    groups_left_out: 0, older_rows_left_out: false,
  },
});
const entry = (more) => ({
  provider: 'deepseek', name: 'DeepSeek', enabled: true, key_stored: true, what_on_means: 'TOOL asks DeepSeek.',
  state: 'Answered.', old: false, measured_at: '2026-12-24T10:00:00Z', age_seconds: 720,
  amounts: [
    { label: 'Total', kind: 'exact', value: '1.80', unit: 'USD' },
    { label: 'Total', kind: 'exact', value: '7.00', unit: 'CNY' },
  ],
  ...more,
});

const good = () => ({
  [CAPS]: () => ({ budgets: [budget()], spent_includes: 'settled cost + open and unconfirmed reservations' }),
  [NOTES]: () => ({ notes: [{ provider: 'claude', note: 'work seat', ends_on: '2027-01-01', days_left: 7 }], providers: [] }),
  [REPORT]: () => report(),
  [HISTORY]: () => history([day()]),
  [LIST]: () => ({ providers: [entry()] }),
  [LOCK]: () => ({ enabled: false, airplane: false }),
  [ASK]: () => entry(),
});

/** The stand-in gateway, and every request made to it. */
function stand(routes) {
  gateway(routes);
  const inner = globalThis.fetch;
  const sent = [];
  globalThis.fetch = (url, init) => {
    sent.push(`${init?.method ?? 'GET'} ${url}`);
    return inner(url, init);
  };
  return sent;
}

async function open(routes) {
  const sent = stand(routes);
  const view = mount(Usage);
  await view.settle();
  return { view, sent };
}

const buttons = (view) => elements(view.tree).filter((e) => e.type === 'button');
const press = async (view, label) => {
  const found = buttons(view).find((b) => words(b).trim() === label);
  assert.ok(found, `no button "${label}" in: ${words(view.tree)}`);
  found.props.onClick();
  await view.settle();
};
const text = (view) => words(view.tree);
const section = (view, key) => words(elements(view.tree).find((e) => e.props['aria-labelledby'] === `us-${key}`));

test('the figures are shown, settled and not confirmed apart, and opening only reads', async () => {
  const { view, sent } = await open(good());
  assert.deepEqual(sent.sort(), [NOTES, CAPS, HISTORY, REPORT].sort());
  assert.match(section(view, 'caps'), /Left\$3\.75Cap\$5\.00Counted\$1\.25/);
  assert.match(section(view, 'notes'), /ends on 2027-01-01, 7 days left/);
  assert.match(section(view, 'report'), /Settled\$0\.2500Not confirmed1 call, at most \$0\.5000/);
  assert.match(section(view, 'report'), /Trip plan.*400 \(40%\).*1 call did not report cache use/);
  assert.match(section(view, 'history'), /Settled\$0\.50Not confirmed\$0\.75 \(estimated\)/);
  assert.match(section(view, 'history'), /Reserved is held for calls that are still running\./);
  assert.match(section(view, 'caps'), /Counted since TOOL began recording\. It does not start again each month\./);
  assert.match(section(view, 'history'), /2026-12-23 no paid calls/);
  view.unmount();
});

test('a missing number is said in words, never shown as 0', async () => {
  const { view } = await open({
    ...good(),
    [CAPS]: () => ({ budgets: [budget({ spent_usd: null, remaining_usd: undefined, cap_usd: 'five' })] }),
    [REPORT]: () => report({ settled_usd: null, unconfirmed_usd_max: null }),
  });
  assert.match(section(view, 'caps'), /LeftUnreadableCapUnreadableCountedUnreadable/);
  assert.match(section(view, 'caps'), /Counted means: not known/);
  assert.doesNotMatch(section(view, 'caps'), /\$0/);
  assert.match(section(view, 'report'), /Settlednot readableNot confirmed1 call, amount not known/);
  view.unmount();
});

for (const [what, route, key, bad] of [
  ['caps with no list', CAPS, 'caps', {}],
  ['a history row with no amount', HISTORY, 'history', history([day({ spent: undefined })])],
  ['a history amount that is text', HISTORY, 'history', history([day({ reserved: { kind: 'exact', value: '0', unit: 'USD' } })])],
  ['a history row with no count', HISTORY, 'history', history([day({ unconfirmed_calls: undefined })])],
  ['a history with no currency', HISTORY, 'history', { ...history([]), currency: undefined }],
  ['a report with no count', REPORT, 'report', report({ calls: undefined })],
  ['a note with no days', NOTES, 'notes', { notes: [{ provider: 'claude', note: '', ends_on: '2027-01-01' }] }],
  ['nothing at all', HISTORY, 'history', null],
]) {
  test(`${what} is an error with "Try again", which reads again`, async () => {
    const { view, sent } = await open({ ...good(), [route]: (n) => (n === 0 ? bad : good()[route]()) });
    assert.match(section(view, key), /Could not.*could not be read\./);
    assert.doesNotMatch(section(view, key), /\$|no paid calls|TOOL listed no/);
    const again = elements(view.tree).filter((e) => e.type === 'button' && words(e).startsWith('Try again'));
    assert.equal(again.length, 1);
    again[0].props.onClick();
    await view.settle();
    assert.doesNotMatch(section(view, key), /Could not/);
    assert.equal(sent.filter((s) => s === route).length, 2);
    view.unmount();
  });
}

test('a device that may not see usage gets one plain sentence', async () => {
  const no = () => answer(403, { error: 'Phone tokens can only see and decide approvals.' });
  const { view } = await open({ [CAPS]: no, [NOTES]: no, [REPORT]: no, [HISTORY]: no });
  assert.equal(
    text(view),
    'This device may not see usage. Open "Usage and limits" in a browser paired as the owner.Try again',
  );
  view.unmount();
});

test('an answer that comes after the screen was left is dropped', async () => {
  const late = held();
  const { view } = await open({ ...good(), [CAPS]: () => late.promise });
  view.unmount();
  late.give({ budgets: [budget()] });
  await view.settle();
  assert.doesNotMatch(text(view), /\$3\.75/);
});

test('signing out empties the screen, also of the balances, and drops what is on its way', async () => {
  const late = held();
  const { view } = await open({ ...good(), [HISTORY]: (n) => (n === 0 ? late.promise : history([day()])) });
  await press(view, 'Show balances');
  assert.match(text(view), /1\.80 USD/);
  signedOut();
  await view.settle();
  // A refusal that was still counted would put its own words here.
  late.give(answer(403, {}));
  await view.settle();
  assert.equal(text(view), 'Not signed in. Nothing is shown.Try again');
  await press(view, 'Try again');
  assert.match(text(view), /\$3\.75/);
  assert.doesNotMatch(text(view), /1\.80 USD/);
  view.unmount();
});

test('balances are read only after "Show balances", with their age and each currency apart', async () => {
  const { view, sent } = await open(good());
  assert.ok(!sent.includes(LIST));
  await press(view, 'Show balances');
  assert.match(section(view, 'balances'), /Total1\.80 USDTotal7\.00 CNY/);
  assert.match(section(view, 'balances'), /Checked 12 minutes ago when read\./);
  assert.match(section(view, 'balances'), /Ask now sends a request to DeepSeek\./);
  assert.ok(!sent.includes(ASK));
  await press(view, 'Ask now about DeepSeek');
  assert.equal(sent.filter((s) => s === ASK).length, 1);
  // The list is read again after the question, which the opening line says.
  assert.deepEqual(sent.slice(sent.indexOf(ASK) + 1).sort(), [LIST, LOCK].sort());
  assert.match(section(view, 'balances'), /Opening this, and each question here, asks the providers you switched on\./);
  assert.match(section(view, 'balances'), /Read at \d\d:\d\d\./);
  assert.deepEqual(sent.filter((s) => !s.startsWith('GET ')), [ASK]);
  view.unmount();
});

test('an unknown balance is said to be unknown', async () => {
  const { view } = await open({
    ...good(),
    [LIST]: () => ({ providers: [entry({ amounts: [{ label: 'Total', kind: 'unknown', unit: 'USD' }] })] }),
  });
  await press(view, 'Show balances');
  assert.match(section(view, 'balances'), /Totalunknown/);
  assert.doesNotMatch(section(view, 'balances'), /0(\.00)? USD/);
  view.unmount();
});

test('a lost answer to "Ask now" is not said to have failed or worked', async () => {
  const { view } = await open({ ...good(), [ASK]: () => answer(500, {}) });
  await press(view, 'Show balances');
  await press(view, 'Ask now about DeepSeek');
  assert.match(section(view, 'balances'), /Could not confirm that DeepSeek was asked\./);
  view.unmount();
});

test('with Local Only on, "Ask now" sends nothing', async () => {
  const { view, sent } = await open({ ...good(), [LOCK]: () => ({ enabled: true }) });
  await press(view, 'Show balances');
  assert.match(section(view, 'balances'), /Local Only is on, so nothing is sent\./);
  const ask = askButton(view);
  assert.equal(ask.props['aria-disabled'], true);
  assert.equal(ask.props['aria-describedby'], 'us-local-only');
  assert.doesNotMatch(section(view, 'balances'), /sends a request/);
  await press(view, 'Ask now about DeepSeek');
  assert.ok(!sent.includes(ASK));
  view.unmount();
});

const askButton = (view) => buttons(view).find((b) => words(b).startsWith('Ask now'));

for (const [what, more, why] of [
  ['off', { enabled: false }, /It cannot be asked while it is off\./],
  ['without a key', { key_stored: false }, /It cannot be asked without a stored key\./],
]) {
  test(`a provider ${what} says why "Ask now" does nothing`, async () => {
    const { view } = await open({ ...good(), [LIST]: () => ({ providers: [entry(more)] }) });
    await press(view, 'Show balances');
    assert.equal(askButton(view).props['aria-disabled'], true);
    assert.match(section(view, 'balances'), why);
    assert.doesNotMatch(section(view, 'balances'), /sends a request/);
    view.unmount();
  });
}

test('a button that would do nothing is dimmed', () => {
  const css = readFileSync(new URL('./usage.css', import.meta.url), 'utf8');
  assert.match(css, /\.us-root \.btn\[aria-disabled='true'\] \{[^}]*opacity: 0\.\d+/);
});

test('a failed read of the balances is said once', async () => {
  const { view } = await open({ ...good(), [LIST]: () => answer(500, { error: 'Made-up reason.' }) });
  await press(view, 'Show balances');
  assert.equal(section(view, 'balances').split('Made-up reason.').length - 1, 1);
  view.unmount();
});

test('tiny amounts are not shown as zero, and what is left is rounded down', async () => {
  const { view } = await open({
    ...good(),
    [CAPS]: () => ({ budgets: [budget({ spent_usd: 0.00001, cap_usd: 5, remaining_usd: 4.99999 })] }),
  });
  assert.match(section(view, 'caps'), /Left\$4\.99Cap\$5\.00Countedless than \$0\.0001/);
  view.unmount();
});

test('"Try again" leaves the focus on the heading of its part', async () => {
  const { view } = await open({ ...good(), [CAPS]: (n) => (n === 0 ? {} : good()[CAPS]()) });
  const focused = [];
  elements(view.tree).find((e) => e.props.id === 'us-caps').props.ref({ focus: () => focused.push('caps') });
  await press(view, 'Try again: Left under each cap');
  assert.deepEqual(focused, ['caps']);
  view.unmount();
});

test('"Try again" for the balances leaves the focus on "Hide balances"', async () => {
  const { view } = await open({ ...good(), [LIST]: (n) => (n === 0 ? answer(500, {}) : good()[LIST]()) });
  await press(view, 'Show balances');
  const focused = [];
  buttons(view).find((b) => words(b) === 'Hide balances').props.ref.current = { focus: () => focused.push('hide') };
  await press(view, 'Try again: Provider balances');
  assert.deepEqual(focused, ['hide']);
  view.unmount();
});

test('a long note under a cap is cut with a mark', async () => {
  const { view } = await open({ ...good(), [CAPS]: () => ({ budgets: [budget({ note: 'n'.repeat(500) })] }) });
  assert.match(section(view, 'caps'), /n{400}…/);
  view.unmount();
});

test('time alone sends nothing', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval'] });
  const { view, sent } = await open(good());
  await press(view, 'Show balances');
  await press(view, 'Ask now about DeepSeek');
  const before = sent.length;
  t.mock.timers.tick(25 * 60 * 60 * 1000);
  await view.settle();
  assert.equal(sent.length, before);
  view.unmount();
});
