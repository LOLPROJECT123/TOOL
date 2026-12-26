// The Local Only lock, as the real `useChat` handles it.
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

const { useChat } = await import('./useChat.ts');
const { useReadOnOpen } = await import('./useReadOnOpen.ts');
const { lockLine, switchFailure, switchResult } = await import('./normalize.ts');

const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
const real = globalThis.fetch;
let view;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = real;
});

/** A gateway whose lock, answers and record of requests the test holds. */
function gateway() {
  const g = {
    lock: false,
    pin: { pin: null },
    /** Replaces the answer to `METHOD /path`, once or for good. */
    answers: {},
    sent: [],
  };
  globalThis.fetch = async (address, init = {}) => {
    const method = init.method ?? 'GET';
    const path = String(address).split('?')[0];
    const body = init.body ? JSON.parse(init.body) : undefined;
    g.sent.push({ method, path, body });
    const own = g.answers[`${method} ${path}`];
    if (own) return own(body);
    if (path === '/api/settings/local-only') {
      if (method === 'PUT') g.lock = body.enabled;
      return json({ enabled: g.lock, airplane: false });
    }
    if (path === '/api/discovery') return json({ local_models: [] });
    if (path === '/api/model-picker/pin') return json(g.pin);
    if (path === '/api/model-picker/chat') return json({ mode: 'fixed', effort: 'auto' });
    if (path === '/api/model-picker/use') return json({ provider: body.provider, model_id: body.model_id });
    if (path.endsWith('/events')) return json([]);
    return json({});
  };
  return g;
}
const gone = () => Promise.reject(new TypeError('gone'));

async function open({ chatId = 's1', chatPrivacy = null } = {}) {
  const options = {
    chatId,
    chatPrivacy,
    setChatId: () => {},
    reachable: true,
    onListChanged: () => {},
    showList: () => {},
    showModels: () => {},
    notHere: () => {},
  };
  view = mount(() => useChat(options));
  const chat = await view.settle();
  assert.equal(chat.ready, true);
  return chat;
}
/** The owner's choice of a level for this page. */
const pick = async (level) => {
  view.now.chooseLevel(level);
  return view.settle();
};
/** The lock's own switch, and for "API allowed" the choice after it. */
const change = async (level) => {
  await view.now.setLock(level === 'local_only');
  await view.settle();
  if (level === 'api_ok') view.now.chooseLevel(level);
  return view.settle();
};
const read = async () => {
  await view.now.readLock();
  return view.settle();
};
/** A page on "API allowed". */
async function openApi(g) {
  await open(g);
  const chat = await pick('api_ok');
  assert.equal(chat.privacy, 'api_ok');
  return chat;
}

