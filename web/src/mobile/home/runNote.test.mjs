// Looking for a reply still being written, when the gateway cannot check.
import assert from 'node:assert/strict';
import { afterEach, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

const { useChat } = await import('./useChat.ts');

const WHY = 'Could not read what needs you.';
const SAID = `Could not check whether a reply is still being written. ${WHY}`;
/** An answer the test gives when it wants to. */
const later = () => {
  let give;
  const promise = new Promise((resolve) => (give = resolve));
  return { promise, give };
};
const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
const real = globalThis.fetch;
let view;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = real;
});

/** An opened chat whose look for a reply is answered by `g.run`. */
async function open() {
  const g = { run: () => json({ error: WHY }, 500), attached: 0, chat: 's1' };
  globalThis.fetch = async (address) => {
    const path = String(address).split('?')[0];
    if (path === '/api/settings/local-only') return json({ enabled: false, airplane: false });
    if (path === '/api/discovery') return json({ local_models: [] });
    if (path === '/api/model-picker/pin') return json({ pin: null });
    if (path === '/api/model-picker/chat') return json({ mode: 'fixed', effort: 'auto' });
    if (path === '/api/model-picker/use') return json({ provider: 'ollama', model_id: 'm' });
    if (path.endsWith('/events')) return json([]);
    if (path.endsWith('/run')) return g.run(path.split('/')[3]);
    if (path.endsWith('/attach')) {
      g.attached += 1;
      return new Response('event: done\ndata: {}\n\n');
    }
    if (path.endsWith('/messages/stream')) return new Response('event: done\ndata: {}\n\n');
    return json({});
  };
  const nothing = () => {};
  view = mount(() =>
    useChat({
      chatId: g.chat,
      chatPrivacy: null,
      setChatId: nothing,
      reachable: true,
      onListChanged: nothing,
      showList: nothing,
      showModels: nothing,
      notHere: nothing,
    }),
  );
  await view.settle();
  return g;
}

it('is said in the words of the gateway, and the typed text stays', async () => {
  await open();
  view.now.changePrompt('half a message');
  const chat = await view.settle();
  assert.equal(chat.runNote, SAID);
  assert.equal(chat.prompt, 'half a message');
});

/** A second look at s1 whose answer the test holds back. */
async function lookHeld() {
  const g = await open();
  view.now.closeRunNote();
  const late = later();
  g.run = () => late.promise;
  view.now.reconnect();
  await view.settle();
  return { g, give: () => late.give(json({ error: 'Late.' }, 500)) };
}

it('does not appear when its answer comes after a message was sent and answered', async () => {
  const { give } = await lookHeld();
  view.now.changePrompt('hello');
  await view.settle();
  await view.now.slash.submit();
  await view.settle();
  give();
  assert.equal((await view.settle()).runNote, null);
});

it('never takes the place of the note of the chat opened since', async () => {
  const { g, give } = await lookHeld();
  g.run = () => json({ error: WHY }, 500);
  g.chat = 's2';
  view.now.changePrompt('x');
  assert.equal((await view.settle()).runNote, SAID);
  give();
  assert.equal((await view.settle()).runNote, SAID);
});

it('does not come back from an older look once a later one was answered', async () => {
  const { g, give } = await lookHeld();
  g.run = () => json({ status: 'idle' });
  view.now.reconnect();
  await view.settle();
  give();
  assert.equal((await view.settle()).runNote, null);
});

it('is not said when a reply under way is answered with, which is then picked up', async () => {
  const g = await open();
  g.run = () => json({ status: 'working', needs_you_unknown: true });
  view.now.reconnect();
  const chat = await view.settle();
  assert.equal(chat.runNote, null);
  assert.equal(g.attached, 1);
});

it('goes once a later look is answered', async () => {
  const g = await open();
  g.run = () => json({ status: 'idle' });
  view.now.reconnect();
  assert.equal((await view.settle()).runNote, null);
});

it('can be put away', async () => {
  await open();
  view.now.closeRunNote();
  assert.equal((await view.settle()).runNote, null);
});

it('goes when a message is sent', async () => {
  await open();
  view.now.changePrompt('hello');
  await view.settle();
  await view.now.slash.submit();
  assert.equal((await view.settle()).runNote, null);
});

it('is not kept for a chat that was left while the look was on its way', async () => {
  const { g, give } = await lookHeld();
  g.chat = null;
  view.now.changePrompt('x');
  await view.settle();
  give();
  await view.settle();
  g.run = () => new Promise(() => {});
  g.chat = 's1';
  view.now.changePrompt('y');
  assert.equal((await view.settle()).runNote, null);
});
