// The Scheduled screen as a reminder list, on the real component (#140).

import assert from 'node:assert/strict';
import test from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: ScheduledScreen } = await import('./ScheduledScreen.tsx');
const { buildTaskPayload, emptyDraft, formatTimestamp, splitEvents } = await import('./model.ts');

const task = {
  id: 't1',
  title: 'Water the plants',
  prompt: 'Both of them',
  schedule_kind: 'recurring',
  run_at: null,
  interval: 'daily',
  cron_expr: '0 9 * * *',
  event_trigger: null,
  notify_channel: 'inbox',
  status: 'active',
  last_run_at: null,
  next_run_at: '2030-06-16T09:00:00+00:00',
  created_at: '',
  updated_at: '',
};
const reminder = { key: 'reminder.t1', event: 'r1', kind: 'reminder', title: 'Water the plants', due: '2026-12-20T09:00:00+00:00', late: true, earlier: 2, at_least: false };
const report = (notices = [], unread = []) => ({ notices, chat_gaps: [], unread, limits: [] });
const AWAY = 'POST /api/notices/reminder.t1/put-away';
const HISTORY = 'GET /api/scheduled/t1/history';
const UNREAD = 'Could not read the reminders, so some may be due.';

async function screen(routes = {}, tasks = [task]) {
  gateway({ 'GET /api/scheduled': () => ({ tasks }), 'GET /api/notices': () => report(), ...routes });
  const view = mount(ScheduledScreen);
  await view.settle();
  return view;
}
const press = async (view, label) => {
  button(view.tree, label).props.onClick();
  await view.settle();
};
const has = (tree, label) => elements(tree).some((e) => e.type === 'button' && words(e).trim() === label);

test('it says that TOOL reminds and never runs, and when reminders show', async () => {
  const view = await screen();
  const said = words(view.tree);
  assert.ok(said.includes('TOOL reminds you of these tasks. It never runs them.'));
  assert.ok(said.includes('Reminders show here and in Needs you; no alert is sent.'));
  assert.ok(said.includes('They show while TOOL is running, and late ones after it starts again.'));
  assert.ok(said.includes('Next reminder: '));
  assert.ok(!said.includes('Last run'));
  assert.ok(!said.includes("can't run tasks yet"));
});

test('due reminders are shown, without other notices, and put away as the notice is', async () => {
  let listed = [reminder, { key: 'chat-failures', event: '1', kind: 'chat_failures', count: 3, at_least: false }];
  let sent;
  const view = await screen({
    'GET /api/notices': () => report(listed),
    [AWAY]: () => ((listed = []), { ok: true }),
  });
  assert.ok(words(view.tree).includes('“Water the plants” was due'));
  assert.ok(words(view.tree).includes('is shown late. 2 earlier reminders of it came before.'));
  assert.ok(!words(view.tree).includes('chat repl'));
  const fetched = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (init?.method === 'POST') sent = JSON.parse(init.body);
    return fetched(url, init);
  };
  await press(view, 'Put away');
  assert.deepEqual(sent, { event: 'r1' });
  assert.ok(words(view.tree).includes('Nothing due.'));
  assert.ok(!has(view.tree, 'Put away'));
});

test('a failed read is said, never nothing due', async () => {
  for (const failed of [
    () => answer(500, { error: 'no' }),
    () => ({ notices: [] }),
    () => report([], ['reminders']),
    () => Promise.reject(new TypeError('lost')),
  ]) {
    let fail = true;
    const view = await screen({ 'GET /api/notices': () => (fail ? failed() : report()) });
    assert.ok(words(view.tree).includes(UNREAD), String(failed));
    assert.ok(!words(view.tree).includes('Nothing due.'), String(failed));
    fail = false;
    await press(view, 'Check again');
    assert.ok(words(view.tree).includes('Nothing due.'), String(failed));
    assert.ok(!words(view.tree).includes(UNREAD));
  }
});

test('nothing due is not said before the reminders were read', async () => {
  const late = held();
  const view = await screen({ 'GET /api/notices': () => late.promise });
  assert.ok(!words(view.tree).includes('Nothing due.'));
  late.give(report());
  await view.settle();
  assert.ok(words(view.tree).includes('Nothing due.'));
});

