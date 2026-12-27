// Opening a library result, on the real screen.

import assert from 'node:assert/strict';
import test, { beforeEach } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Library } = await import('./LibraryScreen.tsx');
const { signedOut } = await import('../shell/reach.ts');

const row = (id, kind, title) => ({ id, kind, title, subtitle: `about ${title}`, snippet: '', bytes: null, updated_at: null });
const CHAT = row('chat:s1', 'chats', 'Trip plans');
const PICTURE = row('image:i1', 'images', 'Blue waves');
const FILE = row('file:docs/a.md', 'files', 'a.md');
const image = { id: 'i1', prompt: 'Blue waves', aspect: '1:1', style: 'minimal', svg: '<svg/>' };
const bucket = { readable: true, bytes: 1, count: 1, error: null };
const storage = { total_bytes: 3, workspace: bucket, images: bucket, database: bucket, chats: bucket };
const found = (results) => ({ query: '', kind: 'all', results, truncated: false, errors: [] });

const calls = [];
/** A gateway for the library; every call is written down. */
function serve(routes = {}) {
  calls.length = 0;
  gateway({
    'GET /api/library/storage': () => storage,
    'GET /api/library/search?q=&kind=all': () => found([CHAT, PICTURE, FILE]),
    ...routes,
  });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    calls.push(`${init?.method ?? 'GET'} ${input}`);
    return real(input, init);
  };
}

/** The first search waits 180 ms. */
async function searched(view) {
  await view.settle();
  await new Promise((r) => setTimeout(r, 220));
  await view.settle();
}

async function start(props = {}) {
  const opened = [];
  const view = mount(Library, { itemId: null, openChat: (id) => opened.push(id), ...props });
  await searched(view);
  return { view, opened };
}

const opener = (view, name) => find(view.tree, (e) => e.type === 'button' && e.props['aria-label'] === name);
const openers = (view) => elements(view.tree).filter((e) => e.type === 'button' && /^Open /.test(e.props['aria-label'] ?? ''));
const tap = async (view, name) => {
  opener(view, name).props.onClick();
  await view.settle();
};
const alerts = (view) => elements(view.tree).filter((e) => e.props.role === 'alert').map(words).join(' ');

beforeEach(() => signedOut());

