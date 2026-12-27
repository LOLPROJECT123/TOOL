// The "Today" strip on Home (#137): read only, and never "none" for a read
// that failed.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { answer, elements, gateway, held, mount, words } from '../../shell/testing/screenStand.mjs';

process.env.TZ = 'Pacific/Kiritimati'; // far from UTC, so a day counted in UTC shows
const seen = {};
globalThis.window.addEventListener = (type, f) => (seen[type] = f);
globalThis.document.addEventListener = (type, f) => (seen[type] = f);
const { Agenda } = await import('./Agenda.tsx');
const { paired, signedOut } = await import('../../shell/reach.ts');

const NOW = new Date(2026, 5, 15, 3, 0); // 3 in the morning here, the day before in UTC
const HOUR = 3_600_000;
const at = (day, hour, month = 5) => new Date(2026, month, day, hour).toISOString();
const reminder = (title) => ({ key: title, event: 'e', kind: 'reminder', title, due: at(14, 9), late: false, earlier: 0, at_least: false });
const report = (notices, unread = []) => ({ notices, chat_gaps: [], unread, limits: [] });
const task = (title, next_run_at, status = 'active') => ({ id: title, title, status, next_run_at });
const forbidden = () => answer(403, {});
const buttons = (view) => elements(view.tree).filter((e) => e.type === 'button');

async function shown(t, over, props = {}) {
  t.mock.timers.enable({ apis: ['Date', 'setTimeout', 'setInterval'], now: NOW });
  const routes = {
    'GET /api/notices': () => report([reminder('Water the plants')]),
    'GET /api/scheduled': () => ({ tasks: [task('Call the bank', at(15, 16))] }),
    ...over,
  };
  const reads = [];
  gateway(Object.fromEntries(Object.entries(routes).map(([route, give]) => [route, (n) => (reads.push(route), give(n))])));
  const view = mount(Agenda, { active: true, reachable: true, open: () => {}, ...props });
  t.after(view.unmount);
  await view.settle();
  const pass = async (ms) => {
    t.mock.timers.tick(ms);
    await view.settle();
  };
  // Coming back to the app says both.
  const comeBack = async () => {
    seen.visibilitychange();
    seen.focus();
    await pass(100);
  };
  return { view, reads, pass, comeBack, said: () => words(view.tree) };
}

test('says what is due and what comes later today, in two parts only', async (t) => {
  const { view, reads, said } = await shown(t);
  assert.match(said(), /1 reminder is due.*Water the plants.*1 task has a time later today.*Call the bank/);
  assert.doesNotMatch(said(), /approval|question/i);
  assert.deepEqual(reads.sort(), ['GET /api/notices', 'GET /api/scheduled']);
  const rows = elements(view.tree).filter((e) => e.type === 'li');
  assert.deepEqual(rows.map((r) => r.props.style.overflowWrap), ['anywhere', 'anywhere']);
});

test('none is said of what was read', async (t) => {
  const { said } = await shown(t, { 'GET /api/notices': () => report([]), 'GET /api/scheduled': () => ({ tasks: [] }) });
  assert.match(said(), /No reminders are due\..*No tasks have a time later today\./);
});

test('a failed read is "Could not check", each source by itself', async (t) => {
  for (const [route, given, what] of [
    ['notices', answer(500, {}), 'reminders'],
    ['notices', report([], ['reminders']), 'reminders'],
    ['notices', { notices: 'x' }, 'reminders'],
    ['scheduled', {}, 'tasks'],
    ['scheduled', { tasks: [task('a', 'soon')] }, 'tasks'],
    ['scheduled', { tasks: [null] }, 'tasks'],
  ]) {
    const { view, said } = await shown(t, { [`GET /api/${route}`]: () => given });
    assert.match(said(), new RegExp(`Could not check ${what}\\.`));
    assert.equal(said().match(/Could not check/g).length, 1);
    assert.doesNotMatch(said(), /No |Nothing/);
    assert.equal(said().match(/Water the plants|Call the bank/g).length, 1);
    assert.equal(buttons(view).length, 2);
    t.mock.timers.reset();
  }
});

test('only saved tasks with a time still to come on the phone’s own day', async (t) => {
  const tasks = [
    task('tonight', at(15, 23)),
    task('soon', at(15, 4)),
    task('passed', at(15, 2)),
    task('tomorrow', at(16, 1)),
    task('next month', at(15, 9, 6)),
    task('paused', at(15, 9), 'paused'),
    task('no time', null),
  ];
  const { said } = await shown(t, { 'GET /api/scheduled': () => ({ tasks }) });
  assert.match(said(), /2 tasks have a time later today.*soon.*tonight/);
  assert.doesNotMatch(said(), /passed|tomorrow|next month|paused|no time/);
});