test('a put-away that fails or is lost says so, and the reminder stays', async () => {
  for (const [given, said] of [
    [() => answer(409, { error: 'This notice has changed. Look again.' }), 'Could not put the reminder away. This notice has changed. Look again.'],
    [() => Promise.reject(new TypeError('lost')), 'Could not confirm that the reminder was put away.'],
  ]) {
    const view = await screen({ 'GET /api/notices': () => report([reminder]), [AWAY]: given });
    await press(view, 'Put away');
    assert.ok(words(view.tree).includes(said), words(view.tree));
    assert.ok(has(view.tree, 'Put away'));
  }
});

test('history says reminded, and what an earlier button saved is not a run', async () => {
  const at = '2026-12-20T09:00:00+00:00';
  const view = await screen({
    [HISTORY]: () => ({
      history: [
        { id: 'a', task_id: 't1', status: 'skipped', started_at: at, finished_at: null, summary: 'Reminder: this was due 2026-12-20 09:00 UTC. Nothing was run.' },
        { id: 'b', task_id: 't1', status: 'skipped', started_at: at, finished_at: at, summary: 'Manually triggered (intent recorded; scheduled tasks do not run shell commands directly).' },
      ],
    }),
  });
  button(view.tree, 'History').props.onClick();
  await view.settle();
  const said = words(view.tree);
  assert.ok(said.includes('Reminded'));
  assert.ok(said.includes('Not run'));
  assert.ok(said.includes('“Run now” was pressed in an earlier version. Nothing was run.'));
  assert.ok(!said.includes('Skipped') && !said.includes('Manually triggered') && !said.includes('Finished'));
});

test('an empty history speaks of reminders', async () => {
  const view = await screen({ [HISTORY]: () => ({ history: [] }) });
  await press(view, 'History');
  assert.ok(words(view.tree).includes('No reminders yet.'));
});

const eventTask = (trigger) => ({ ...task, schedule_kind: 'event', interval: null, cron_expr: null, event_trigger: trigger, next_run_at: null });
const CANNOT = "TOOL can't notice this event yet, so it won't remind you.";
const APPROVAL = 'Reminds you when an approval is approved or rejected, not when one expires.';
const REPLY = 'Reminds you when a reply in one of your chats has finished. Not for stopped or failed replies, bots or temporary chats.';
const offered = (view) => elements(view.tree).filter((e) => e.type === 'option').map((e) => e.props.value);
const choose = async (view, value) => {
  find(view.tree, (e) => e.props.id === 'sched-event').props.onChange({ target: { value } });
  await view.settle();
};

test('each event says when it reminds', async () => {
  for (const [trigger, said] of [['on_approval_resolved', `Approval decided · ${APPROVAL}`], ['on_session_complete', `Chat reply finished · ${REPLY}`]]) {
    const view = await screen({}, [eventTask(trigger)]);
    assert.ok(words(view.tree).includes(said), words(view.tree));
    assert.ok(!words(view.tree).includes('Next reminder'));
  }
});

test('a new task is not offered an event TOOL cannot notice', async () => {
  const view = await screen();
  await press(view, 'New task');
  await press(view, 'Event');
  assert.deepEqual(offered(view), ['on_session_complete', 'on_approval_resolved']);
  assert.ok(words(view.tree).includes(REPLY));
  await choose(view, 'on_approval_resolved');
  assert.ok(words(view.tree).includes(APPROVAL));
  assert.ok(!words(view.tree).includes("Events don't remind yet."));
});

test('a task saved with such an event stays, says so, and can be edited and deleted', async () => {
  const view = await screen({}, [eventTask('on_workspace_change')]);
  assert.ok(words(view.tree).includes(`Workspace changed · ${CANNOT}`));
  assert.ok(has(view.tree, 'Delete'));
  await press(view, 'Edit');
  assert.deepEqual(offered(view), ['on_session_complete', 'on_approval_resolved', 'on_workspace_change']);
  assert.equal(words(view.tree).split(CANNOT).length, 3);
  // Its own event stays on offer while another is tried.
  await choose(view, 'on_approval_resolved');
  assert.deepEqual(offered(view), ['on_session_complete', 'on_approval_resolved', 'on_workspace_change']);
  // Only the card of the list still says it.
  assert.equal(words(view.tree).split(CANNOT).length, 2);
});

