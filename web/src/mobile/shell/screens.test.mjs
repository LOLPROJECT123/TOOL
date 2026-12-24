// Leaving a screen, and a list answer that comes late, on the real screens.

import assert from 'node:assert/strict';
import test from 'node:test';
import { answer, button, find, gateway, held, mount, words } from './testing/screenStand.mjs';

const { default: Scheduled } = await import('../scheduled/ScheduledScreen.tsx');
const { default: Images } = await import('../images/ImagesScreen.tsx');
const { default: Projects } = await import('../projects/ProjectsScreen.tsx');

const { default: TempChat } = await import('../temp/TempChatScreen.tsx');
const { paired } = await import('./reach.ts');

test('Temporary chat: a new pairing empties it before the page is reloaded', async () => {
  gateway({ 'GET /api/privacy': () => ({}), 'GET /api/models': () => ({}) });
  const view = mount(TempChat);
  await view.settle();
  assert.doesNotMatch(words(view.tree), /temporary chat is closed/);
  paired();
  await view.settle();
  assert.match(words(view.tree), /temporary chat is closed/);
  view.unmount();
});

const event = (value) => ({ preventDefault() {}, target: { value } });
const refused = answer(409, { error: 'Busy' });

async function createTask(view, title) {
  button(view.tree, 'New task').props.onClick();
  await view.settle();
  find(view.tree, (e) => e.type === 'input' && e.props.maxLength !== undefined).props.onChange(event(title));
  await view.settle();
  find(view.tree, (e) => e.props.id === 'sched-prompt').props.onChange(event('Do it'));
  await view.settle();
  button(view.tree, 'Recurring').props.onClick();
  await view.settle();
  find(view.tree, (e) => e.type === 'form').props.onSubmit(event());
  await view.settle();
}

async function createChat(view, title) {
  button(view.tree, 'New chat').props.onClick();
  await view.settle();
  find(view.tree, (e) => e.type === 'input').props.onChange(event(title));
  await view.settle();
  find(view.tree, (e) => e.type === 'form').props.onSubmit(event());
  await view.settle();
}

test('Scheduled: a failure after leaving is there on return', async () => {
  const sent = held();
  gateway({ 'GET /api/scheduled': () => ({ tasks: [] }), 'POST /api/scheduled': () => sent.promise });
  const view = mount(Scheduled);
  await view.settle();
  await createTask(view, 'Left task');
  view.unmount();
  sent.give(refused);
  await view.settle();
  const back = mount(Scheduled);
  await back.settle();
  assert.match(words(back.tree), /Could not create "Left task"/);
  back.unmount();
});

test('Scheduled: an older list answer does not take a new task away', async () => {
  const first = held();
  const task = {
    id: 't1', title: 'Fresh task', prompt: 'Do it', schedule_kind: 'recurring', run_at: null, interval: 'daily',
    cron_expr: null, event_trigger: null, notify_channel: 'app', status: 'active', last_run_at: null,
    next_run_at: null, created_at: '', updated_at: '',
  };
  let made = false;
  gateway({
    'GET /api/scheduled': (n) => (n === 0 ? first.promise : { tasks: made ? [task] : [] }),
    'POST /api/scheduled': () => {
      made = true;
      return { task };
    },
  });
  const view = mount(Scheduled);
  await view.settle();
  await createTask(view, 'Fresh task');
  first.give({ tasks: [] });
  await view.settle();
  assert.match(words(view.tree), /Fresh task/);
  view.unmount();
});

test('Images: a failure after leaving is there on return', async () => {
  const sent = held();
  gateway({
    'GET /api/images': () => ({ images: [] }),
    'GET /api/images/templates': () => ({ templates: [] }),
    'POST /api/images/create': () => sent.promise,
  });
  const view = mount(Images, {});
  await view.settle();
  button(view.tree, 'Make a pattern').props.onClick();
  await view.settle();
  const sheet = () => find(view.tree, (e) => e.props.title === 'Make a pattern');
  find(sheet(), (e) => e.type === 'textarea').props.onChange(event('Left pattern'));
  await view.settle();
  button(sheet(), 'Make a pattern').props.onClick();
  await view.settle();
  view.unmount();
  sent.give(refused);
  await view.settle();
  const back = mount(Images, {});
  await back.settle();
  assert.match(words(back.tree), /Could not make pattern "Left pattern"/);
  back.unmount();
});

test('Images: an older list answer does not take a new pattern away', async () => {
  const first = held();
  const image = {
    id: 'n1', parent_id: null, prompt: 'Fresh waves', aspect: '1:1', style: 'minimal', backend: 'local', bytes: 1,
    svg: '<svg/>', created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
  };
  let made = false;
  gateway({
    'GET /api/images': (n) => (n === 0 ? first.promise : { images: made ? [image] : [] }),
    'GET /api/images/templates': () => ({ templates: [] }),
    'POST /api/images/create': () => {
      made = true;
      return { image };
    },
  });
  const view = mount(Images, {});
  await view.settle();
  button(view.tree, 'Make a pattern').props.onClick();
  await view.settle();
  const sheet = () => find(view.tree, (e) => e.props.title === 'Make a pattern');
  find(sheet(), (e) => e.type === 'textarea').props.onChange(event('Fresh waves'));
  await view.settle();
  button(sheet(), 'Make a pattern').props.onClick();
  await view.settle();
  first.give({ images: [] });
  await view.settle();
  assert.match(words(view.tree), /Fresh waves/);
  view.unmount();
});