test('chats and pictures are buttons with a name; a file is not, and says so', async () => {
  serve();
  const { view } = await start();
  assert.deepEqual(openers(view).map((b) => b.props['aria-label']), ['Open chat: Trip plans', 'Open picture: Blue waves']);
  for (const b of openers(view)) {
    assert.ok(elements(b).some((e) => e.props.id === b.props['aria-describedby']), 'the details are read out');
  }
  assert.match(words(view.tree), /Files can't be opened on the phone yet\./);
  view.unmount();
});

test('a chat that is there is opened, with reads only', async () => {
  serve({ 'GET /api/sessions': () => [{ id: 's1' }] });
  const { view, opened } = await start();
  await tap(view, 'Open chat: Trip plans');
  assert.deepEqual(opened, ['s1']);
  assert.deepEqual(calls.filter((c) => !c.startsWith('GET ')), []);
  view.unmount();
});

test('without a way to open chats, a chat is not a button', async () => {
  serve();
  const { view } = await start({ openChat: undefined });
  assert.deepEqual(openers(view).map((b) => b.props['aria-label']), ['Open picture: Blue waves']);
  assert.match(words(view.tree), /This can't be opened on the phone yet\./);
  view.unmount();
});

test('a chat deleted meanwhile is said to be gone, and is no longer a button', async () => {
  serve({ 'GET /api/sessions': () => [] });
  const { view, opened } = await start();
  await tap(view, 'Open chat: Trip plans');
  assert.deepEqual(opened, []);
  assert.match(alerts(view), /“Trip plans” is gone\./);
  assert.doesNotMatch(words(view.tree), /Could not read/);
  assert.equal(openers(view).length, 1);
  view.unmount();
});

for (const [what, reply] of [
  ['a refused read', () => answer(500, { error: 'Disk trouble' })],
  ['an answer that is no list', () => ({ sessions: [] })],
  ['a list with a row that has no id', () => [{}]],
]) {
  test(`${what} is "could not read", never "gone"`, async () => {
    serve({ 'GET /api/sessions': reply });
    const { view, opened } = await start();
    await tap(view, 'Open chat: Trip plans');
    assert.deepEqual(opened, []);
    assert.match(alerts(view), /Could not read whether “Trip plans” is still there\./);
    assert.doesNotMatch(words(view.tree), /is gone/);
    opener(view, 'Open chat: Trip plans');
    view.unmount();
  });
}

test('a picture opens over the list, and closing leaves the search as it was', async () => {
  serve({ 'GET /api/images': () => ({ images: [image] }) });
  const { view } = await start();
  await tap(view, 'Open picture: Blue waves');
  const sheet = find(view.tree, (e) => e.props.title === 'Pattern, made on this computer');
  assert.match(find(sheet, (e) => e.type === 'img').props.alt, /Blue waves/);
  assert.deepEqual(calls.filter((c) => !c.startsWith('GET ')), []);
  sheet.props.onClose();
  await view.settle();
  assert.ok(!elements(view.tree).some((e) => e.type === 'img'));
  assert.equal(openers(view).length, 2);
  view.unmount();
});

test('a picture deleted meanwhile is gone; a failed read is not', async () => {
  serve({ 'GET /api/images': (n) => (n === 0 ? answer(500, { error: 'No' }) : { images: [] }) });
  const { view } = await start();
  await tap(view, 'Open picture: Blue waves');
  assert.match(alerts(view), /Could not read whether “Blue waves” is still there\./);
  assert.doesNotMatch(words(view.tree), /is gone/);
  await tap(view, 'Open picture: Blue waves');
  assert.match(alerts(view), /“Blue waves” is gone\./);
  assert.doesNotMatch(words(view.tree), /Could not read whether/);
  view.unmount();
});

test('an answer that comes after leaving, or after a new search, opens nothing', async () => {
  for (const leave of [(view) => view.unmount(), async (view) => {
    button(view.tree, 'Files').props.onClick();
    await view.settle();
  }]) {
    const read = held();
    serve({ 'GET /api/sessions': () => read.promise, 'GET /api/library/search?q=&kind=files': () => found([FILE]) });
    const { view, opened } = await start();
    await tap(view, 'Open chat: Trip plans');
    await leave(view);
    read.give([{ id: 's1' }]);
    await view.settle();
    assert.deepEqual(opened, []);
    view.unmount();
  }
});

/** The page's own listeners, so that a test can press somewhere else. */
const listening = { click: new Set(), pointerdown: new Set() };
globalThis.document.addEventListener = (type, fn) => listening[type]?.add(fn);
globalThis.document.removeEventListener = (type, fn) => listening[type]?.delete(fn);
const pageEvent = (type, target) => [...listening[type]].forEach((fn) => fn({ type, target }));
const stillListening = () => listening.click.size + listening.pointerdown.size;

test('anything pressed since drops the late answer, a picture too', async () => {
  for (const [kind, name, route, body] of [
    ['a chat', 'Open chat: Trip plans', 'GET /api/sessions', [{ id: 's1' }]],
    ['a picture', 'Open picture: Blue waves', 'GET /api/images', { images: [image] }],
  ]) {
    // A click anywhere (the Recent button), or a finger held on a tab, outside the list.
    for (const type of ['click', 'pointerdown']) {
      const read = held();
      serve({ [route]: () => read.promise });
      const { view, opened } = await start();
      await tap(view, name);
      pageEvent(type, 'recent button');
      read.give(body);
      await view.settle();
      assert.deepEqual(opened, [], `${kind}, ${type}`);
      assert.ok(!elements(view.tree).some((e) => e.type === 'img'), `${kind}, ${type}`);
      assert.doesNotMatch(words(view.tree), /Opening/);
      assert.equal(stillListening(), 0);
      view.unmount();
    }
  }
});

test('a finger that scrolls the list keeps the answer', async () => {
  const read = held();
  serve({ 'GET /api/sessions': () => read.promise });
  const { view, opened } = await start();
  find(view.tree, (e) => e.type === 'div' && e.props.ref).props.ref.current = { contains: (t) => t === 'a row' };
  await tap(view, 'Open chat: Trip plans');
  pageEvent('pointerdown', 'a row');
  read.give([{ id: 's1' }]);
  await view.settle();
  assert.deepEqual(opened, ['s1']);
  assert.equal(stillListening(), 0);
  view.unmount();
});

test('after "is gone" the focus is on that message', async () => {
  serve({ 'GET /api/sessions': () => [] });
  const { view } = await start();
  await tap(view, 'Open chat: Trip plans');
  const note = find(view.tree, (e) => e.type === 'p' && e.props.role === 'alert' && /is gone/.test(words(e)));
  assert.equal(note.props.tabIndex, -1);
  let focused = 0;
  note.props.ref({ focus: () => (focused += 1) });
  assert.equal(focused, 1);
  view.unmount();
});

async function openChatAndLeave() {
  serve({
    'GET /api/sessions': () => [{ id: 's1' }],
    'GET /api/library/search?q=trip&kind=chats': () => found([CHAT]),
    'GET /api/library/search?q=&kind=chats': () => found([CHAT]),
    'GET /api/library/search?q=trip&kind=all': () => found([CHAT]),
  });
  const { view } = await start();
  find(view.tree, (e) => e.type === 'input').props.onChange({ target: { value: 'trip' } });
  button(view.tree, 'Chats').props.onClick();
  await searched(view);
  await tap(view, 'Open chat: Trip plans');
  view.unmount();
}

test('coming back shows the same search and goes to the result that was opened', async () => {
  await openChatAndLeave();
  const back = mount(Library, { itemId: null, openChat: () => {} });
  // At once, before anything is read again.
  assert.equal(find(back.tree, (e) => e.type === 'input').props.value, 'trip');
  assert.equal(button(back.tree, 'Chats').props['aria-pressed'], true);
  const done = [];
  const node = { scrollIntoView: (o) => done.push(['scroll', o.block]), focus: () => done.push(['focus']) };
  opener(back, 'Open chat: Trip plans').props.ref(node);
  opener(back, 'Open chat: Trip plans').props.ref(node);
  assert.deepEqual(done, [['scroll', 'center'], ['focus']], 'once');
  await searched(back);
  back.unmount();
});

test('a new pairing or sign-out forgets the kept search', async () => {
  await openChatAndLeave();
  signedOut();
  serve();
  const view = mount(Library, { itemId: null, openChat: () => {} });
  assert.equal(find(view.tree, (e) => e.type === 'input').props.value, '');
  assert.equal(openers(view).length, 0);
  view.unmount();
});
