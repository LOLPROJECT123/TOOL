// The switch of the lock and reads of it, answering in every order. The list of
// orders is the reviewer's.
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

const { useChat } = await import('./useChat.ts');
const { lockLine } = await import('./normalize.ts');

const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
const real = globalThis.fetch;
let view;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = real;
});

/** `get` and `put`, while set, answer the reads and switches of the lock. */
function gateway(lock) {
  const g = { lock, get: null, put: null };
  globalThis.fetch = async (address, init = {}) => {
    const method = init.method ?? 'GET';
    const path = String(address).split('?')[0];
    if (path === '/api/settings/local-only') {
      if (method !== 'PUT') return g.get ? g.get() : json({ enabled: g.lock, airplane: false });
      const { enabled } = JSON.parse(init.body);
      if (g.put) return g.put(enabled);
      g.lock = enabled;
      return json({ enabled, airplane: false });
    }
    if (path === '/api/discovery') return json({ local_models: [] });
    if (path.endsWith('/events')) return json([]);
    return json({ pin: null });
  };
  return g;
}

const options = {
  chatId: 's1',
  chatPrivacy: null,
  setChatId() {},
  reachable: true,
  onListChanged() {},
  showList() {},
  showModels() {},
  notHere() {},
};

/** An opened chat on the given level. */
async function start(level) {
  view = mount(() => useChat(options));
  await view.settle();
  if (level === 'api_ok') {
    view.now.chooseLevel('api_ok');
    await view.settle();
  }
}

/** An answer the test gives when it likes. */
const later = () => {
  let answer;
  const promise = new Promise((r) => (answer = r));
  return [promise, answer];
};
const state = () => [view.now.privacy, view.now.gatewayLock];
const other = (level) => (level === 'api_ok' ? 'local_only' : 'api_ok');

describe('a read begun during the switch, holding the lock from before', () => {
  const hows = ['answered', 'lost, done', 'lost, not done', '500', '409'];
  for (const next of ['local_only', 'api_ok']) {
    for (const how of hows) {
      for (const order of ['old read last', 'old read before the new one']) {
        it(`${next}, ${how}, ${order}`, async () => {
          const on = next === 'local_only';
          const g = gateway(!on);
          await start(other(next));
          const [put, answerPut] = later();
          g.put = () => put;
          const done = view.now.setLock(next === 'local_only');
          await view.settle();
          const [old, answerOld] = later();
          g.get = () => old;
          const oldRead = view.now.readLock();
          await view.settle();
          const [fresh, answerFresh] = later();
          g.get = () => fresh;

          if (how === 'answered' || how === 'lost, done') g.lock = on;
          if (how === 'answered') answerPut(json({ enabled: on, airplane: false }));
          else if (how === '500') answerPut(json({ error: 'Busy.' }, 500));
          else if (how === '409') answerPut(json({ source: 'env', error: 'Locked.' }, 409));
          else answerPut(Promise.reject(new TypeError('gone')));
          await view.settle();
          const stale = json({ enabled: !on, airplane: false });
          const now = json({ enabled: g.lock, airplane: false });
          if (order === 'old read last') {
            answerFresh(now);
            await view.settle();
            answerOld(stale);
          } else {
            answerOld(stale);
            await view.settle();
            answerFresh(now);
          }
          await Promise.all([done, oldRead]);
          await view.settle();

          if (how === '409') return assert.deepEqual(state(), ['local_only', 'on']);
          const allowed = next === 'api_ok' && how === 'answered';
          assert.deepEqual(state(), ['local_only', g.lock ? 'on' : 'off']);
          if (next === 'local_only') assert.equal(view.now.lockWarn, true);
          if (allowed) assert.equal(view.now.lockWarn, false);
        });
      }
    }
  }
});

describe('a switch and what came before it', () => {
  it('drops a read begun before the switch and answering after it', async () => {
    for (const next of ['local_only', 'api_ok']) {
      const g = gateway(next === 'api_ok');
      await start(other(next));
      const [old, answerOld] = later();
      g.get = () => old;
      const oldRead = view.now.readLock();
      await view.settle();
      g.get = null;
      await view.now.setLock(next === 'local_only');
      answerOld(json({ enabled: next === 'api_ok', airplane: false }));
      await oldRead;
      await view.settle();
      assert.deepEqual(state(), ['local_only', next === 'api_ok' ? 'off' : 'on']);
      view.unmount();
    }
  });

  it('does not widen the page with the answer to an older switch', async () => {
    const g = gateway(true);
    await start('local_only');
    const answers = [];
    g.put = () => new Promise((r) => answers.push(r));
    const older = view.now.setLock(false);
    await view.settle();
    const newer = view.now.setLock(true);
    await view.settle();
    answers[0](json({ enabled: false, airplane: false }));
    await older;
    await view.settle();
    assert.equal(view.now.privacy, 'local_only');
    g.lock = true;
    answers[1](json({ enabled: true, airplane: false }));
    await newer;
    await view.settle();
    assert.deepEqual(state(), ['local_only', 'on']);
  });
});

describe('the warning over the life of a page', () => {
  it('comes when the lock goes off and leaves when the owner turns it off here', async () => {
    const g = gateway(false);
    await start('api_ok');
    await view.now.setLock(true);
    await view.settle();
    const seen = () => [view.now.gatewayLock, lockLine(view.now.privacy, view.now.gatewayLock, view.now.lockWarn) && view.now.lockWarn];
    const read = async (lock) => {
      g.lock = lock;
      await view.now.readLock();
      await view.settle();
      return seen();
    };
    assert.deepEqual(seen(), ['on', null]);
    assert.deepEqual(await read(false), ['off', true]);
    assert.deepEqual(await read(true), ['on', null]);
    await view.now.setLock(false);
    await view.settle();
    assert.deepEqual([view.now.gatewayLock, view.now.lockWarn], ['off', false]);
  });
});