test('Images: after a lost answer the new variations are counted', async () => {
  const pattern = (id, parent_id) => ({
    id, parent_id, prompt: 'Waves', aspect: '1:1', style: 'minimal', backend: 'local', bytes: 1, svg: '<svg/>',
    created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
  });
  let images = [pattern('p1', null), pattern('old', 'p1')];
  gateway({
    'GET /api/images': () => ({ images }),
    'GET /api/images/templates': () => ({ templates: [] }),
    'POST /api/images/p1/variations': () => {
      images = [pattern('v1', 'p1'), pattern('v2', 'p1'), pattern('other', 'old'), ...images];
      return answer(500, {});
    },
  });
  const view = mount(Images, { itemId: 'p1' });
  await view.settle();
  button(view.tree, 'Variations (2)').props.onClick();
  await view.settle();
  assert.match(words(view.tree), /2 new variations of “Waves” are in the list now/);
  view.unmount();
});

const listedTask = (title, more) => ({
  id: title, title, prompt: 'Do it', schedule_kind: 'recurring', run_at: null, interval: 'daily', cron_expr: '0 9 * * *',
  event_trigger: null, notify_channel: 'inbox', status: 'active', last_run_at: null, next_run_at: null,
  created_at: '', updated_at: '', ...more,
});

for (const [how, reread] of [
  ['slow', () => new Promise(() => {})],
  ['failed', () => answer(500, {})],
]) {
  test(`Scheduled: the list stays on screen during a ${how} reread after a save`, async () => {
    gateway({
      'GET /api/scheduled': (n) => (n < 2 ? { tasks: [listedTask('Old task')] } : reread()),
      'POST /api/scheduled': () => ({ task: listedTask('Saved task') }),
    });
    const view = mount(Scheduled);
    await view.settle();
    await createTask(view, 'Saved task');
    // The list is what holds the focus: it must not leave the screen.
    const rows = words(find(view.tree, (e) => e.type === 'ul'));
    assert.match(rows, /Saved task/);
    assert.match(rows, /Old task/);
    assert.doesNotMatch(words(view.tree), /Loading|Could not load/);
    view.unmount();
  });
}

for (const [what, more, said] of [
  ['the same', {}, /“Lost task” is in the list now/],
  ['another', { interval: 'weekly' }, /“Lost task” is not in the list/],
]) {
  test(`Scheduled: after a lost answer, ${what} schedule in the list is told apart`, async () => {
    let made = false;
    gateway({
      'GET /api/scheduled': () => ({ tasks: made ? [listedTask('Lost task', more)] : [] }),
      'POST /api/scheduled': () => {
        made = true;
        return answer(500, {});
      },
    });
    const view = mount(Scheduled);
    await view.settle();
    await createTask(view, 'Lost task');
    assert.match(words(view.tree), said);
    view.unmount();
  });
}

for (const [what, model_id, said] of [
  ['the same', 'qwen3-4b-local', /“Lost chat” is in your recent chats now/],
  ['another', 'other-model', /“Lost chat” is not in your recent chats/],
]) {
  test(`New chat: after a lost answer, ${what} chat in the list is told apart`, async () => {
    let made = false;
    const chat = {
      id: 'l1', title: 'Lost chat', workspace_id: 'default', privacy_class: 'local_only', model_id,
      provider: 'local_builtin', status: 'idle', created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
    };
    gateway({
      'GET /api/sessions': () => (made ? [chat] : []),
      'GET /api/inbox': () => ({ needs_you: [] }),
      'POST /api/sessions': () => {
        made = true;
        return answer(500, {});
      },
    });
    const view = mount(Projects);
    await view.settle();
    await createChat(view, 'Lost chat');
    assert.match(words(view.tree), said);
    view.unmount();
  });
}

const inbox = () => ({ needs_you: [] });

test('Projects: a failure after leaving is there on return', async () => {
  const sent = held();
  gateway({ 'GET /api/sessions': () => [], 'GET /api/inbox': inbox, 'POST /api/sessions': () => sent.promise });
  const view = mount(Projects);
  await view.settle();
  await createChat(view, 'Left chat');
  view.unmount();
  sent.give(refused);
  await view.settle();
  const back = mount(Projects);
  await back.settle();
  assert.match(words(back.tree), /Could not create "Left chat"/);
  back.unmount();
});

test('Projects: an older list answer does not take a new chat away', async () => {
  const first = held();
  let made = false;
  const chat = {
    id: 's1', title: 'Fresh chat', workspace_id: 'default', privacy_class: 'local_only', model_id: 'qwen3-4b-local',
    provider: 'local_builtin', status: 'idle', created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
  };
  gateway({
    'GET /api/sessions': (n) => (n === 0 ? first.promise : made ? [chat] : []),
    'GET /api/inbox': inbox,
    'POST /api/sessions': () => {
      made = true;
      return chat;
    },
  });
  const view = mount(Projects);
  await view.settle();
  await createChat(view, 'Fresh chat');
  first.give([]);
  await view.settle();
  assert.doesNotMatch(words(view.tree), /No chats yet/);
  view.unmount();
});