describe('the lock in the chat', () => {
  it('does not point at a switch for a Local Only set where TOOL is started', async () => {
    const g = gateway();
    g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
    await openApi(g);
    g.answers['GET /api/settings/local-only'] = () => json({ enabled: true, source: 'env' });
    view.now.changePrompt('hello');
    await view.settle();
    await view.now.slash.submit();
    const chat = await view.settle();
    assert.match(chat.lockNote, /HARNESS_LOCAL_ONLY set it where TOOL is started, not on the page/);
    assert.doesNotMatch(chat.lockNote, /privacy button/);
  });

  /** The page was away and is shown again, while the read is still on its way. */
  async function back(g, before) {
    const listeners = [];
    const add = document.addEventListener;
    document.addEventListener = (type, run) => type === 'visibilitychange' && listeners.push(run);
    let give;
    try {
      await openApi(g);
    } finally {
      document.addEventListener = add;
    }
    const slow = new Promise((r) => (give = r));
    g.answers['GET /api/settings/local-only'] = () => slow;
    for (const run of listeners) run();
    return { chat: await view.settle(), give };
  }

  for (const [was, airplane, now] of [['Off', false, true], ['On', true, false]]) {
    it(`shown again, an older "${was}" for Airplane Mode is not left standing`, async () => {
      const g = gateway();
      g.answers['GET /api/settings/local-only'] = () => json({ enabled: airplane, airplane, source: airplane ? 'airplane' : null });
      g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
      const { chat, give } = await back(g);
      assert.equal(chat.airplane, 'loading');
      assert.equal(chat.gatewayLock, 'unknown');
      assert.equal(chat.effective.level, 'local_only');
      assert.equal(chat.chosen, 'api_ok');
      // Sent in between: it goes as Local Only, whatever the read then says.
      view.now.changePrompt('hello');
      await view.settle();
      const sending = view.now.slash.submit();
      await view.settle();
      delete g.answers['GET /api/settings/local-only'];
      give(json({ enabled: now, airplane: now, source: now ? 'airplane' : null }));
      await sending;
      await view.settle();
      assert.equal(g.sent.find((r) => r.path.endsWith('/messages/stream')).body.privacy_class, 'local_only');
    });
  }

  it('holds sends here while Airplane Mode is not known, and keeps the choice', async () => {
    const g = gateway();
    await openApi(g);
    g.answers['GET /api/settings/local-only'] = () => json({ enabled: false });
    let chat = await read();
    assert.equal(chat.airplane, 'unreadable');
    assert.equal(chat.privacy, 'local_only');
    assert.equal(chat.effective.level, 'local_only');
    assert.equal(chat.chosen, 'api_ok');
    delete g.answers['GET /api/settings/local-only'];
    chat = await read();
    assert.equal(chat.privacy, 'api_ok');
  });

  it('starts as Local Only and says what the lock reads', async () => {
    const chat = await open(gateway());
    assert.equal(chat.privacy, 'local_only');
    assert.equal(chat.gatewayLock, 'off');
    assert.equal(chat.lockWarn, false);
    assert.equal((await read()).gatewayLock, 'off');
  });

  it('stays Local Only when turning it on fails', async () => {
    const g = gateway();
    await openApi(g);
    g.answers['PUT /api/settings/local-only'] = () => json({ error: 'Busy.' }, 500);
    const chat = await change('local_only');
    assert.equal(chat.privacy, 'local_only');
    assert.equal(chat.lockWarn, true);
    assert.equal(chat.error, 'The lock was not turned on. Busy. The lock on the computer is off.');
  });

  it('does not take an answer that does not say on or off', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    g.answers['PUT /api/settings/local-only'] = () => json({});
    const chat = await change('api_ok');
    assert.equal(chat.privacy, 'local_only');
    assert.match(chat.error, /^Could not confirm whether the lock was turned off\./);
  });

  it('says so when "API allowed" is answered with the lock still on', async () => {
    const g = gateway();
    await open(g);
    g.answers['PUT /api/settings/local-only'] = () => json({ enabled: true });
    const chat = await change('api_ok');
    assert.equal(chat.privacy, 'local_only');
    assert.equal(chat.gatewayLock, 'on');
    assert.match(chat.error, /^The lock was not turned off\./);
  });

  it('reads Airplane Mode again after the lock is turned on', async () => {
    const g = gateway();
    await open(g);
    g.answers['GET /api/settings/local-only'] = () => json({ enabled: true, airplane: true, source: 'settings' });
    const chat = await change('local_only');
    assert.equal(chat.airplane, 'on');
    assert.equal(chat.gatewayLock, 'on');
  });

  it('takes a refusal as locked by the computer', async () => {
    const g = gateway();
    await open(g);
    g.answers['PUT /api/settings/local-only'] = () => json({ source: 'env', error: 'Locked.' }, 409);
    const chat = await change('api_ok');
    assert.deepEqual([chat.privacy, chat.gatewayLock, chat.lockSource, chat.error], ['local_only', 'on', 'env', 'Locked.']);
  });

  it('words a lost answer after reading the lock again', async () => {
    const g = gateway();
    await open(g);
    g.answers['PUT /api/settings/local-only'] = () => {
      g.lock = true;
      return gone();
    };
    const chat = await change('local_only');
    assert.match(chat.error, /The lock on the computer is on now\.$/);
  });

  it('stays on "API allowed" when turning the lock off is answered with an error', async () => {
    const g = gateway();
    await openApi(g);
    g.answers['PUT /api/settings/local-only'] = () => json({ error: 'Busy.' }, 500);
    await view.now.setLock(false);
    const chat = await view.settle();
    assert.equal(chat.privacy, 'api_ok');
    assert.equal(chat.gatewayLock, 'off');
    assert.equal(chat.lockWarn, false);
    assert.equal(chat.error, 'The lock was not turned off. Busy. The lock on the computer is off.');
  });

  it('warns no more once "API allowed" turned the lock off', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    const chat = await change('api_ok');
    assert.deepEqual([chat.privacy, chat.gatewayLock, chat.lockWarn], ['api_ok', 'off', false]);
  });

  it('keeps the full warning after "New chat"', async () => {
    const g = gateway();
    await openApi(g);
    await change('local_only');
    g.lock = false;
    await read();
    view.now.newChat();
    const chat = await view.settle();
    assert.equal(chat.lockWarn, true);
    assert.match(lockLine(chat.privacy, chat.gatewayLock, chat.lockWarn), /Bots and other devices/);
  });

  it('reads the lock past the browser cache', async () => {
    const g = gateway();
    await open(g);
    const caches = [];
    const answer = globalThis.fetch;
    globalThis.fetch = (address, init = {}) => {
      if (!init.method) caches.push(init.cache);
      return answer(address, init);
    };
    await read();
    assert.deepEqual(caches, ['no-store']);
  });

  it('stays Local Only when a lost answer turned the lock off', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    g.answers['PUT /api/settings/local-only'] = () => {
      g.lock = false;
      return gone();
    };
    await view.now.setLock(false);
    const chat = await view.settle();
    assert.equal(chat.privacy, 'local_only');
    assert.match(chat.error, /^Could not confirm whether the lock was turned off\. The lock on the computer is off\.$/);
    assert.equal(chat.lockWarn, true);
  });

  it('is unknown after a failed read, and then only Local Only leaves', async () => {
    const g = gateway();
    await openApi(g);
    g.answers['GET /api/settings/local-only'] = () => json({}, 500);
    const chat = await read();
    assert.equal(chat.gatewayLock, 'unknown');
    assert.equal(chat.lockUnknown, true);
    assert.equal(chat.privacy, 'local_only');
    g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
    await chat.modelForSend('s1');
    assert.equal(g.sent.find((r) => r.path === '/api/model-picker/use').body.privacy_class, 'local_only');
  });

  it('does not take a pin from an unclear answer', async () => {
    const g = gateway();
    const chat = await open(g);
    g.pin = {};
    assert.deepEqual(await chat.modelForSend('s1'), {
      error: "Could not check this chat's pinned model, so nothing was sent.",
    });
  });

  it('reads the lock before words leave', async () => {
    const g = gateway();
    await openApi(g);
    g.lock = true;
    view.now.changePrompt('hello');
    const chat = await view.settle();
    await chat.slash.submit();
    const after = await view.settle();
    assert.equal(g.sent.some((r) => r.path.endsWith('/messages/stream')), false);
    assert.equal(after.prompt, 'hello');
    assert.match(after.lockNote, /Nothing was sent/);
  });

  it('reads the lock before words are queued', async () => {
    const g = gateway();
    await openApi(g);
    g.lock = true;
    view.now.changePrompt('hello');
    const chat = await view.settle();
    await chat.queueDraft('queue');
    const after = await view.settle();
    assert.deepEqual(globalThis.standInQueued, []);
    assert.equal(after.privacy, 'local_only');
    assert.equal(after.prompt, 'hello');
  });

  it('keeps the newer answer about the chat', async () => {
    const g = gateway();
    await open(g);
    const waiting = [];
    g.answers['GET /api/sessions/s1/events'] = () => new Promise((r) => waiting.push(r));
    g.answers['POST /api/sessions/s1/compact'] = () => json({});
    const first = view.now.undoCompact('a');
    const second = view.now.undoCompact('b');
    await view.settle();
    assert.equal(waiting.length, 2);
    waiting[1](json([{ id: 'new' }]));
    await second;
    waiting[0](json([{ id: 'old' }]));
    await first;
    assert.deepEqual((await view.settle()).events, [{ id: 'new' }]);
  });

  it('warns once the lock was seen to go off, until "API allowed" is chosen', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    assert.equal(view.now.lockWarn, false);
    g.lock = false;
    assert.equal((await read()).lockWarn, true);
    g.answers['PUT /api/settings/local-only'] = () => json({ enabled: true });
    assert.equal((await change('api_ok')).lockWarn, false);
  });
});

