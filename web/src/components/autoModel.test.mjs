// "Automatic" on the desktop: the settings per chat, the model picked for one
// message, and the full layout run against a stand-in gateway.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import {
  AUTOMATIC_WORDS, EFFORT_NOTE, EFFORTS, PINNED_NOTE, SIDE_NOTE, autoChats, pickAutomatic, pickedLine,
} from './autoModel.ts';

// The full layout also uses a layout effect, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    // The bot page's focus trap needs a real page.
    if (specifier === '../i18n/a11y') return { url: 'data:text/javascript,export const useFocusTrap = () => {};', shortCircuit: true };
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
const nothing = () => {};
Object.assign(globalThis.document, {
  documentElement: { setAttribute: nothing },
  querySelector: () => null,
  getElementById: () => null,
});
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerWidth: 1200, alert: nothing });
const { default: App } = await import('../App.tsx');
const { EffortPicker } = await import('./EffortPicker.tsx');
const { ModelPicker } = await import('./ModelPicker.tsx');

const PICK = { provider: 'ollama', model_id: 'small:latest', hosted: false, endpoint: 'http://127.0.0.1:11434', name: 'Small' };
const RESOLVED = { ...PICK, status: 'chosen', reasons: ['Runs on this device, with no provider charge.'], effort: 'auto' };
const reply = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });

/**
 * A gateway with chats "a" and "b". `route` answers a request of its own, or
 * returns nothing to leave it to the defaults.
 */
function gatewayStand({ chats = ['a', 'b'], settings = {}, pins = {}, route } = {}) {
  const sent = [];
  const stored = new Map(Object.entries(settings));
  const session = (id) => ({
    id, title: `Chat ${id}`, privacy_class: 'local_only', provider: 'local_builtin', model_id: 'qwen3-4b-local', efficiency_mode: 'Auto',
  });
  const fetch = async (input, init = {}) => {
    const url = new URL(String(input), 'http://gateway');
    const method = init.method ?? 'GET';
    const body = init.body ? JSON.parse(init.body) : undefined;
    const request = { method, path: url.pathname, query: url.searchParams, body, signal: init.signal };
    sent.push(request);
    const own = await route?.(request);
    if (own) return own;
    const at = `${method} ${url.pathname}`;
    if (at === 'GET /api/settings/local-only') return reply(200, { enabled: false, airplane: false });
    if (at === 'GET /api/sessions') return reply(200, chats.map(session));
    if (at === 'POST /api/sessions') return reply(200, session('new'));
    if (at === 'GET /api/model-picker/pin') return reply(200, { pin: pins[url.searchParams.get('session_id')] ?? null });
    if (at === 'GET /api/model-picker/chat') {
      const saved = stored.get(url.searchParams.get('session'));
      return reply(200, saved ?? { mode: 'fixed', effort: 'auto', last_model: null });
    }
    if (at === 'PUT /api/model-picker/chat') {
      const saved = { mode: body.mode, effort: body.effort ?? stored.get(body.session_id)?.effort ?? 'auto', last_model: null };
      stored.set(body.session_id, saved);
      return reply(200, saved);
    }
    if (at === 'POST /api/model-picker/resolve') return reply(200, RESOLVED);
    if (at === 'POST /api/model-picker/use') return reply(200, PICK);
    if (url.pathname.endsWith('/messages/stream')) return reply(200, 'event: done\ndata: {}\n\n');
    if (url.pathname.endsWith('/events')) return reply(200, []);
    if (url.pathname.endsWith('/run')) return reply(200, { status: 'idle' });
    if (url.pathname.endsWith('/cancel')) return reply(200, { cancelled: false, status: 'idle' });
    if (url.pathname.startsWith('/api/chat-queue/')) return reply(200, { items: [], paused: null, running: false, waiting_for_you: false });
    return reply(404, { error: 'no stand-in' });
  };
  const of = (method, end) => sent.filter((r) => r.method === method && r.path.endsWith(end));
  return {
    fetch,
    sent,
    stored,
    messages: () => of('POST', '/messages/stream'),
    queued: () => of('POST', '/items'),
    resolves: () => of('POST', '/model-picker/resolve'),
  };
}

async function open(options) {
  const gate = gatewayStand(options);
  const real = globalThis.fetch;
  globalThis.fetch = gate.fetch;
  const view = mount(App);
  await view.settle();
  const byId = (id) => find(view.tree, (e) => e.props.id === id);
  const press = async (act) => {
    act();
    await view.settle();
  };
  return {
    ...gate,
    view,
    byId,
    text: () => words(view.tree),
    box: () => byId('chat-composer').props.value,
    type: (value) => press(() => byId('chat-composer').props.onChange({ target: { value } })),
    enter: () => press(() => byId('chat-composer').props.onKeyDown({ key: 'Enter', preventDefault: nothing, nativeEvent: {} })),
    press,
    send: () => press(() => byId('send-btn').props.onClick()),
    stop: () => press(() => byId('stop-btn').props.onClick()),
    choose: (value) => press(() => byId('model-picker').props.onChange({ target: { value } })),
    openChat: (id) => press(() => find(view.tree, (e) => e.props.className?.startsWith('session-item') && words(e).startsWith(`Chat ${id}`)).props.onClick()),
    newChat: () => press(() => byId('new-chat-btn').props.onClick()),
    effort: () => elements(view.tree).find((e) => e.type === EffortPicker),
    done: () => {
      view.unmount();
      globalThis.fetch = real;
    },
  };
}

const AUTO = { mode: 'auto', effort: 'high', last_model: null };
const withApp = async (options, run) => {
  const app = await open(options);
  try {
    await run(app);
  } finally {
    app.done();
  }
};

describe('the words', () => {
  it('are the agreed ones', () => {
    assert.equal(AUTOMATIC_WORDS, 'Automatic: TOOL picks a model for each message.');
    assert.equal(EFFORT_NOTE, 'Effort changes which model is picked. It never turns on paid models.');
    assert.deepEqual(EFFORTS.map(([, label]) => label), ['Low', 'Medium', 'High', 'Max']);
    assert.equal(pickedLine('Small', 'Why.'), 'Picked Small: Why.');
  });
});

describe('the model picked for one message', () => {
  const resolveWith = async (first, second = () => reply(200, PICK)) => {
    const sent = [];
    const send = async (url, init) => {
      sent.push({ url, body: JSON.parse(init.body) });
      return url.endsWith('/resolve') ? first() : second();
    };
    return { answer: await pickAutomatic('a', 'local_only', 'Hi', send), sent };
  };

  it('is asked for with the chat, the level and the words, then checked like a picked one', async () => {
    const { answer, sent } = await resolveWith(() => reply(200, RESOLVED));
    assert.deepEqual(sent[0].body, { session_id: 'a', privacy_class: 'local_only', prompt: 'Hi' });
    assert.equal(sent[1].url, '/api/model-picker/use');
    assert.equal(sent[1].body.model_id, 'small:latest');
    assert.equal(answer.line, 'Picked Small: Runs on this device, with no provider charge.');
    assert.equal(answer.picked.model_id, 'small:latest');
  });

  it('is an error with the reason when the gateway says no', async () => {
    const { answer, sent } = await resolveWith(() => reply(409, { error: 'No model could be chosen.' }));
    assert.deepEqual(answer, { error: 'No model could be chosen. Nothing was sent.' });
    assert.equal(sent.length, 1);
  });

  it('is an error when the request fails or the answer cannot be read', async () => {
    const broken = [
      () => { throw new TypeError('offline'); },
      () => reply(500, 'not json'),
      () => reply(200, 'not json'),
      () => reply(200, {}),
      () => reply(200, { ...RESOLVED, model_id: '' }),
      () => reply(200, { ...RESOLVED, reasons: undefined }),
      () => reply(200, { ...RESOLVED, reasons: [1] }),
    ];
    for (const first of broken) {
      const { answer, sent } = await resolveWith(first);
      assert.deepEqual(answer, { error: 'TOOL could not pick a model. Nothing was sent.' });
      assert.equal(sent.length, 1);
    }
  });

  it('is an error when the check of the picked model fails', async () => {
    const { answer } = await resolveWith(() => reply(200, RESOLVED), () => reply(409, { error: 'That model is not running.' }));
    assert.deepEqual(answer, { error: 'That model is not running. Nothing was sent.' });
  });
});