test('an event name TOOL does not know is shown as it is on its task', async () => {
  const view = await screen({}, [eventTask('on_moon_phase')]);
  assert.ok(words(view.tree).includes(`on_moon_phase · ${CANNOT}`), words(view.tree));
});

/** An event reminder as the gateway lists it. */
const happened = (fields) => ({
  key: 'reminder.t1', event: 'r1', kind: 'reminder', title: 'Water the plants', due: '2026-12-20T14:05:00+00:00',
  late: false, earlier: 0, at_least: false, happened: 'on_approval_resolved', times: 3, ...fields,
});

test('saving such a task with a new title keeps its event', async () => {
  const saved = eventTask('on_workspace_change');
  let sent;
  const view = await screen({ 'PUT /api/scheduled/t1': () => ({ task: saved }) }, [saved]);
  const fetched = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (init?.method === 'PUT') sent = JSON.parse(init.body);
    return fetched(url, init);
  };
  await press(view, 'Edit');
  find(view.tree, (e) => e.props.id === 'sched-title').props.onChange({ target: { value: 'Water them' } });
  await view.settle();
  find(view.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault: () => {} });
  await view.settle();
  assert.equal(sent?.title, 'Water them');
  assert.equal(sent.event_trigger, 'on_workspace_change');
});

test('an event reminder is listed with its event and how often since when', async () => {
  const at = formatTimestamp('2026-12-20T14:05:00+00:00');
  const unknown = `, first at ${at}. How often is not known.`;
  for (const [fields, said] of [
    [{}, `an approval was decided, 3 times since ${at}.`],
    [{ happened: 'on_session_complete', times: 1 }, `a chat reply finished at ${at}.`],
    [{ times: undefined }, `an approval was decided${unknown}`],
    [{ times: 0 }, `an approval was decided${unknown}`],
    [{ times: '3' }, `an approval was decided${unknown}`],
    [{ times: 2.5 }, `an approval was decided${unknown}`],
    [{ happened: 'on_moon_phase' }, `on_moon_phase, 3 times since ${at}.`],
    [{ happened: 7, times: 1 }, `an event at ${at}.`],
    [{ earlier: 1 }, `an approval was decided, 3 times since ${at}. 1 earlier reminder of it came before.`],
    [{ earlier: 4, at_least: true }, `an approval was decided, 3 times since ${at}. At least 4 earlier reminders of it came before.`],
  ]) {
    // No task is needed to say it.
    const view = await screen({ 'GET /api/notices': () => report([happened(fields)]) }, []);
    assert.ok(words(view.tree).includes(`Reminder: “Water the plants”: ${said}`), `${JSON.stringify(fields)} ${words(view.tree)}`);
    assert.ok(!words(view.tree).includes('was due'));
    assert.ok(!words(view.tree).includes(UNREAD));
    assert.ok(has(view.tree, 'Put away'));
  }
});

test('the event fields are taken off before the answer is read, so an odd one spoils nothing', () => {
  const { rest } = splitEvents(report([happened({ times: 'many' }), reminder]));
  assert.equal(rest.notices.length, 2);
  assert.ok(rest.notices.every((n) => !('happened' in n) && !('times' in n)));
});

test('a timed reminder beside an event reminder keeps its own words', async () => {
  const view = await screen({ 'GET /api/notices': () => report([happened({ key: 'reminder.t2', title: 'Other' }), reminder]) });
  assert.ok(words(view.tree).includes('“Water the plants” was due'));
  assert.ok(words(view.tree).includes('“Other”: an approval was decided'));
});

test('the history row of an event reminder reads as reminded, in the words of the gateway', async () => {
  const summary = 'Reminder: “Water the plants”: an approval was decided, 3 times since 2026-12-20 14:05 UTC. Nothing was run.';
  const view = await screen({
    [HISTORY]: () => ({ history: [{ id: 'a', task_id: 't1', status: 'skipped', started_at: reminder.due, finished_at: null, summary }] }),
  });
  await press(view, 'History');
  assert.ok(words(view.tree).includes(summary));
  assert.ok(words(view.tree).includes('Reminded'));
  assert.ok(!words(view.tree).includes('Skipped'));
});