// Words that leave: the level they go with, wherever it is named.
describe('the level a message goes with', () => {
  const LOCK = 'GET /api/settings/local-only';
  const USE = 'POST /api/model-picker/use';
  const PUT = 'PUT /api/settings/local-only';
  const STREAM = '/messages/stream';
  /** A gateway that takes the chat's creation and refuses the message itself. */
  const sending = () => {
    const g = gateway();
    g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
    g.answers['POST /api/sessions'] = () => json({ id: 'n1' });
    for (const sid of ['s1', 'n1']) g.answers[`POST /api/sessions/${sid}/messages/stream`] = () => json({ error: 'No.' }, 500);
    return g;
  };
  /** What each request and queued message said about the level. */
  const levels = (g) => [
    ...g.sent.filter((r) => r.method === 'POST' && (r.path.endsWith(STREAM) || r.path === '/api/sessions' || r.path.endsWith('/use')))
      .map((r) => `${r.path.split('/').at(-1)} ${r.body.privacy_class}`),
    ...globalThis.standInQueued.map((q) => `queued ${q[3].privacy_class}`),
  ];
  /** Waits for the thing itself, so that a slow computer only takes longer. */
  const until = async (there) => {
    for (let i = 0; i < 50 && !there(); i++) await view.settle();
  };
  const press = async (how = 'send') => {
    globalThis.standInQueued.length = 0;
    view.now.changePrompt('hello');
    await view.settle();
    const done = how === 'send' ? view.now.slash.submit() : view.now.queueDraft('queue');
    await view.settle();
    return done;
  };
  /** An answer to hold back: when it was asked for, and how to give it. */
  const hold = (g, what, body) => {
    const held = {};
    held.asked = new Promise((asked) => {
      g.answers[what] = () => {
        delete g.answers[what];
        return new Promise((r) => {
          held.give = () => r(json(body));
          asked();
        });
      };
    });
    return held;
  };

  it('is Local Only while either switch is unanswered', async () => {
    for (const next of ['local_only', 'api_ok']) {
      const g = sending();
      if (next === 'local_only') await openApi(g);
      else await open(g);
      g.sent.length = 0;
      g.answers[PUT] = () => new Promise(() => {});
      void view.now.setLock(next === 'local_only');
      await view.settle();
      await press();
      await until(() => levels(g).length >= 2);
      assert.deepEqual(levels(g), ['use local_only', 'stream local_only'], next);
      view.unmount();
    }
  });

  it('is Local Only on a page just opened', async () => {
    const g = sending();
    await open(g);
    await press();
    await until(() => levels(g).length >= 2);
    assert.deepEqual(levels(g), ['use local_only', 'stream local_only']);
  });

  it("is never wider than the chat's own", async () => {
    const g = sending();
    await open({ chatPrivacy: 'local_only' });
    await pick('api_ok');
    g.sent.length = 0;
    await press();
    await until(() => levels(g).length >= 2);
    assert.deepEqual(levels(g), ['use local_only', 'stream local_only']);
  });

  it('stays Local Only when the lock was unreadable at the press and reads off a moment later', async () => {
    for (const how of ['send', 'queue']) {
      const g = sending();
      await openApi(g);
      g.answers[LOCK] = () => json({}, 500);
      assert.equal((await read()).lockUnknown, true);
      delete g.answers[LOCK];
      g.sent.length = 0;
      await press(how);
      await until(() => levels(g).length >= 2);
      assert.equal(view.now.lockUnknown, false);
      const expected = how === 'send' ? ['use local_only', 'stream local_only'] : ['use local_only', 'queued local_only'];
      assert.deepEqual(levels(g), expected, how);
      view.unmount();
    }
  });

  it('stays Local Only when "API allowed" is chosen while the message is being checked', async () => {
    const cases = [
      ['send', 's1', ['use local_only', 'stream local_only']],
      ['send', null, ['sessions local_only', 'stream local_only']],
      ['queue', 's1', ['use local_only', 'queued local_only']],
    ];
    for (const [how, chatId, expected] of cases) {
      const g = sending();
      await open({ chatId });
      g.sent.length = 0;
      const held = hold(g, LOCK, { enabled: false, airplane: false });
      const done = press(how);
      // Only now was Send certainly pressed, and the message is being checked.
      await held.asked;
      assert.equal((await pick('api_ok')).privacy, 'api_ok');
      held.give();
      await done;
      await until(() => levels(g).length >= expected.length);
      assert.deepEqual(levels(g), expected, `${how} ${chatId}`);
      view.unmount();
    }
  });

  it('starts a new chat as Local Only when the lock stops being readable on the way', async () => {
    const g = sending();
    await open({ chatId: null });
    await pick('api_ok');
    g.sent.length = 0;
    g.answers[LOCK] = () => json({}, 500);
    await press();
    await until(() => levels(g).length >= 2);
    assert.deepEqual(levels(g), ['sessions local_only', 'stream local_only']);
  });

  const EXPLAINED = /Checked as Local Only, as shown when you pressed Send\. Press Send again\.$/;
  /** A gateway that refuses an online model asked for as Local Only. */
  const refusing = () => {
    const g = sending();
    g.pin = { pin: null };
    g.answers[USE] = (body) =>
      body.privacy_class === 'local_only' ? json({ error: 'Local Only allows no online model.' }, 409) : json(body);
    return g;
  };
  const picked = async () => {
    view.now.chooseModel({ provider: 'openai', model_id: 'not-listed', name: 'x' });
    await view.settle();
  };
  const uses = (g) => g.sent.filter((r) => r.path.endsWith('/use')).map((r) => r.body.privacy_class);

  it('does not mark a model refused only for the level at the press', async () => {
    for (const chatId of ['s1', null]) {
      for (const why of ['unreadable', 'chosen meanwhile']) {
        const g = refusing();
        await open({ chatId });
        let held;
        if (why === 'unreadable') {
          await pick('api_ok');
          g.answers[LOCK] = () => json({}, 500);
          await read();
          delete g.answers[LOCK];
          await picked();
          await press();
        } else {
          await picked();
          held = hold(g, LOCK, { enabled: false, airplane: false });
          const done = press();
          await held.asked;
          await pick('api_ok');
          held.give();
          await done;
        }
        await until(() => view.now.error !== null);
        assert.match(view.now.error, EXPLAINED, `${why} ${chatId}`);
        g.sent.length = 0;
        await press();
        await until(() => levels(g).some((l) => l.startsWith('stream')));
        assert.deepEqual(uses(g), ['api_ok'], `${why} ${chatId}`);
        view.unmount();
      }
    }
  });

  it('still marks a model refused at the level the page has', async () => {
    const g = refusing();
    await open({ chatId: null });
    await picked();
    await press();
    await until(() => view.now.error !== null);
    assert.doesNotMatch(view.now.error, EXPLAINED);
    g.sent.length = 0;
    await press();
    await view.settle();
    assert.deepEqual(uses(g), []);
  });

  it('notes the level before the box is read as a command', async () => {
    const g = sending();
    await open(g);
    let parsed;
    globalThis.standInParsing = new Promise((r) => (parsed = r));
    try {
      g.sent.length = 0;
      view.now.changePrompt('//hello');
      await view.settle();
      const done = view.now.slash.submit();
      await pick('api_ok');
      parsed();
      await done;
      await until(() => levels(g).length >= 2);
      assert.deepEqual(levels(g), ['use local_only', 'stream local_only']);
    } finally {
      globalThis.standInParsing = undefined;
    }
  });

  it('queues at the level of the press after "a reply is being written"', async () => {
    const g = sending();
    await open();
    let answer;
    g.answers['POST /api/sessions/s1/messages/stream'] = () => new Promise((r) => (answer = () => r(json({ status: 'working' }, 409))));
    g.sent.length = 0;
    await press();
    await until(() => answer);
    await pick('api_ok');
    answer();
    await until(() => globalThis.standInQueued.length > 0);
    assert.equal(globalThis.standInQueued[0][3].privacy_class, 'local_only');
  });

  it('reads the lock again once turning it off worked', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    g.sent.length = 0;
    await change('api_ok');
    assert.deepEqual(g.sent.filter((r) => r.path === '/api/settings/local-only').map((r) => r.method), ['PUT', 'GET']);
  });
});