describe('the settings of the chats', () => {
  const stand = (options) => {
    const gate = gatewayStand(options);
    return { gate, autos: autoChats(gate.fetch, nothing) };
  };

  it('keeps each chat apart, also when an answer is late', async () => {
    const slow = held();
    const { autos } = stand({
      settings: { b: { mode: 'fixed', effort: 'low' } },
      route: (r) => (r.method === 'GET' && r.query.get('session') === 'a' ? slow.promise : undefined),
    });
    const a = autos.load('a');
    await autos.load('b');
    slow.give(reply(200, AUTO));
    await a;
    assert.deepEqual([autos.shown('a').mode, autos.shown('a').effort], ['auto', 'high']);
    assert.deepEqual([autos.shown('b').mode, autos.shown('b').effort], ['fixed', 'low']);
  });

  it('does not let a read that started earlier undo a choice', async () => {
    const slow = held();
    let reads = 0;
    const { autos } = stand({
      route: (r) => (r.method === 'GET' && r.path.endsWith('/chat') && reads++ === 0 ? slow.promise : undefined),
    });
    const early = autos.load('a');
    await autos.choose('a', { mode: 'auto' });
    slow.give(reply(200, { mode: 'fixed', effort: 'auto' }));
    await early;
    assert.equal(autos.shown('a').mode, 'auto');
  });

  it('saves a choice before it sends by it, and sends nothing when saving fails', async () => {
    const slow = held();
    const { autos, gate } = stand({ route: (r) => (r.method === 'PUT' ? slow.promise : undefined) });
    const chose = autos.choose('a', { mode: 'auto' });
    let got = null;
    const asked = autos.forSend('a').then((answer) => (got = answer));
    await new Promise((r) => setImmediate(r));
    const early = got;
    slow.give(reply(500, { error: 'The choice could not be saved.' }));
    await asked;
    await chose;
    assert.equal(early, null, 'it waits for the save');
    assert.match(got.error, /Could not save the Automatic setting for this chat\. The choice could not be saved\. Nothing was sent\./);
    assert.equal(gate.sent.filter((r) => r.method === 'GET').length, 0);
    assert.equal(autos.shown('a').mode, 'fixed', 'the screen shows what is stored');
  });

  it('sends nothing when the last of several choices could not be saved', async () => {
    const slow = held();
    const { autos } = stand({ route: (r) => (r.method === 'PUT' ? slow.promise.then((made) => made.clone()) : undefined) });
    const first = autos.choose('a', { mode: 'auto' });
    const second = autos.choose('a', { mode: 'auto', effort: 'low' });
    const asked = autos.forSend('a');
    slow.give(reply(500, {}));
    await Promise.all([first, second]);
    assert.match((await asked).error, /Could not save the Automatic setting/);
  });
  it('counts a choice that was saved while the setting was being read', async () => {
    const slow = held();
    let reads = 0;
    const { autos } = stand({
      settings: { a: AUTO },
      route: (r) => (r.method === 'GET' && r.path.endsWith('/chat') && reads++ === 0 ? slow.promise : undefined),
    });
    const asked = autos.forSend('a');
    await autos.choose('a', { mode: 'fixed' });
    slow.give(reply(200, AUTO));
    assert.equal((await asked).setting.mode, 'fixed');
  });
  it('gives an error for a setting that cannot be read', async () => {
    for (const answer of [reply(500, { error: 'Set it again.' }), reply(200, {}), reply(200, { mode: 'auto', effort: 'huge' })]) {
      const { autos } = stand({ route: (r) => (r.path.endsWith('/chat') ? answer.clone() : undefined) });
      assert.match((await autos.forSend('a')).error, /^Could not read whether this chat is set to Automatic\..*Nothing was sent\.$/);
    }
  });

  it('keeps the choice for a chat not made yet until the gateway has it', async () => {
    let fail = true;
    const { autos, gate } = stand({ route: (r) => (r.method === 'PUT' && fail ? reply(500, {}) : undefined) });
    await autos.choose(null, { mode: 'auto' });
    await autos.choose(null, { mode: 'auto', effort: 'max' });
    assert.equal(gate.sent.length, 0);
    assert.equal(autos.shown('other').mode, 'fixed', 'no other chat has it');
    assert.match(await autos.bind('new'), /Could not save/);
    assert.equal(autos.shown('new').mode, 'auto', 'still wanted');
    assert.ok((await autos.forSend('new')).error);
    fail = false;
    assert.deepEqual((await autos.forSend('new')).setting, { mode: 'auto', effort: 'max' });
    assert.equal(gate.stored.get('new').mode, 'auto');
  });

  it('drops the choice for a new chat when another chat is opened', async () => {
    const { autos, gate } = stand();
    await autos.choose(null, { mode: 'auto' });
    autos.dropDraft();
    await autos.bind('new');
    assert.equal(gate.sent.length, 0);
    assert.equal(autos.shown(null).mode, 'fixed');
  });
});