test('a task leaves at its time, and at midnight the day changes, with no new read', async (t) => {
  const tasks = [task('soon', at(15, 4)), task('tonight', at(15, 23)), task('next day', at(16, 9))];
  const { reads, pass, said } = await shown(t, { 'GET /api/scheduled': () => ({ tasks }) });
  await pass(HOUR - 1);
  assert.match(said(), /soon/);
  await pass(1);
  assert.match(said(), /1 task has a time later today.*tonight/);
  assert.doesNotMatch(said(), /soon|next day/);
  await pass(19 * HOUR); // 23:00
  assert.match(said(), /No tasks have a time later today/);
  await pass(HOUR); // midnight
  assert.match(said(), /1 task has a time later today.*next day/);
  assert.equal(reads.length, 2);
});

test('the timer is cleared when the page goes', async (t) => {
  const fired = [];
  const set = globalThis.window.setTimeout;
  globalThis.window.setTimeout = (f, ms) => set(() => (fired.push(ms), f()), ms);
  t.after(() => (globalThis.window.setTimeout = set));
  const { view } = await shown(t);
  view.unmount();
  t.mock.timers.tick(48 * HOUR);
  assert.deepEqual(fired, []);
});
test('a long list shows three and counts the rest', async (t) => {
  const { said } = await shown(t, { 'GET /api/notices': () => report(['one', 'two', 'three', 'four', 'five'].map(reminder)) });
  assert.match(said(), /5 reminders are due.*threeand 2 more/);
  assert.doesNotMatch(said(), /four/);
});

test('a token that may see neither part gets no strip; one refused part is said', async (t) => {
  const none = await shown(t, { 'GET /api/notices': forbidden, 'GET /api/scheduled': forbidden });
  assert.equal(none.said(), '');
  t.mock.timers.reset();
  const one = await shown(t, { 'GET /api/notices': forbidden });
  assert.match(one.said(), /This device may not see reminders\..*Call the bank/);
  assert.equal(buttons(one.view).length, 1);
});

test('each part opens Scheduled, and the label names it', async (t) => {
  const opened = [];
  const { view } = await shown(t, {}, { open: (id) => opened.push(id) });
  assert.deepEqual(buttons(view).map((b) => [b.props.type, b.props['aria-label']]), [
    ['button', 'Open Scheduled: reminders'],
    ['button', 'Open Scheduled: tasks'],
  ]);
  buttons(view).forEach((b) => b.props.onClick());
  assert.deepEqual(opened, ['scheduled', 'scheduled']);
});

test('a return reads once, by GET; time alone reads nothing', async (t) => {
  const { reads, pass, comeBack } = await shown(t);
  const sent = [];
  const real = globalThis.fetch;
  globalThis.fetch = (url, init) => (sent.push(init?.method ?? 'GET'), real(url, init));
  await pass(48 * HOUR);
  assert.equal(reads.length, 2);
  await comeBack();
  assert.deepEqual(sent, ['GET', 'GET']);
});

test('nothing is read while another page is shown, and unreachable is said', async (t) => {
  let reads = 0;
  globalThis.fetch = async () => (reads++, new Response('{}'));
  const hidden = mount(Agenda, { active: false, reachable: true });
  await hidden.settle();
  assert.equal(words(hidden.tree), '');
  assert.equal(reads, 0);
  hidden.unmount();
  const lost = mount(Agenda, { active: true, reachable: false });
  t.after(lost.unmount);
  await lost.settle();
  assert.match(words(lost.tree), /Could not check today: Harness can't be reached\./);
});

test('an answer to an older read does not replace a newer one', async (t) => {
  const old = held();
  const { view, comeBack, said } = await shown(t, { 'GET /api/notices': (n) => (n === 0 ? old.promise : report([reminder('new one')])) });
  assert.match(said(), /Checking reminders/);
  await comeBack();
  old.give(report([reminder('old one')]));
  await view.settle();
  assert.match(said(), /new one/);
  assert.doesNotMatch(said(), /old one/);
});

test('a sign-out clears it, also from a late answer; a new pairing reads afresh', async (t) => {
  const late = held();
  const { view, said } = await shown(t, { 'GET /api/scheduled': (n) => (n === 0 ? late.promise : { tasks: [] }) });
  signedOut();
  late.give({ tasks: [task('Call the bank', at(15, 16))] });
  await view.settle();
  assert.equal(said(), '');
  paired();
  await view.settle();
  assert.match(said(), /Water the plants.*No tasks/);
});

test('Home shows it with the greeting only, not when signed out, and the shell gives it the way to a screen', () => {
  const source = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
  const home = source('../HomeScreen.tsx');
  const [greeting] = home.slice(home.indexOf('{fresh ? (')).split('<Messages ');
  assert.match(greeting, /\{!props\.signedOut && <Agenda active=\{props\.active\} reachable=\{props\.reachable\} open=\{props\.openScreen\} \/>\}/);
  assert.equal(home.match(/<Agenda /g).length, 1);
  const [shellHome] = source('../../shell/MobileShell.tsx').split('<HomeScreen')[1].split('/>');
  assert.match(shellHome, /openScreen=\{openScreen\}/);
});