describe('reading on opening', () => {
  it('reads each time it opens, and not while open or closed', async () => {
    let reads = 0;
    const read = () => void (reads += 1);
    const sheet = mount(() => {
      const [open, setOpen] = globalThis.standInReact.useState(false);
      useReadOnOpen(open, read);
      return setOpen;
    });
    view = sheet;
    const set = async (open) => {
      sheet.now(open);
      await sheet.settle();
      return reads;
    };
    assert.equal(reads, 0);
    assert.equal(await set(true), 1);
    assert.equal(await set(true), 1);
    assert.equal(await set(false), 1);
    assert.equal(await set(true), 2);
  });
});

describe('the words and the decision', () => {
  it('is short until there is something to warn about', () => {
    assert.equal(lockLine('local_only', 'off', false), "Only this page is Local Only. The computer's lock is off.");
    assert.match(lockLine('local_only', 'off', true), /Bots and other devices may still use online models\.$/);
    for (const [page, lock] of [['local_only', 'on'], ['local_only', 'unknown'], ['api_ok', 'off']]) {
      assert.equal(lockLine(page, lock, true), null);
    }
  });

  it('says what the answer to the switch means, and names no level for the page', () => {
    for (const on of [true, false]) {
      for (const [status, data] of [[0, {}], [500, {}], [200, {}]]) {
        const result = switchResult(on, status, data);
        assert.deepEqual([result.lock, result.unsure, 'level' in result], ['unknown', true, false]);
      }
      assert.equal(switchResult(on, 409, {}).lock, 'on');
    }
    assert.equal(switchResult(true, 200, { enabled: false }).unsure, true);
    assert.deepEqual(switchResult(false, 200, { enabled: false }), { lock: 'off', source: null, error: null, unsure: false });
  });

  it('says whether the lock is on after a failed turn', () => {
    assert.equal(switchFailure('x', 'on'), 'x. The lock on the computer is on now.');
    assert.equal(switchFailure('x.', 'off'), 'x. The lock on the computer is off.');
  });
});