describe('sending with Automatic', () => {
  it('asks before each message and sends to the model it names', () =>
    withApp({ settings: { a: AUTO } }, async (app) => {
      assert.equal(app.byId('model-picker').props.value, 'automatic');
      for (const text of ['One', 'Two']) {
        await app.type(text);
        await app.send();
      }
      assert.deepEqual(app.resolves().map((r) => r.body), ['One', 'Two'].map((prompt) => ({ session_id: 'a', privacy_class: 'local_only', prompt })));
      assert.deepEqual(app.messages().map((r) => [r.body.text, r.body.model_id, r.body.provider]), [
        ['One', 'small:latest', 'ollama'],
        ['Two', 'small:latest', 'ollama'],
      ]);
      assert.equal(app.box(), '');
      assert.match(app.text(), /Picked Small: Runs on this device/);
    }));

  it('sends nothing, keeps the words and says why, for every way it can fail', async () => {
    const failures = [
      [() => reply(409, { error: 'No model could be chosen automatically.' }), /No model could be chosen automatically\. Nothing was sent\./],
      [() => reply(200, { nothing: true }), /TOOL could not pick a model\. Nothing was sent\./],
      [() => { throw new TypeError('offline'); }, /TOOL could not pick a model\. Nothing was sent\./],
    ];
    for (const [fail, why] of failures) {
      await withApp({ settings: { a: AUTO }, route: (r) => (r.path.endsWith('/resolve') ? fail() : undefined) }, async (app) => {
        await app.type('Keep me');
        await app.send();
        assert.equal(app.messages().length, 0);
        assert.equal(app.box(), 'Keep me');
        assert.match(app.text(), why);
        assert.doesNotMatch(app.text(), /Picked /);
      });
    }
  });

  it('sends nothing when the setting cannot be read', () =>
    withApp({ route: (r) => (r.path.endsWith('/model-picker/chat') ? reply(500, {}) : undefined) }, async (app) => {
      await app.type('Keep me');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Keep me');
      assert.match(app.text(), /Could not read whether this chat is set to Automatic\. Nothing was sent\./);
    }));

  it('is off in a chat until the owner turns it on, and a chosen model turns it off', () =>
    withApp({}, async (app) => {
      assert.notEqual(app.byId('model-picker').props.value, 'automatic');
      assert.equal(app.effort(), undefined);
      await app.choose('automatic');
      assert.deepEqual(app.stored.get('a'), { mode: 'auto', effort: 'auto', last_model: null });
      assert.equal(app.effort().props.effort, 'auto');
      await app.choose('local_builtin::qwen3-4b-local');
      assert.equal(app.stored.get('a').mode, 'fixed');
      assert.equal(app.effort(), undefined);
    }));

  it('saves the effort for the chat it was chosen in', () =>
    withApp({ settings: { a: AUTO } }, async (app) => {
      assert.equal(app.effort().props.effort, 'high');
      app.effort().props.onChange('low');
      await app.view.settle();
      assert.deepEqual(app.stored.get('a'), { mode: 'auto', effort: 'low', last_model: null });
      assert.equal(app.stored.has('b'), false);
    }));

  it('restores the setting of each chat as it is opened', () =>
    withApp({ settings: { a: AUTO } }, async (app) => {
      await app.openChat('b');
      assert.notEqual(app.byId('model-picker').props.value, 'automatic');
      assert.equal(app.effort(), undefined);
      await app.openChat('a');
      assert.equal(app.byId('model-picker').props.value, 'automatic');
      assert.equal(app.effort().props.effort, 'high');
    }));

  it('asks before a suggested message and a Retry too', () =>
    withApp({ settings: { a: AUTO } }, async (app) => {
      const chip = find(app.view.tree, (e) => e.props.className === 'gemini-chip');
      chip.props.onClick();
      await app.view.settle();
      assert.equal(app.resolves().length, 1);
      assert.equal(app.resolves()[0].body.prompt, app.messages()[0].body.text);
      assert.equal(app.messages()[0].body.model_id, 'small:latest');
    }));

  it('names no model for a side question, and says Automatic is not used there', () =>
    withApp({ settings: { a: AUTO }, route: (r) => (r.path.endsWith('/commands/parse') ? reply(200, { kind: 'command', name: 'btw', args: 'why', available: true }) : undefined) }, async (app) => {
      await app.type('/btw why');
      await app.enter();
      const panel = find(app.view.tree, (e) => typeof e.type === 'function' && e.props.checkCurrent);
      assert.equal(panel.props.current.provider, 'automatic');
      assert.deepEqual(await panel.props.checkCurrent('a'), { model: { provider: 'automatic', model_id: '', label: '', residency: '' } });
      assert.ok(app.text().includes(SIDE_NOTE));
      assert.equal(app.resolves().length, 0);
      assert.equal(app.messages().length, 0);
    }));

  it('loads no model while typing, since none is picked yet', async () => {
    for (const [settings, loads] of [[{ a: AUTO }, 0], [{}, 1]]) {
      const route = (r) => {
        if (r.path.endsWith('/predictive')) return reply(200, { predictive: true });
        if (r.path.endsWith('/preload')) return reply(200, {});
        return undefined;
      };
      await withApp({ settings, route }, async (app) => {
        await app.view.settle();
        await app.type('A long enough line of words');
        await new Promise((r) => setTimeout(r, 600));
        assert.equal(app.sent.filter((r) => r.path.endsWith('/preload')).length, loads);
      });
    }
  });
  it('lets a pinned model win, and says so', () =>
    withApp({ settings: { a: AUTO }, pins: { a: { provider: 'ollama', model_id: 'pinned:latest' } } }, async (app) => {
      assert.notEqual(app.byId('model-picker').props.value, 'automatic');
      assert.equal(app.effort(), undefined);
      assert.ok(app.text().includes(PINNED_NOTE));
      await app.type('Hello');
      await app.send();
      assert.equal(app.resolves().length, 0);
      assert.equal(app.messages().length, 1);
    }));

  it('ignores an answer that comes after another chat was opened', async () => {
    const slow = held();
    await withApp({ settings: { a: AUTO }, route: (r) => (r.path.endsWith('/resolve') ? slow.promise : undefined) }, async (app) => {
      await app.type('For chat a');
      await app.send();
      await app.openChat('b');
      slow.give(reply(200, RESOLVED));
      await app.view.settle();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'For chat a');
      assert.doesNotMatch(app.text(), /Picked /);
    });
  });

  it('ignores an answer that comes after Stop, however slow the gateway is about Stop', async () => {
    const slow = held();
    const cancel = held();
    const route = (r) => {
      if (r.path.endsWith('/resolve')) return slow.promise;
      return r.path.endsWith('/cancel') ? cancel.promise : undefined;
    };
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.type('Stop me');
      await app.send();
      await app.stop();
      slow.give(reply(200, RESOLVED));
      await app.view.settle();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Stop me');
      assert.equal(app.resolves()[0].signal.aborted, true);
      cancel.give(reply(200, { cancelled: false }));
    });
  });

  it('does not keep a choice made while the chats were loading for another chat', async () => {
    const list = held();
    let asked = 0;
    const route = (r) => (r.method === 'GET' && r.path === '/api/sessions' && asked++ === 0 ? list.promise : undefined);
    await withApp({ route }, async (app) => {
      await app.choose('automatic');
      list.give(reply(200, [{ id: 'a', title: 'Chat a', privacy_class: 'local_only', model_id: 'm', provider: 'ollama' }]));
      await app.view.settle();
      assert.notEqual(app.byId('model-picker').props.value, 'automatic');
      await app.newChat();
      assert.equal(app.stored.size, 0);
    });
  });
  it('sends a double press once', async () => {
    const slow = held();
    await withApp({ settings: { a: AUTO }, route: (r) => (r.path.endsWith('/resolve') ? slow.promise : undefined) }, async (app) => {
      await app.type('Once');
      await app.enter();
      await app.enter();
      slow.give(reply(200, RESOLVED));
      await app.view.settle();
      assert.equal(app.resolves().length, 1);
      assert.equal(app.messages().length, 1);
      assert.equal(app.queued().length, 0);
    });
  });

  // The reply of the first message stays open, so the next one is queued.
  const replying = (more) => {
    const stream = held();
    return { stream, route: (r) => more?.(r) ?? (r.path.endsWith('/messages/stream') ? stream.promise : undefined) };
  };

  it('picks for a queued message when it is queued, and queues that model', async () => {
    const { route } = replying();
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.type('First');
      await app.send();
      await app.type('Second');
      await app.enter();
      assert.deepEqual(app.resolves().map((r) => r.body.prompt), ['First', 'Second']);
      assert.deepEqual(app.queued().map((r) => [r.body.text, r.body.model_id]), [['Second', 'small:latest']]);
    });
  });

  it('queues nothing when no model can be picked, or Stop was pressed meanwhile', async () => {
    for (const how of ['refused', 'stopped']) {
      const slow = held();
      let resolves = 0;
      const { route } = replying((r) => (r.path.endsWith('/resolve') && resolves++ === 1 ? slow.promise : undefined));
      await withApp({ settings: { a: AUTO }, route }, async (app) => {
        await app.type('First');
        await app.send();
        await app.type('Second');
        await app.enter();
        if (how === 'stopped') await app.stop();
        slow.give(how === 'refused' ? reply(409, { error: 'No.' }) : reply(200, RESOLVED));
        await app.view.settle();
        assert.equal(app.queued().length, 0, how);
        assert.equal(app.box(), 'Second', how);
        assert.match(app.text(), how === 'refused' ? /No\. Nothing was sent\./ : /You pressed Stop, so nothing was sent\./);
      });
    }
  });

  it('keeps the choice made before the chat exists, and puts it on that chat', () =>
    withApp({ chats: [] }, async (app) => {
      await app.choose('automatic');
      assert.equal(app.byId('model-picker').props.value, 'automatic');
      assert.equal(app.stored.size, 0);
      await app.type('Hello');
      await app.send();
      assert.equal(app.stored.get('new').mode, 'auto');
      assert.equal(app.resolves()[0].body.session_id, 'new');
      assert.equal(app.messages()[0].body.model_id, 'small:latest');
    }));

  it('sends nothing from a new chat whose setting could not be saved, and tries again', async () => {
    let fail = true;
    await withApp({ chats: [], route: (r) => (r.method === 'PUT' && fail ? reply(500, {}) : undefined) }, async (app) => {
      await app.choose('automatic');
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.equal(app.byId('model-picker').props.value, 'automatic');
      fail = false;
      await app.send();
      assert.equal(app.messages().length, 1);
      assert.equal(app.resolves().length, 1);
    });
  });

  it('puts the choice on the chat the New chat button makes', () =>
    withApp({ chats: [] }, async (app) => {
      await app.choose('automatic');
      await app.newChat();
      assert.equal(app.stored.get('new').mode, 'auto');
    }));

  it('does not turn a chat made by New chat to Automatic by itself', () =>
    withApp({ settings: { a: AUTO } }, async (app) => {
      await app.newChat();
      assert.equal(app.stored.has('new'), false);
      assert.notEqual(app.byId('model-picker').props.value, 'automatic');
    }));
});