test('a row that was really skipped still reads skipped', async () => {
  const view = await screen({
    [HISTORY]: () => ({
      history: [{ id: 'a', task_id: 't1', status: 'skipped', started_at: reminder.due, finished_at: null, summary: 'The computer was asleep.' }],
    }),
  });
  await press(view, 'History');
  assert.ok(words(view.tree).includes('Skipped'));
  assert.ok(!words(view.tree).includes('Reminded'));
});

test('a stored phone or desktop alert is not available, and none can be chosen', async () => {
  for (const [channel, said] of [['local_toast', 'Desktop alert: not available'], ['phone_push', 'Phone alert: not available']]) {
    const view = await screen({}, [{ ...task, notify_channel: channel }]);
    assert.ok(words(view.tree).includes(said));
  }
  const view = await screen();
  assert.ok(!words(view.tree).includes('not available'));
  await press(view, 'New task');
  const values = elements(view.tree).map((e) => e.props.value);
  assert.ok(!values.includes('local_toast') && !values.includes('phone_push'));
  assert.equal(buildTaskPayload({ ...emptyDraft(), title: 't', prompt: 'p' }).payload.notify_channel, 'inbox');
});

test('the text of a task is called a note to yourself', async () => {
  const view = await screen();
  await press(view, 'New task');
  assert.ok(words(view.tree).includes('Note to yourself'));
  assert.ok(!words(view.tree).includes('Instructions'));
  assert.equal(find(view.tree, (e) => e.type === 'textarea').props.placeholder, 'What do you want to remember?');
  const draft = { ...emptyDraft(), title: 't' };
  assert.equal(buildTaskPayload(draft).error, 'Write a note to yourself.');
  assert.equal(buildTaskPayload({ ...draft, prompt: 'a'.repeat(16001) }).error, 'The note must be at most 16,000 characters.');
});

test('the reminders are read again when the page is shown again, and it says when', async (t) => {
  const listeners = [];
  const real = [document.addEventListener, window.addEventListener];
  document.addEventListener = window.addEventListener = (_type, fn) => listeners.push(fn);
  t.after(() => ([document.addEventListener, window.addEventListener] = real));
  let listed = [];
  const view = await screen({ 'GET /api/notices': () => report(listed) });
  assert.match(words(view.tree), /Nothing due\. Read at \d/);
  listed = [reminder];
  listeners.forEach((fn) => fn());
  await view.settle();
  assert.ok(has(view.tree, 'Put away'));
  assert.match(words(view.tree), /Read at \d/);
  assert.ok(has(view.tree, 'Check again'), 'also with reminders listed');
});

test('while one is put away it says so, and a second press sends nothing', async () => {
  const answered = held();
  let posts = 0;
  const view = await screen({ 'GET /api/notices': () => report([reminder]), [AWAY]: () => ((posts += 1), answered.promise) });
  const first = button(view.tree, 'Put away');
  first.props.onClick();
  first.props.onClick();
  await view.settle();
  const busy = button(view.tree, 'Putting away…');
  assert.equal(busy.props['aria-disabled'], true);
  busy.props.onClick();
  await view.settle();
  assert.equal(posts, 1);
  answered.give({ ok: true });
  await view.settle();
  assert.equal(button(view.tree, 'Put away').props['aria-disabled'], false);
});

test('a put-away with no answer ends after a minute, unconfirmed, and reads again', async (t) => {
  const real = AbortSignal.timeout;
  const limits = [];
  AbortSignal.timeout = (ms) => {
    const made = new AbortController();
    limits.push({ ms, end: () => made.abort() });
    return made.signal;
  };
  t.after(() => (AbortSignal.timeout = real));
  let reads = 0;
  const view = await screen({ 'GET /api/notices': () => ((reads += 1), report([reminder])) });
  const fetched = globalThis.fetch;
  globalThis.fetch = (url, init) =>
    init?.method === 'POST'
      ? new Promise((_, reject) => init.signal?.addEventListener('abort', () => reject(new DOMException('', 'AbortError'))))
      : fetched(url, init);
  const before = limits.length;
  await press(view, 'Put away');
  const limit = limits.slice(before).find((l) => l.ms === 60000);
  assert.ok(limit, 'a limit of 60 s');
  limit.end();
  await view.settle();
  assert.ok(words(view.tree).includes('Could not confirm that the reminder was put away.'));
  assert.equal(reads, 2);
  assert.ok(has(view.tree, 'Put away'));
});