describe('choosing a level and the lock', () => {
  const writes = (g) => g.sent.filter((r) => r.method === 'PUT' && r.path === '/api/settings/local-only');

  it('never turns a lock that is on off, and offers no laxer level under it', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    for (const level of ['api_ok', 'self_hosted', 'local_only']) {
      assert.equal((await pick(level)).privacy, 'local_only', level);
    }
    await read();
    view.now.newChat();
    await view.settle();
    assert.deepEqual(writes(g), []);
    assert.equal(g.lock, true);
  });

  it('writes nothing to the lock when it is off', async () => {
    const g = gateway();
    await open(g);
    for (const level of ['self_hosted', 'api_ok', 'local_only']) {
      assert.equal((await pick(level)).privacy, level);
    }
    assert.deepEqual(writes(g), []);
  });

  it('turning the lock off leaves what this page sends as it was', async () => {
    const g = gateway();
    g.lock = true;
    await open(g);
    await view.now.setLock(false);
    const chat = await view.settle();
    assert.deepEqual([chat.privacy, chat.gatewayLock], ['local_only', 'off']);
  });

  it('sends "My own computers" as itself, and drops it when the lock is seen on', async () => {
    const g = gateway();
    g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
    await open(g);
    await pick('self_hosted');
    await view.now.modelForSend('s1');
    assert.equal(g.sent.find((r) => r.path === '/api/model-picker/use').body.privacy_class, 'self_hosted');
    g.lock = true;
    const chat = await read();
    assert.equal(chat.privacy, 'local_only');
    assert.match(chat.lockNote, /turned on elsewhere/);
  });

  for (const [lock, line] of [
    [false, 'Choose My own computers, then start a new chat.'],
    // The gateway's sentence above names the lock.
    [true, null],
  ]) {
    it(`names the way on under a refusal for the home network, lock ${lock ? 'on' : 'off'}`, async () => {
      const g = gateway();
      g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
      g.answers['POST /api/sessions/s1/messages/stream'] = () => {
        // Turned on elsewhere while the message was on its way.
        g.lock = lock;
        return json({ error: 'Refused.', privacy_refused: { class: 'local_only', destination: 'your_network' } }, 400);
      };
      await open(g);
      view.now.changePrompt('hello');
      await view.settle();
      await view.now.slash.submit();
      const chat = await view.settle();
      assert.equal(chat.error, 'Refused.');
      assert.equal(chat.errorHint, line);
      // Refused before it was stored: no message in the chat, the words back once.
      assert.equal(chat.prompt, 'hello');
      assert.deepEqual(chat.events, []);
    });
  }

  for (const [name, level, unread, line] of [
    ['says nothing while the lock cannot be read', 'local_only', true, null],
    ['only says to send again where the level is already chosen', 'self_hosted', false, 'Send it again.'],
  ]) {
    it(name, async () => {
      const g = gateway();
      g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
      g.answers['POST /api/sessions/s1/messages/stream'] = () => {
        if (unread) g.answers['GET /api/settings/local-only'] = () => json({ error: 'x' }, 500);
        return json({ error: 'Refused.', privacy_refused: { class: 'local_only', destination: 'your_network' } }, 400);
      };
      await open({ chatPrivacy: 'api_ok' });
      await pick(level);
      view.now.changePrompt('hello');
      await view.settle();
      await view.now.slash.submit();
      const chat = await view.settle();
      assert.equal(chat.error, 'Refused.');
      assert.equal(chat.errorHint, line);
    });
  }
  it('says choosing the level is enough where the open chat allows it', async () => {
    const g = gateway();
    g.pin = { pin: { provider: 'ollama', model_id: 'q' } };
    g.answers['POST /api/sessions/s1/messages/stream'] = () =>
      json({ error: 'Refused.', privacy_refused: { class: 'local_only', destination: 'your_network' } }, 400);
    await open({ chatPrivacy: 'api_ok' });
    view.now.changePrompt('hello');
    await view.settle();
    await view.now.slash.submit();
    const chat = await view.settle();
    assert.equal(chat.errorHint, 'Choosing My own computers is enough: this chat allows it.');
  });
});