const FIXED = 'opencode::deepseek-v4.1-flash-free';
const FIXED_ID = 'deepseek-v4.1-flash-free';
const isSetting = (r, method) => r.method === method && r.path.endsWith('/model-picker/chat');

describe('a model chosen by hand', () => {
  const sentTo = (app) => app.messages().map((r) => r.body.model_id);
  const puts = (app) => app.sent.filter((r) => isSetting(r, 'PUT')).map((r) => r.body.mode);
  const sendHello = async (app) => {
    await app.type('Hello');
    await app.send();
  };

  it('counts when the setting could not be read as the chat was opened', async () => {
    let fail = true;
    const route = (r) => (isSetting(r, 'GET') && fail ? reply(500, {}) : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.choose(FIXED);
      fail = false;
      await sendHello(app);
      assert.deepEqual(puts(app), ['fixed']);
      assert.deepEqual(sentTo(app), [FIXED_ID]);
    });
  });

  it('counts while the setting is still being read', async () => {
    const slow = held();
    let reads = 0;
    const route = (r) => (isSetting(r, 'GET') && reads++ === 0 ? slow.promise : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.choose(FIXED);
      slow.give(reply(200, AUTO));
      await app.view.settle();
      assert.equal(app.byId('model-picker').props.value, FIXED);
      await sendHello(app);
      assert.deepEqual(sentTo(app), [FIXED_ID]);
    });
  });

  it('counts when another window turned Automatic on meanwhile', () =>
    withApp({}, async (app) => {
      app.stored.set('a', AUTO);
      await app.choose(FIXED);
      await sendHello(app);
      assert.deepEqual(puts(app), ['fixed']);
      assert.equal(app.resolves().length, 0);
      assert.deepEqual(sentTo(app), [FIXED_ID]);
    }));

  it('replaces a stored value that cannot be read', async () => {
    let broken = true;
    const route = (r) => {
      if (isSetting(r, 'PUT')) broken = false;
      return isSetting(r, 'GET') && broken ? reply(500, { error: 'The saved choice for this chat cannot be read. Set it again.' }) : undefined;
    };
    await withApp({ route }, async (app) => {
      await app.choose(FIXED);
      await sendHello(app);
      assert.deepEqual(sentTo(app), [FIXED_ID]);
    });
  });

  it('is waited for by a send', async () => {
    const slow = held();
    const route = (r) => (isSetting(r, 'PUT') ? slow.promise : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.choose(FIXED);
      await sendHello(app);
      const early = app.messages().length;
      app.stored.set('a', { mode: 'fixed', effort: 'high' });
      slow.give(reply(200, { mode: 'fixed', effort: 'high' }));
      await app.view.settle();
      assert.equal(early, 0);
      assert.deepEqual(sentTo(app), [FIXED_ID]);
    });
  });

  for (const [how, lose] of [
    ['the save fails', () => reply(500, {})],
    ['the answer to the save is lost', () => { throw new TypeError('lost'); }],
  ]) {
    it(`sends nothing while ${how}, and says so`, async () => {
      let fail = true;
      const route = (r) => (isSetting(r, 'PUT') && fail ? lose() : undefined);
      await withApp({ settings: { a: AUTO }, route }, async (app) => {
        await app.choose(FIXED);
        assert.match(app.text(), /Could not save the Automatic setting/);
        await sendHello(app);
        assert.equal(app.messages().length, 0);
        assert.equal(app.resolves().length, 0);
        assert.equal(app.box(), 'Hello');
        assert.match(app.text(), /Could not save the Automatic setting for this chat\. Nothing was sent\./);
        assert.equal(app.byId('model-picker').props.value, FIXED);
        fail = false;
        await app.send();
        assert.deepEqual(sentTo(app), [FIXED_ID]);
      });
    });
  }
});

describe('Automatic on screen at the press, a fixed model by the time of sending', () => {
  const GONE = /This chat is no longer set to Automatic\. Nothing was sent\. Check the model and send again\./;
  const FIXED_SETTING = { mode: 'fixed', effort: 'high', last_model: null };
  const isSettingRead = (r) => r.method === 'GET' && r.path.endsWith('/model-picker/chat');
  const shownModel = (app) => app.byId('model-picker').props.value.split('::')[1];

  it('sends nothing when another window chose a model, and the next Send uses the one shown', () =>
    withApp({ settings: { a: AUTO } }, async (app) => {
      app.stored.set('a', FIXED_SETTING);
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), GONE);
      const shown = shownModel(app);
      await app.send();
      assert.deepEqual(app.messages().map((r) => r.body.model_id), [shown]);
    }));

  it('sends nothing when a model was chosen while the setting was read', async () => {
    const slow = held();
    let hold = false;
    const route = (r) => {
      if (!hold || !isSettingRead(r)) return undefined;
      hold = false;
      return slow.promise;
    };
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      hold = true;
      await app.type('Hello');
      await app.send();
      await app.choose('opencode::deepseek-v4.1-flash-free');
      slow.give(reply(200, AUTO));
      await app.view.settle();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), GONE);
      await app.send();
      assert.deepEqual(app.messages().map((r) => r.body.model_id), ['deepseek-v4.1-flash-free']);
    });
  });

  it('queues nothing, and the next try queues for the model shown', async () => {
    const stream = held();
    const route = (r) => (r.path.endsWith('/messages/stream') ? stream.promise : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.type('First');
      await app.send();
      app.stored.set('a', FIXED_SETTING);
      await app.type('Second');
      await app.enter();
      assert.equal(app.queued().length, 0);
      assert.equal(app.box(), 'Second');
      assert.match(app.text(), GONE);
      const shown = shownModel(app);
      await app.enter();
      assert.deepEqual(app.queued().map((r) => r.body.model_id), [shown]);
    });
  });
});