test('an older reminder answer that comes late changes nothing', async () => {
  const older = held();
  const listeners = [];
  const real = window.addEventListener;
  window.addEventListener = (_type, fn) => listeners.push(fn);
  const view = await screen({ 'GET /api/notices': (n) => (n === 0 ? older.promise : report()) });
  window.addEventListener = real;
  listeners.forEach((fn) => fn());
  await view.settle();
  assert.ok(words(view.tree).includes('Nothing due.'));
  older.give(report([reminder]));
  await view.settle();
  assert.ok(words(view.tree).includes('Nothing due.'));
  assert.ok(!has(view.tree, 'Put away'));
});

test('a one-time task that was used has no next reminder', async () => {
  const used = { ...task, schedule_kind: 'one_time', run_at: '2026-01-01T09:00:00+00:00', interval: null, cron_expr: null, next_run_at: null };
  const view = await screen({}, [used]);
  assert.ok(words(view.tree).includes('Next reminder: none'));
});

test('the example title is something to be reminded of', async () => {
  const view = await screen();
  await press(view, 'New task');
  assert.equal(find(view.tree, (e) => e.props.id === 'sched-title').props.placeholder, 'Water the plants');
});
test('the put-away button is named for its reminder, also while it is under way', async () => {
  const answered = held();
  const view = await screen({ 'GET /api/notices': () => report([reminder]), [AWAY]: () => answered.promise });
  const name = () => find(view.tree, (e) => e.type === 'button' && /^Put(ting)? ?away/i.test(words(e).trim())).props['aria-label'];
  assert.equal(name(), 'Put away: Water the plants');
  await press(view, 'Put away');
  assert.equal(name(), 'Putting away: Water the plants');
  answered.give({ ok: true });
  await view.settle();
});

/** The screen, and what makes it be shown again. */
async function shownAgain(t, routes) {
  const listeners = [];
  const real = window.addEventListener;
  window.addEventListener = (_type, fn) => listeners.push(fn);
  t.after(() => (window.addEventListener = real));
  const view = await screen(routes);
  const show = async () => {
    listeners.forEach((fn) => fn());
    await view.settle();
  };
  return { view, show };
}

const later = { ...task, next_run_at: '2031-02-03T09:00:00+00:00' };

test('shown again, the tasks are read again and a form stays as filled in', async (t) => {
  const { view, show } = await shownAgain(t, { 'GET /api/scheduled': (n) => ({ tasks: [n === 0 ? task : later] }) });
  await press(view, 'New task');
  const title = () => find(view.tree, (e) => e.props.id === 'sched-title');
  title().props.onChange({ target: { value: 'Half typed' } });
  await view.settle();
  await show();
  assert.ok(words(view.tree).includes('2031'));
  assert.ok(!words(view.tree).includes('2030'));
  assert.equal(title().props.value, 'Half typed');
});

test('an older list of tasks that comes late changes nothing', async (t) => {
  const older = held();
  const { view, show } = await shownAgain(t, {
    'GET /api/scheduled': (n) => (n === 1 ? older.promise : { tasks: [n === 0 ? task : later] }),
  });
  await show();
  await show();
  older.give({ tasks: [task] });
  await view.settle();
  assert.ok(words(view.tree).includes('2031') && !words(view.tree).includes('2030'));
});

test('a list asked for before a pause does not undo it', async (t) => {
  const older = held();
  const paused = { ...task, status: 'paused' };
  const { view, show } = await shownAgain(t, {
    'GET /api/scheduled': (n) => (n === 0 ? { tasks: [task] } : n === 1 ? older.promise : { tasks: [paused] }),
    'POST /api/scheduled/t1/pause': () => ({ task: paused }),
  });
  await show();
  await press(view, 'Pause');
  older.give({ tasks: [task] });
  await view.settle();
  assert.ok(has(view.tree, 'Resume'));
});