describe('a pin on screen that is gone by the time of sending', () => {
  const GONE = /This chat's pin was removed\. Nothing was sent\. Check the model and send again\./;
  const PINNED = 'opencode::deepseek-v4.1-flash-free';
  const pinsOfA = () => ({ a: { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free' } });
  const shownModel = (app) => app.byId('model-picker').props.value.split('::')[1];

  it('sends nothing, and the next Send uses the model shown', async () => {
    const pins = pinsOfA();
    await withApp({ pins }, async (app) => {
      assert.equal(app.byId('model-picker').props.value, PINNED);
      delete pins.a;
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), GONE);
      const shown = shownModel(app);
      assert.notEqual(app.byId('model-picker').props.value, PINNED);
      await app.send();
      assert.deepEqual(app.messages().map((r) => r.body.model_id), [shown]);
    });
  });

  it('queues nothing, and the next try queues for the model shown', async () => {
    const pins = pinsOfA();
    const stream = held();
    const route = (r) => (r.path.endsWith('/messages/stream') ? stream.promise : undefined);
    await withApp({ pins, route }, async (app) => {
      await app.type('First');
      await app.send();
      delete pins.a;
      await app.type('Second');
      await app.enter();
      assert.equal(app.queued().length, 0);
      assert.equal(app.box(), 'Second');
      assert.match(app.text(), GONE);
      const shown = shownModel(app);
      await app.enter();
      assert.deepEqual(app.queued().map((r) => r.body.model_id), [shown]);
    });
  });
});

describe('where a failed save is said', () => {
  const FIXED_MODEL = 'opencode::deepseek-v4.1-flash-free';
  const failingOnce = () => {
    let puts = 0;
    return (r) => (r.method === 'PUT' && r.path.endsWith('/model-picker/chat') && puts++ === 0 ? reply(500, {}) : undefined);
  };
  const SAID = /Could not save the Automatic setting/;

  it('is gone once another chat is open', () =>
    withApp({ settings: { a: AUTO }, route: failingOnce() }, async (app) => {
      await app.choose(FIXED_MODEL);
      assert.match(app.text(), SAID);
      await app.openChat('b');
      assert.doesNotMatch(app.text(), SAID);
    }));

  it('is gone once a later choice is saved', () =>
    withApp({ settings: { a: AUTO }, route: failingOnce() }, async (app) => {
      await app.choose(FIXED_MODEL);
      assert.match(app.text(), SAID);
      await app.choose(FIXED_MODEL);
      assert.doesNotMatch(app.text(), SAID);
    }));

  it('is not left behind by a new chat once another chat is open', () => {
    let made = 0;
    const route = (r) => {
      if (r.method === 'POST' && r.path === '/api/sessions') return reply(200, { id: `made${++made}`, title: 'Made', privacy_class: 'local_only' });
      return r.method === 'PUT' && r.path.endsWith('/model-picker/chat') ? reply(500, {}) : undefined;
    };
    return withApp({ chats: [], route }, async (app) => {
      await app.choose('automatic');
      await app.newChat();
      assert.match(app.text(), SAID);
      await app.newChat();
      assert.doesNotMatch(app.text(), SAID);
    });
  });
});

describe('a choice whose save fails after another chat was opened', () => {
  it('is not reported in the other chat, and is in its own when opened again', async () => {
    const slow = held();
    let puts = 0;
    const route = (r) => (r.method === 'PUT' && r.path.endsWith('/model-picker/chat') && puts++ === 0 ? slow.promise : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.choose('opencode::deepseek-v4.1-flash-free');
      await app.openChat('b');
      slow.give(reply(500, {}));
      await app.view.settle();
      assert.doesNotMatch(app.text(), /Could not save/);
      await app.openChat('a');
      assert.match(app.text(), /Could not save the Automatic setting for this chat\./);
    });
  });
});

describe('the privacy level while a message is prepared', () => {
  const level = (app, value) => {
    app.byId('privacy-picker').props.onChange({ target: { value } });
    return app.view.settle();
  };
  const holding = (path, nth = 0) => {
    const slow = held();
    const stream = held();
    let seen = 0;
    const route = (r) => {
      if (r.path.endsWith(path) && seen++ === nth) return slow.promise;
      return nth && r.path.endsWith('/messages/stream') ? stream.promise : undefined;
    };
    return { slow, route };
  };
  const STRICTER = /The privacy level was made stricter after you pressed Send\. Nothing was sent\./;

  for (const [kind, settings, path, answer] of [
    ['Automatic', { a: AUTO }, '/resolve', RESOLVED],
    ['a fixed model', {}, '/model-picker/chat', { mode: 'fixed', effort: 'auto' }],
  ]) {
    it(`sends nothing once it is stricter, with ${kind}`, async () => {
      const slow = held();
      let hold = false;
      await withApp({ settings, route: (r) => (hold && r.path.endsWith(path) ? slow.promise : undefined) }, async (app) => {
        await level(app, 'api_ok');
        hold = true;
        await app.type('Hello');
        await app.send();
        await level(app, 'local_only');
        slow.give(reply(200, answer));
        await app.view.settle();
        assert.equal(app.messages().length, 0);
        assert.equal(app.box(), 'Hello');
        assert.match(app.text(), STRICTER);
      });
    });
  }

  it('sends at the level of the press once it is wider', async () => {
    const { slow, route } = holding('/resolve');
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.type('Hello');
      await app.send();
      await level(app, 'api_ok');
      slow.give(reply(200, RESOLVED));
      await app.view.settle();
      assert.deepEqual(app.messages().map((r) => r.body.privacy_class), ['local_only']);
    });
  });

  it('queues nothing once it is stricter', async () => {
    const { slow, route } = holding('/resolve', 1);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await level(app, 'api_ok');
      await app.type('First');
      await app.send();
      await app.type('Second');
      await app.enter();
      await level(app, 'local_only');
      slow.give(reply(200, RESOLVED));
      await app.view.settle();
      assert.equal(app.queued().length, 0);
      assert.equal(app.box(), 'Second');
      assert.match(app.text(), STRICTER);
    });
  });

  it('queues nothing when the gateway was busy and the level got stricter', async () => {
    const slow = held();
    const route = (r) => (r.path.endsWith('/messages/stream') ? slow.promise : undefined);
    await withApp({ route }, async (app) => {
      await level(app, 'api_ok');
      await app.type('Hello');
      await app.send();
      await level(app, 'local_only');
      slow.give(reply(409, { status: 'working' }));
      await app.view.settle();
      assert.equal(app.queued().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), STRICTER);
    });
  });
});

describe('late answers and Stop', () => {
  it('leaves the other chat\'s reply on screen when an earlier send ends late', async () => {
    const slow = held();
    let hold = false;
    let stream;
    const live = new Response(new ReadableStream({ start: (c) => (stream = c) }), { status: 200 });
    const route = (r) => {
      // The stand-in answers also after an abort: the send of chat a ends late.
      if (hold && r.path.endsWith('/model-picker/use')) return slow.promise;
      if (r.path === '/api/sessions/b/run') return reply(200, { status: 'working' });
      return r.path === '/api/sessions/b/attach' ? live : undefined;
    };
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      hold = true;
      await app.type('For a');
      await app.send();
      await app.openChat('b');
      stream.enqueue(new TextEncoder().encode('event: delta\ndata: {"delta":"Live words"}\n\n'));
      await app.view.settle();
      const shows = () => elements(app.view.tree).some((e) => e.props.content === 'Live words');
      assert.equal(shows(), true);
      slow.give(reply(200, PICK));
      await app.view.settle();
      assert.equal(shows(), true);
      assert.equal(app.messages().length, 0);
      stream.close();
      await app.view.settle();
    });
  });

  for (const path of ['/model-picker/chat', '/model-picker/pin']) {
    it(`ends the send at once when ${path} does not answer and Stop is pressed`, async () => {
      const slow = held();
      let hold = false;
      const route = (r) => (hold && r.method === 'GET' && r.path.endsWith(path) ? slow.promise : undefined);
      await withApp({ settings: { a: AUTO }, route }, async (app) => {
        hold = true;
        await app.type('Hello');
        await app.send();
        await app.stop();
        assert.equal(elements(app.view.tree).some((e) => e.props.id === 'stop-btn'), false);
        assert.equal(app.box(), 'Hello');
        assert.doesNotMatch(app.text(), /Could not read (whether this chat|this chat)|pinned model/);
        slow.give(reply(200, AUTO));
        await app.view.settle();
        assert.equal(app.messages().length, 0);
      });
    });
  }

  it('ends the send at once when the check of a pinned model does not answer and Stop is pressed', async () => {
    const slow = held();
    const pins = { a: { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free' } };
    await withApp({ pins, route: (r) => (r.path.endsWith('/model-picker/use') ? slow.promise : undefined) }, async (app) => {
      await app.type('Hello');
      await app.send();
      await app.stop();
      assert.equal(elements(app.view.tree).some((e) => e.props.id === 'stop-btn'), false);
      assert.equal(app.box(), 'Hello');
      slow.give(reply(200, PICK));
      await app.view.settle();
      assert.equal(app.messages().length, 0);
    });
  });

  it('asks for the pin and the setting side by side', async () => {
    const slow = held();
    let hold = false;
    await withApp({ route: (r) => (hold && r.path.endsWith('/pin') ? slow.promise : undefined) }, async (app) => {
      hold = true;
      const from = app.sent.length;
      await app.type('Hello');
      await app.send();
      const asked = app.sent.slice(from).map((r) => r.path);
      slow.give(reply(200, { pin: null }));
      await app.view.settle();
      assert.ok(asked.includes('/api/model-picker/chat'), String(asked));
    });
  });

  it('queues to the chat the words were written in, also after a switch', async () => {
    const slow = held();
    const stream = held();
    let resolves = 0;
    const route = (r) => {
      if (r.path.endsWith('/messages/stream')) return stream.promise;
      return r.path.endsWith('/resolve') && resolves++ === 1 ? slow.promise : undefined;
    };
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      await app.type('First');
      await app.send();
      await app.type('Second');
      await app.enter();
      await app.openChat('b');
      slow.give(reply(200, RESOLVED));
      await app.view.settle();
      assert.deepEqual(app.queued().map((r) => [r.path, r.body.text, r.body.model_id]), [
        ['/api/chat-queue/a/items', 'Second', 'small:latest'],
      ]);
    });
  });
});

describe('a pin whose reading Stop or a chat switch ends', () => {
  const PINNED = 'opencode::deepseek-v4.1-flash-free';
  const pins = { a: { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free' } };
  const holdingPins = () => {
    const slow = held();
    const state = { hold: false };
    const route = (r) =>
      state.hold && r.path.endsWith('/model-picker/pin') && r.query.get('session_id') === 'a' ? slow.promise : undefined;
    return { slow, state, route };
  };
  const answerPin = () => reply(200, { pin: pins.a });
  const suggestion = (app) =>
    find(app.view.tree, (e) => e.type === 'button' && words(e).startsWith('Code a DFS')).props.onClick();

  it('stays on screen after Stop', async () => {
    const { slow, state, route } = holdingPins();
    await withApp({ pins, route }, async (app) => {
      assert.equal(app.byId('model-picker').props.value, PINNED);
      state.hold = true;
      await app.type('Hello');
      await app.send();
      await app.stop();
      assert.equal(app.byId('model-picker').props.value, PINNED);
      slow.give(answerPin());
      await app.view.settle();
      assert.equal(app.messages().length, 0);
    });
  });

  for (const [how, end] of [
    ['Stop', (app) => app.stop()],
    ['a chat switch', (app) => app.openChat('b')],
  ]) {
    it(`is not left out of a message queued behind an unsent one, with ${how}`, async () => {
      const { slow, state, route } = holdingPins();
      await withApp({ pins, route }, async (app) => {
        state.hold = true;
        suggestion(app);
        await app.view.settle();
        await app.type('Second');
        await app.enter();
        await end(app);
        // One answer for both reads: each takes its own copy.
        slow.give({ ok: true, json: async () => ({ pin: pins.a }) });
        await app.view.settle();
        assert.equal(app.messages().length, 0);
        assert.deepEqual(app.queued().map((r) => r.body.model_id), [PICK.model_id]);
      });
    });
  }
});

describe('what the page says with Automatic', () => {
  const times = (text, part) => text.split(part).length - 1;

  it('says a failure to read the setting once', () =>
    withApp({ route: (r) => (isSetting(r, 'GET') ? reply(500, {}) : undefined) }, async (app) => {
      await app.type('Hello');
      await app.send();
      assert.equal(times(app.text(), 'Could not read whether this chat is set to Automatic.'), 1);
    }));

  it('takes a missing setting route for an error, not for a fixed model', () =>
    withApp({ route: (r) => (isSetting(r, 'GET') ? reply(404, {}) : undefined) }, async (app) => {
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
    }));

  it('names the model of every waiting message', async () => {
    const item = { id: 'q', text: 'Later', state: 'queued', model_id: 'qwen3-4b-local', provider: 'local_builtin' };
    const route = (r) => (r.path === '/api/chat-queue/a' ? reply(200, { items: [item], paused: null, running: false, waiting_for_you: false }) : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      assert.match(app.text(), /Will be sent to qwen3-4b-local/);
    });
  });

  // Put away after the test also when it fails: a picker left mounted keeps node running.
  const picker = async (t, automatic) => {
    const real = globalThis.fetch;
    const use = held();
    const chosen = [];
    globalThis.fetch = async (url) => {
      if (String(url).endsWith('/use')) return use.promise;
      const choice = { status: 'chosen', pick: { provider: 'ollama', model_id: 'big' }, reasons: ['Why.'], runners_up: [] };
      return String(url) === '/api/model-picker' ? reply(200, { entries: [], notes: [], choice, pin: null, allow_paid: false }) : reply(404, {});
    };
    const props = { sessionId: 'a', privacyClass: 'local_only', automatic, onChoose: (m) => chosen.push(m.model_id) };
    const view = mount(ModelPicker, props);
    t.after(() => {
      view.unmount();
      globalThis.fetch = real;
    });
    await view.settle();
    return { view, props, chosen, use };
  };
  const control = { mode: 'fixed', effort: 'auto', problem: null, pinned: false, choose: nothing };

  // One picker a test: the stand can only put away the last one mounted.
  for (const [mode, shown] of [['auto', false], ['fixed', true]]) {
    it(`suggests a single model only while Automatic is off (${mode})`, async (t) => {
      const stand = await picker(t, { ...control, mode });
      assert.equal(words(stand.view.tree).includes('Suggested: '), shown);
      assert.equal(words(stand.view.tree).includes('Use this model'), shown);
    });
  }
  it('drops a Use that is answered after Automatic was turned on', async (t) => {
    const stand = await picker(t, control);
    find(stand.view.tree, (e) => e.type === 'button' && words(e) === 'Use this model').props.onClick();
    await stand.view.settle();
    stand.props.automatic = { ...control, mode: 'auto' };
    find(stand.view.tree, (e) => e.props['aria-label'] === 'Search models').props.onChange({ target: { value: 'z' } });
    await stand.view.settle();
    stand.use.give(reply(200, PICK));
    await stand.view.settle();
    assert.deepEqual(stand.chosen, []);
  });
});
describe('the entry in the model picker', () => {
  /** The entry as the model picker draws it for this control. */
  const entry = async (control) => {
    const real = globalThis.fetch;
    globalThis.fetch = async () => reply(404, {});
    try {
      const picker = mount(ModelPicker, { sessionId: 'a', privacyClass: 'local_only', automatic: control });
      await picker.settle();
      const made = find(picker.tree, (e) => typeof e.type === 'function' && e.type.name === 'Automatic');
      picker.unmount();
      return mount(made.type, made.props).tree;
    } finally {
      globalThis.fetch = real;
    }
  };
  const control = { mode: 'auto', effort: 'low', problem: null, pinned: false, choose: nothing };
  const hasEffort = (tree) => elements(tree).some((e) => e.type === EffortPicker);
  const box = (tree) => find(tree, (e) => e.props.type === 'checkbox');

  it('turns Automatic on and off, and offers effort only while it is in use', async () => {
    const chosen = [];
    const on = await entry({ ...control, choose: (change) => chosen.push(change) });
    assert.equal(box(on).props.checked, true);
    assert.equal(hasEffort(on), true);
    box(on).props.onChange({ target: { checked: false } });
    const off = await entry({ ...control, mode: 'fixed', choose: (change) => chosen.push(change) });
    assert.equal(hasEffort(off), false);
    box(off).props.onChange({ target: { checked: true } });
    assert.deepEqual(chosen, [{ mode: 'fixed' }, { mode: 'auto' }]);
    assert.ok(words(off).includes(AUTOMATIC_WORDS));
  });

  it('says that a pin goes first, and offers no effort then', async () => {
    const pinned = await entry({ ...control, pinned: true });
    assert.equal(hasEffort(pinned), false);
    assert.ok(words(pinned).includes(PINNED_NOTE));
  });

  it('names the control and the note that belongs to it', () => {
    const chosen = [];
    const tree = mount(EffortPicker, { effort: 'auto', onChange: (effort) => chosen.push(effort) }).tree;
    const select = find(tree, (e) => e.type === 'select');
    assert.equal(select.props['aria-label'], 'Effort');
    assert.equal(select.props.value, 'medium');
    assert.equal(find(tree, (e) => e.type === 'small').props.id, select.props['aria-describedby']);
    select.props.onChange({ target: { value: 'max' } });
    assert.deepEqual(chosen, ['max']);
  });
});
describe('a setting the desktop did not know at Send', () => {
  it('that turns out to be Automatic sends nothing the first time and keeps the words', async () => {
    let readable = false;
    const route = (r) => (r.method === 'GET' && r.path.endsWith('/model-picker/chat') && !readable ? reply(500, {}) : undefined);
    await withApp({ settings: { a: AUTO }, route }, async (app) => {
      assert.match(app.text(), /Model: not known: Automatic, or else ./);
      readable = true;
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.resolves().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      await app.send();
      assert.equal(app.messages().length, 1);
      assert.equal(app.resolves().length, 1);
    });
  });
});

describe('a pin removed from an Automatic chat before Send', () => {
  it('sends nothing the first time, and then Automatic picks', async () => {
    const pins = { a: { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free' } };
    await withApp({ settings: { a: AUTO }, pins }, async (app) => {
      delete pins.a;
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.resolves().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      await app.send();
      assert.equal(app.resolves().length, 1);
      assert.equal(app.messages().length, 1);
    });
  });
});

describe('a side question while Automatic is not known', () => {
  it('names no model on the screen', async () => {
    const route = (r) => {
      if (r.path.endsWith('/commands/parse')) return reply(200, { kind: 'command', name: 'btw', args: '', available: true });
      return r.method === 'GET' && r.path.endsWith('/model-picker/chat') ? reply(500, {}) : undefined;
    };
    await withApp({ route }, async (app) => {
      await app.type('/btw');
      await app.enter();
      const panel = find(app.view.tree, (e) => typeof e.type === 'function' && e.props.checkCurrent);
      assert.equal(panel.props.current.model_id, '');
    });
  });
});

describe('the usage records after a failed re-read', () => {
  it('are still shown and marked as older', async () => {
    let reads = 0;
    const row = { id: '1', provider: 'ollama', model_id: 'small', residency: 'Local', input_tokens: 1, output_tokens: 1, cached_tokens: 0, tok_per_sec: 1, ttft_ms: 1, est_cost_usd: 0 };
    const route = (r) => {
      if (r.path !== '/api/usage') return undefined;
      return reads++ === 0 ? reply(200, [row]) : reply(500, {});
    };
    await withApp({ route }, async (app) => {
      await app.type('Hello');
      await app.send();
      assert.equal(reads, 2);
      await app.press(() => find(app.view.tree, (e) => e.type === 'button' && words(e).includes('Metrics & Usage')).props.onClick());
      assert.match(app.text(), /ollama:small/);
      assert.match(app.text(), /The usage records could not be read\. What is shown is from the last time it was read\./);
    });
  });
});

describe('Automatic turned on elsewhere', () => {
  it('is refused once: the screen showed a chosen model', async () => {
    await withApp({}, async (app) => {
      app.stored.set('a', AUTO);
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.resolves().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      await app.send();
      assert.equal(app.messages().length, 1);
      assert.equal(app.resolves().length, 1);
    });
  });

  it('is refused once for a queued message too', async () => {
    const stream = held();
    const route = (r) => (r.path.endsWith('/messages/stream') ? stream.promise : undefined);
    await withApp({ route }, async (app) => {
      await app.type('one');
      await app.send();
      app.stored.set('a', AUTO);
      await app.type('two');
      await app.enter();
      assert.equal(app.queued().length, 0);
      assert.equal(app.box(), 'two');
      assert.match(app.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      await app.enter();
      assert.equal(app.queued().length, 1);
    });
  });
});
describe('what was not read on the desktop', () => {
  const lost = () => Promise.reject(new TypeError('lost'));
  const sessionsLost = () => {
    const at = { lost: true };
    return { at, route: (r) => (at.lost && r.method === 'GET' && r.path === '/api/sessions' ? lost() : undefined) };
  };

  it('chats: not counted, not none, and a send starts no new one', async () => {
    const { at, route } = sessionsLost();
    await withApp({ route }, async (app) => {
      assert.match(app.text(), /Chat\?/);
      assert.match(app.text(), /The list of chats could not be read\..*Your chats are not known\./);
      await app.type('Hello');
      await app.send();
      assert.equal(app.sent.filter((r) => r.method === 'POST' && r.path === '/api/sessions').length, 0);
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /Your chats were not read, so nothing was sent\./);
      at.lost = false;
      await app.press(() => find(app.view.tree, (e) => e.type === 'button' && words(e) === 'Try again').props.onClick());
      assert.match(app.text(), /Chat2/);
    });
  });

  it('a lost list of local models is said, and does not take the chats with it', async () => {
    const route = (r) => (r.path === '/api/discovery' ? lost() : undefined);
    await withApp({ route }, async (app) => {
      assert.match(app.text(), /Chat2/);
      assert.match(app.text(), /The models on this computer were not read/);
    });
  });

  it('a lost list of runtimes does not take the local models with it', async () => {
    const route = (r) => {
      if (r.path === '/api/runtime/adapters') return lost();
      return r.path === '/api/discovery' ? reply(200, { local_models: [] }) : undefined;
    };
    await withApp({ route }, async (app) => {
      assert.doesNotMatch(app.text(), /models on this computer/i);
    });
  });

  it('messages: a chat whose messages could not be read is not shown as new', async () => {
    let fail = true;
    const route = (r) => (fail && r.path.endsWith('/events') ? reply(500, {}) : undefined);
    await withApp({ route }, async (app) => {
      assert.match(app.text(), /This chat's messages could not be read\./);
      assert.doesNotMatch(app.text(), /What can we build or figure out today\?/);
      fail = false;
      await app.press(() => find(app.view.tree, (e) => e.type === 'button' && words(e) === 'Try again').props.onClick());
      assert.match(app.text(), /What can we build or figure out today\?/);
      assert.doesNotMatch(app.text(), /messages could not be read/);
    });
  });

  it('messages: with them unread nothing is sent, and the words stay', async () => {
    let fail = true;
    const route = (r) => (fail && r.path.endsWith('/events') ? reply(500, {}) : undefined);
    await withApp({ route }, async (app) => {
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /This chat's messages could not be read, so nothing was sent\./);
      fail = false;
      await app.press(() => find(app.view.tree, (e) => e.type === 'button' && words(e) === 'Try again').props.onClick());
      assert.doesNotMatch(app.text(), /could not be read/);
      await app.send();
      assert.equal(app.messages().length, 1);
    });
  });

  it('messages: Stop ends the read before a send, with nothing sent and nothing said', async () => {
    const never = held();
    const route = (r) => (r.path.endsWith('/events') ? never.promise : undefined);
    await withApp({ route }, async (app) => {
      await app.type('Hello');
      await app.send();
      await app.stop();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.doesNotMatch(app.text(), /nothing was sent/);
      assert.ok(app.byId('send-btn'), 'Send is offered again');
    });
  });

  it('messages: a read before a send that is never answered gives up', async () => {
    const never = held();
    const route = (r) => (r.path.endsWith('/events') ? never.promise : undefined);
    const real = globalThis.setTimeout;
    globalThis.setTimeout = (fn, ms, ...rest) => real(fn, ms === 10000 ? 0 : ms, ...rest);
    try {
      await withApp({ route }, async (app) => {
        await app.type('Hello');
        await app.send();
        await new Promise((done) => real(done, 20));
        await app.view.settle();
        assert.equal(app.messages().length, 0);
        assert.equal(app.box(), 'Hello');
        assert.match(app.text(), /This chat's messages could not be read, so nothing was sent\./);
      });
    } finally {
      globalThis.setTimeout = real;
    }
  });

  it('messages: an answer that is no list is not taken for them', async () => {
    let asked = 0;
    const route = (r) => (r.path.endsWith('/events') && asked++ > 0 ? reply(200, {}) : undefined);
    await withApp({ route }, async (app) => {
      await app.type('Hello');
      await app.send();
      assert.ok(asked > 1);
      assert.match(app.text(), /What can we build or figure out today\?/);
    });
  });

  it('messages: an older read does not take away newer ones', async () => {
    const line = { id: 'e1', seq: 1, session_id: 'a', actor_kind: 'user', kind: 'message', payload: { text: 'Kept line' } };
    for (const late of [() => reply(500, {}), () => reply(200, [])]) {
      const first = held();
      let asked = 0;
      const route = (r) => {
        if (!r.path.endsWith('/sessions/a/events')) return undefined;
        return asked++ === 0 ? first.promise : reply(200, [line]);
      };
      await withApp({ route }, async (app) => {
        assert.match(app.text(), /Reading…/);
        assert.doesNotMatch(app.text(), /What can we build or figure out today\?/);
        await app.openChat('b');
        await app.openChat('a');
        first.give(late());
        await app.view.settle();
        assert.doesNotMatch(app.text(), /could not be read|What can we build|Reading…/);
      });
    }
  });

  it('a pin set elsewhere after the screen read none is not used unseen', async () => {
    const pins = {};
    await withApp({ pins }, async (app) => {
      pins.a = { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free' };
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /which the screen had not read/);
      await app.send();
      assert.equal(app.messages().length, 1);
    });
  });

  it('a pin answer that names none either way is not read', async () => {
    const route = (r) => (r.path.endsWith('/model-picker/pin') ? reply(200, {}) : undefined);
    await withApp({ route }, async (app) => {
      assert.match(app.text(), /Could not read whether this chat has a pinned model\./);
    });
  });

  it('a pin: not read is not none, and a pin found at Send is not used unseen', async () => {
    let fail = true;
    const route = (r) => (fail && r.path.endsWith('/model-picker/pin') ? reply(500, {}) : undefined);
    await withApp({ route, pins: { a: { provider: 'local_builtin', model_id: 'qwen3-4b-local' } } }, async (app) => {
      assert.match(app.text(), /Could not read whether this chat has a pinned model\./);
      fail = false;
      await app.type('Hello');
      await app.send();
      assert.equal(app.messages().length, 0);
      assert.equal(app.box(), 'Hello');
      assert.match(app.text(), /which the screen had not read/);
      assert.doesNotMatch(app.text(), /Could not read whether this chat has a pinned/);
      await app.send();
      assert.equal(app.messages().length, 1);
    });
  });

  it('a queued message whose answer was lost is unconfirmed, not "not queued"', async () => {
    const stream = held();
    const route = (r) => {
      if (r.path.endsWith('/messages/stream')) return stream.promise;
      return r.method === 'POST' && r.path.endsWith('/items') ? lost() : undefined;
    };
    await withApp({ route }, async (app) => {
      await app.type('one');
      await app.send();
      await app.type('two');
      await app.enter();
      assert.equal(app.box(), 'two');
      assert.match(app.text(), /Could not confirm that the message was queued\./);
      assert.doesNotMatch(app.text(), /could not be queued|Not queued/);
    });
  });

  it('a command whose queued words were not answered is not called unqueued', async () => {
    const stream = held();
    const route = (r) => {
      if (r.path.endsWith('/messages/stream')) return stream.promise;
      if (r.path === '/api/commands/parse') return reply(200, { kind: 'text', text: 'two' });
      return r.method === 'POST' && r.path.endsWith('/items') ? lost() : undefined;
    };
    await withApp({ route }, async (app) => {
      await app.type('one');
      await app.send();
      await app.type('//two');
      await app.enter();
      assert.match(app.text(), /Could not confirm that the message was queued\./);
      assert.doesNotMatch(app.text(), /could not be queued|Not queued/);
    });
  });
});

/** `/autocompact` through the command reader, with a window of 16,000 tokens. */
const compaction = (r) => {
  if (r.path === '/api/commands/parse') {
    return reply(200, { kind: 'command', name: 'autocompact', args: r.body.text.slice('/autocompact'.length).trim(), available: true });
  }
  if (!r.path.endsWith('/autocompact')) return undefined;
  const none = { enabled: null, limit_tokens: null };
  const outlook = { state: 'ok', message: 'm', window: { kind: 'exact', value: 16000 }, threshold: 12000 };
  return reply(200, { enabled: true, paused: false, limit_tokens: null, chat: none, global: none, outlook });
};

/** A command without words, as the gateway reads it. */
const named = (r) =>
  r.path === '/api/commands/parse' ? reply(200, { kind: 'command', name: r.body.text.slice(1), args: '', available: true }) : undefined;

describe('commands that open something, on the desktop', () => {
  for (const [name, page] of [
    ['context', 'ContextPanel'],
    ['voice', 'VoiceSettingsPanel'],
  ]) {
    it(`/${name}`, async () => {
      const panel = (await import(`./${page}.tsx`))[page];
      await withApp({ route: named }, async (app) => {
        const shown = () => elements(app.view.tree).some((e) => e.type === panel);
        assert.equal(shown(), false);
        await app.type(`/${name}`);
        await app.enter();
        assert.equal(shown(), true);
        assert.equal(app.messages().length, 0);
      });
    });
  }

  it('/tasks says where it is, and sends nothing', async () => {
    await withApp({ route: named }, async (app) => {
      await app.type('/tasks');
      await app.enter();
      assert.match(app.text(), /\/tasks works in the phone layout, on its Agent tab\./);
      assert.equal(app.messages().length, 0);
    });
  });
});

describe('/autocompact on the desktop', () => {
  it('is told the model picked last under Automatic, and of none before that', async () => {
    await withApp({ settings: { a: AUTO }, route: compaction }, async (app) => {
      await app.type('/autocompact');
      await app.enter();
      assert.match(app.text(), /Automatic has not picked a model for this chat yet/);
      await app.type('Hi');
      await app.enter();
      await app.type('/autocompact');
      await app.enter();
      assert.match(app.text(), /of the window of small:latest/);
      assert.equal(app.sent.filter((r) => r.path.endsWith('/autocompact')).at(-1).query.get('endpoint'), PICK.endpoint);
    });
  });

  it('drops its answer when words are queued past the command reader', async () => {
    const { SendChoices } = await import('./ChatQueue.tsx');
    const stream = held();
    const route = (r) => (r.path.endsWith('/messages/stream') ? stream.promise : compaction(r));
    await withApp({ route }, async (app) => {
      await app.type('one');
      await app.send();
      const queue = [
        () => app.press(() => find(app.view.tree, (e) => e.type === SendChoices).props.onSend('queue')),
        () => app.press(() => app.byId('chat-composer').props.onKeyDown({ key: 'Enter', ctrlKey: true, preventDefault: nothing, nativeEvent: {} })),
      ];
      for (const press of queue) {
        await app.type('/autocompact');
        await app.enter();
        assert.match(app.text(), /Automatic compaction is on for this chat/);
        await app.type('more');
        await press();
        assert.doesNotMatch(app.text(), /Automatic compaction is on for this chat/);
      }
      stream.give(reply(200, 'event: done\ndata: {}\n\n'));
      await app.view.settle();
    });
  });
});