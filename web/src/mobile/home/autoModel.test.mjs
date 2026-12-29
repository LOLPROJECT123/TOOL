// "Automatic" on the phone: the real chat, the real Home screen and message box,
// against a stand-in gateway.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { elements, find, held, mount, words } from '../shell/testing/screenStand.mjs';

// The message box also uses a layout effect, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});

const nothing = () => {};
Object.assign(globalThis.document, {
  createElement: () => ({ style: {}, getBoundingClientRect: () => ({ height: 16 }), remove: nothing }),
  body: { append: nothing },
});
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerHeight: 900 });
globalThis.ResizeObserver = class {
  observe() {}
  disconnect() {}
};
/** A press just after the Send button changed does nothing: tests step past that. */
const realNow = performance.now.bind(performance);
let skew = 0;
performance.now = () => realNow() + skew;

const { useState } = globalThis.standInReact;
const { NO_LONGER_AUTOMATIC, PIN_REMOVED } = await import('../../components/autoModel.ts');
const { useChat } = await import('./useChat.ts');
const { HomeScreen } = await import('./HomeScreen.tsx');
const { Composer } = await import('./Composer.tsx');
const { Messages } = await import('./Messages.tsx');
const { AutoCompactPanel } = await import('../../components/autocompact/AutoCompactPanel.tsx');
const { ModelPicker } = await import('../../components/ModelPicker.tsx');
const { BtwPanel } = await import('../../components/BtwPanel.tsx');

const PICK = { provider: 'ollama', model_id: 'small:latest', hosted: false, endpoint: 'http://127.0.0.1:11434', name: 'Small' };
const RESOLVED = { ...PICK, status: 'chosen', reasons: ['Runs on this device, with no provider charge.'], effort: 'auto' };
const BUILT_IN = 'qwen3-4b-local';
const PIN = { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free' };
const AUTO = { mode: 'auto', effort: 'high' };
const FIXED = { mode: 'fixed', effort: 'high' };
const reply = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });

/** A gateway with chats "a" and "b". `route` may answer a request of its own. */
function gatewayStand({ settings = {}, pins = {}, route, typing = false } = {}) {
  const sent = [];
  const stored = new Map(Object.entries(settings));
  let made = 0;
  const fetch = async (input, init = {}) => {
    const url = new URL(String(input), 'http://gateway');
    const method = init.method ?? 'GET';
    const body = init.body ? JSON.parse(init.body) : undefined;
    const request = { method, path: url.pathname, query: url.searchParams, body };
    sent.push(request);
    const own = await route?.(request);
    if (own) return own;
    const at = `${method} ${url.pathname}`;
    if (at === 'GET /api/settings/local-only') return reply(200, { enabled: false, airplane: false });
    if (at === 'GET /api/discovery') return reply(200, { local_models: [] });
    if (at === 'GET /api/model-picker/starting-model') return reply(404, {});
    if (at === 'GET /api/model-picker/predictive') return reply(200, { predictive: typing });
    if (at === 'GET /api/model-picker/pin') return reply(200, { pin: pins[url.searchParams.get('session_id')] ?? null });
    if (at === 'GET /api/model-picker/chat') return reply(200, stored.get(url.searchParams.get('session')) ?? { mode: 'fixed', effort: 'auto' });
    if (at === 'PUT /api/model-picker/chat') {
      const saved = { mode: body.mode, effort: body.effort ?? stored.get(body.session_id)?.effort ?? 'auto' };
      stored.set(body.session_id, saved);
      return reply(200, saved);
    }
    if (at === 'POST /api/sessions') return reply(200, { id: `made${++made}`, title: 'Made', privacy_class: body.privacy_class });
    if (at === 'POST /api/model-picker/resolve') return reply(200, RESOLVED);
    if (at === 'POST /api/model-picker/use') return reply(200, PICK);
    // `//words`: the command reader hands them back to be sent, with the box emptied.
    if (at === 'POST /api/commands/parse') return reply(200, { kind: 'text', text: body.text.slice(1) });
    if (url.pathname.endsWith('/messages/stream')) return reply(200, 'event: done\ndata: {}\n\n');
    if (url.pathname.endsWith('/events')) return reply(200, []);
    if (url.pathname.endsWith('/run')) return reply(200, { status: 'idle' });
    if (url.pathname.endsWith('/cancel')) return reply(200, { cancelled: true });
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
    preloads: () => of('POST', '/warm-pool/preload'),
  };
}

async function open({ chatId = 'a', ...options } = {}) {
  const gate = gatewayStand(options);
  const real = globalThis.fetch;
  globalThis.fetch = gate.fetch;
  const at = {};
  /** What the screen asked the app around it to open. */
  const opened = [];
  const Phone = () => {
    const [id, setChatId] = useState(chatId);
    const [modelsOpen, setModelsOpen] = useState(false);
    const chat = useChat({
      chatId: id,
      chatPrivacy: null,
      setChatId,
      reachable: true,
      onListChanged: nothing,
      showList: nothing,
      showModels: nothing,
      notHere: (name) => opened.push(`not here: ${name}`),
      showTasks: () => opened.push('tasks'),
      openScreen: (screen, item) => opened.push(item ? `screen: ${screen} at ${item}` : `screen: ${screen}`),
    });
    Object.assign(at, { chat, setChatId });
    const home = HomeScreen({
      chat, chatId: id, sessions: [], sessionsProblem: null, openChat: setChatId, showList: nothing, showRecents: nothing,
      modelsOpen, setModelsOpen, openTask: null, active: true, homeVisit: 0, reachable: true, signedOut: false,
    });
    const box = find(home, (e) => e.type === Composer);
    const list = elements(home).find((e) => e.type === Messages);
    // The list runs last: a new chat's screen has none, and its hooks must not move the others.
    const composer = Composer(box.props);
    return { type: 'div', props: { children: [home, composer, list ? Messages(list.props) : null] } };
  };
  const view = mount(Phone);
  await view.settle();
  const press = async (act) => {
    act();
    await view.settle();
  };
  const labelled = (label) => find(view.tree, (e) => e.props['aria-label'] === label);
  const textarea = () => labelled('Message');
  const enter = () => press(() => textarea().props.onKeyDown({ key: 'Enter', preventDefault: nothing, nativeEvent: {} }));
  const pill = () => find(view.tree, (e) => e.props.className === 'm-pill m-model');
  const sheet = async () => {
    if (!elements(view.tree).some((e) => e.type === ModelPicker)) await press(() => pill().props.onClick());
    return find(view.tree, (e) => e.type === ModelPicker).props;
  };
  return {
    ...gate,
    view,
    at,
    opened,
    press,
    pill:() => words(pill()),
    status: () => words(find(view.tree, (e) => e.props.className === 'm-autoline')),
    text: () => words(view.tree),
    /** What stands under the last reply. */
    under: () => words(find(view.tree, (e) => e.props.className === 'm-picked')),
    box: () => textarea().props.value,
    type: (value) => press(() => textarea().props.onChange({ target: { value } })),
    enter,
    async say(value) {
      await this.type(value);
      await enter();
    },
    stop: () => {
      skew += 1000;
      return press(() => labelled('Stop the reply').props.onClick());
    },
    picker: sheet,
    async automatic(change = { mode: 'auto' }) {
      const picker = await sheet();
      await press(() => picker.automatic.choose(change));
    },
    async pickByHand() {
      const picker = await sheet();
      await press(() => picker.onChoose({ provider: PIN.provider, model_id: PIN.model_id, hosted: false, name: 'By hand' }));
    },
    openChat: (id) => press(() => at.setChatId(id)),
    newChat: () => press(() => labelled('New chat').props.onClick()),
    done: () => {
      view.unmount();
      globalThis.fetch = real;
    },
  };
}

// One phone a test: the stand can only put away the last one mounted.
const withPhone = async (options, run) => {
  const phone = await open(options);
  try {
    await run(phone);
  } finally {
    phone.done();
  }
};

const isSetting = (r, method = 'GET') => r.method === method && r.path.endsWith('/model-picker/chat');
const models = (phone) => phone.messages().map((r) => r.body.model_id);
const streaming = () => {
  const stream = held();
  return { stream, route: (r) => (r.path.endsWith('/messages/stream') ? stream.promise : undefined) };
};
const GONE = /This chat is no longer set to Automatic\. Nothing was sent\. Check the model and send again\./;
const UNPINNED = /This chat's pin was removed\. Nothing was sent\. Check the model and send again\./;
const STRICTER = /The privacy level was made stricter after you pressed Send\. Nothing was sent\./;
const NOT_SAVED = /Could not save the Automatic setting for this chat\./;

describe('Automatic on the phone', () => {
  it('is off until chosen: a message goes to the chosen model', () =>
    withPhone({}, async (phone) => {
      assert.doesNotMatch(phone.pill(), /Automatic/);
      assert.equal(phone.status(), '');
      await phone.say('Hello');
      assert.equal(phone.resolves().length, 0);
      assert.deepEqual(models(phone), [BUILT_IN]);
    }));

  it('is named in the header with its effort, and says what was picked', () =>
    withPhone({}, async (phone) => {
      await phone.automatic();
      assert.equal(phone.pill(), 'Model: Automatic · Medium');
      await phone.automatic({ mode: 'auto', effort: 'low' });
      assert.equal(phone.pill(), 'Model: Automatic · Low');
      // Nothing about it takes room above the message box.
      assert.equal(phone.status(), '');
      await phone.say('Hello');
      assert.deepEqual(models(phone), ['small:latest']);
      assert.equal(phone.resolves()[0].body.prompt, 'Hello');
      assert.equal(phone.resolves()[0].body.privacy_class, 'local_only');
      assert.match(phone.under(), /Picked Small: Runs on this device, with no provider charge\./);
      assert.equal(phone.status(), '');
    }));

  it('says what was picked under the last reply once it is complete', async () => {
    let writer;
    const body = new ReadableStream({ start: (c) => (writer = c) });
    const route = (r) => (r.path.endsWith('/messages/stream') ? new Response(body) : undefined);
    await withPhone({ settings: { a: AUTO }, route }, async (phone) => {
      const list = () => find(phone.view.tree, (e) => e.props.className === 'm-picked');
      assert.equal(list().props.role, 'status');
      await phone.say('Hello');
      assert.equal(phone.under(), '');
      writer.enqueue(new TextEncoder().encode('event: done\ndata: {}\n\n'));
      writer.close();
      await phone.view.settle();
      assert.match(phone.under(), /^Picked Small: /);
    });
  });

  for (const [what, settings, before, after] of [
    ['Automatic', { a: AUTO }, undefined, 'small:latest'],
    ['a fixed model', {}, BUILT_IN, BUILT_IN],
  ]) {
    it(`gives the long-chat settings the model a message goes to, with ${what}`, () =>
      withPhone({ settings }, async (phone) => {
        await phone.picker();
        await phone.press(() => find(phone.view.tree, (e) => e.type === 'button' && words(e) === 'Long chats: shorten automatically').props.onClick());
        const panel = () => find(phone.view.tree, (e) => e.type === AutoCompactPanel).props;
        assert.equal(panel().modelId, before);
        await phone.say('Hello');
        assert.equal(panel().modelId, after);
        assert.equal(panel().endpoint, after === BUILT_IN ? undefined : PICK.endpoint);
      }));
  }

  it('gives the long-chat settings the address of a model picked by hand', () =>
    withPhone({}, async (phone) => {
      const picker = await phone.picker();
      await phone.press(() => picker.onChoose({ provider: 'ollama', model_id: 'other', hosted: false, name: 'Other', endpoint: 'http://127.0.0.1:1' }));
      await phone.picker();
      await phone.press(() => find(phone.view.tree, (e) => e.type === 'button' && words(e) === 'Long chats: shorten automatically').props.onClick());
      assert.equal(find(phone.view.tree, (e) => e.type === AutoCompactPanel).props.endpoint, 'http://127.0.0.1:1');
    }));

  it('sends nothing when no model is picked, and keeps the words', () =>
    withPhone({ settings: { a: AUTO }, route: (r) => (r.path.endsWith('/resolve') ? reply(409, { error: 'No model fits.' }) : undefined) }, async (phone) => {
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), /No model fits\. Nothing was sent\./);
    }));

  for (const status of [500, 404]) {
    it(`sends nothing when the setting is answered ${status}`, () =>
      withPhone({ route: (r) => (isSetting(r) ? reply(status, {}) : undefined) }, async (phone) => {
        await phone.say('Hello');
        assert.equal(phone.messages().length, 0);
        assert.equal(phone.box(), 'Hello');
        assert.match(phone.text(), /Could not read whether this chat is set to Automatic\./);
      }));
  }

  it('holds a choice made before the first chat, and saves it before the message', () =>
    withPhone({ chatId: null }, async (phone) => {
      await phone.automatic();
      assert.equal(phone.sent.filter((r) => isSetting(r, 'PUT')).length, 0);
      await phone.say('Hello');
      const order = phone.sent.filter((r) => isSetting(r, 'PUT') || r.path.endsWith('/messages/stream'));
      assert.deepEqual(order.map((r) => r.body.session_id ?? r.path), ['made1', '/api/sessions/made1/messages/stream']);
      assert.deepEqual(models(phone), ['small:latest']);
    }));

  for (const [how, leave] of [
    ['opening another chat', (phone) => phone.openChat('b')],
    ['New chat', (phone) => phone.newChat()],
  ]) {
    it(`drops a choice for a chat not made yet on ${how}`, () =>
      withPhone({ chatId: null }, async (phone) => {
        await phone.automatic();
        await leave(phone);
        assert.doesNotMatch(phone.pill(), /Automatic/);
        await phone.say('Hello');
        assert.equal(phone.resolves().length, 0);
      }));
  }

  it('sends nothing from a new chat whose setting could not be saved', () =>
    withPhone({ chatId: null, route: (r) => (isSetting(r, 'PUT') ? reply(500, {}) : undefined) }, async (phone) => {
      await phone.automatic();
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), NOT_SAVED);
    }));
});

describe('a choice held while the first chat is being made', () => {
  for (const [how, leave] of [
    ['Stop', (phone) => phone.stop()],
    ['New chat', (phone) => phone.newChat()],
  ]) {
    it(`stays for the next Send after ${how}`, async () => {
      const slow = held();
      let hold = true;
      const route = (r) => (hold && r.method === 'POST' && r.path === '/api/sessions' ? slow.promise : undefined);
      await withPhone({ chatId: null, route }, async (phone) => {
        await phone.automatic();
        await phone.say('Hello');
        await leave(phone);
        hold = false;
        slow.give(reply(200, { id: 'left', title: 'Left', privacy_class: 'local_only' }));
        await phone.view.settle();
        assert.match(phone.pill(), /Automatic/);
        assert.equal(phone.sent.filter((r) => isSetting(r, 'PUT')).length, 0, 'the abandoned chat gets nothing');
        if (!phone.box()) await phone.type('Hello');
        await phone.enter();
        assert.equal(phone.resolves().length, 1);
        assert.deepEqual(models(phone), ['small:latest']);
      });
    });
  }
});

describe('words sent straight from the box while a command is being read', () => {
  for (const [what, queueing] of [['sent', false], ['queued', true]]) {
    it(`are ${what} with the screen of their own press`, async () => {
      const slow = held();
      const stream = held();
      const route = (r) => {
        if (r.path === '/api/commands/parse') return slow.promise;
        return queueing && r.path.endsWith('/messages/stream') ? stream.promise : undefined;
      };
      await withPhone({ settings: { a: AUTO }, route }, async (phone) => {
        if (queueing) await phone.say('First');
        await phone.say('//one');
        await phone.pickByHand();
        await phone.say('Hello');
        assert.doesNotMatch(phone.text(), GONE);
        assert.equal(queueing ? phone.queued().length : phone.messages().length, 1);
        slow.give(reply(200, { kind: 'text', text: '/one' }));
        await phone.view.settle();
      });
    });
  }
});

describe('the sentences the desktop has copies of', () => {
  it('are the same there', () => {
    const app = readFileSync(new URL('../../App.tsx', import.meta.url), 'utf8');
    for (const sentence of [NO_LONGER_AUTOMATIC, PIN_REMOVED]) assert.ok(app.includes(sentence), sentence);
  });
});

describe('a model chosen by hand on the phone', () => {
  it('ends Automatic and is saved, also when the screen did not show it', () =>
    withPhone({}, async (phone) => {
      phone.stored.set('a', AUTO);
      await phone.pickByHand();
      await phone.say('Hello');
      assert.equal(phone.stored.get('a').mode, 'fixed');
      assert.equal(phone.resolves().length, 0);
      assert.equal(phone.messages().length, 1);
    }));

  it('is waited for by a send', async () => {
    const slow = held();
    await withPhone({ settings: { a: AUTO }, route: (r) => (isSetting(r, 'PUT') ? slow.promise : undefined) }, async (phone) => {
      await phone.pickByHand();
      await phone.say('Hello');
      const early = phone.messages().length;
      phone.stored.set('a', FIXED);
      slow.give(reply(200, FIXED));
      await phone.view.settle();
      assert.equal(early, 0);
      assert.equal(phone.messages().length, 1);
    });
  });

  it('sends nothing while it cannot be saved, and says so in its own chat only', async () => {
    await withPhone({ settings: { a: AUTO }, route: (r) => (isSetting(r, 'PUT') ? reply(500, {}) : undefined) }, async (phone) => {
      await phone.pickByHand();
      assert.match(phone.status(), NOT_SAVED);
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), NOT_SAVED);
      await phone.openChat('b');
      assert.doesNotMatch(phone.text(), NOT_SAVED);
    });
  });
});

describe('what was on screen at the press and no longer is', () => {
  for (const [what, options, change, said] of [
    ['Automatic', { settings: { a: AUTO } }, (phone) => phone.stored.set('a', FIXED), GONE],
    ['a pin', {}, null, UNPINNED],
  ]) {
    const pins = () => (change ? {} : { a: PIN });

    it(`sends nothing once ${what} is gone, and the next Send goes on`, () => {
      const held_ = pins();
      return withPhone({ ...options, pins: held_ }, async (phone) => {
        if (change) change(phone);
        else delete held_.a;
        await phone.say('Hello');
        assert.equal(phone.messages().length, 0);
        assert.equal(phone.box(), 'Hello');
        assert.match(phone.text(), said);
        await phone.enter();
        assert.deepEqual(models(phone), [BUILT_IN]);
      });
    });

    it(`queues nothing once ${what} is gone`, () => {
      const held_ = pins();
      const { route } = streaming();
      return withPhone({ ...options, pins: held_, route }, async (phone) => {
        await phone.say('First');
        if (change) change(phone);
        else delete held_.a;
        await phone.say('Second');
        assert.equal(phone.queued().length, 0);
        assert.equal(phone.box(), 'Second');
        assert.match(phone.text(), said);
        await phone.enter();
        assert.deepEqual(phone.queued().map((r) => r.body.model_id), [BUILT_IN]);
      });
    });
  }

  it('lets a pin beat Automatic, and the pill and the model list say so', () =>
    withPhone({ settings: { a: AUTO }, pins: { a: PIN } }, async (phone) => {
      assert.match(phone.pill(), /\(pinned\)$/);
      assert.equal(phone.status(), '');
      assert.equal((await phone.picker()).automatic.pinned, true);
      await phone.say('Hello');
      assert.equal(phone.resolves().length, 0);
      assert.equal(phone.messages().length, 1);
    }));
});

describe('the privacy level on the phone while a message is prepared', () => {
  const level = (phone, value) => phone.press(() => phone.at.chat.chooseLevel(value));
  const holding = (end) => {
    const slow = held();
    const stream = held();
    const state = { hold: false };
    const route = (r) => {
      if (state.hold && r.path.endsWith(end)) return slow.promise;
      return state.streams && r.path.endsWith('/messages/stream') ? stream.promise : undefined;
    };
    return { slow, stream, state, route };
  };

  for (const [kind, settings, end, answer] of [
    ['Automatic', { a: AUTO }, '/resolve', RESOLVED],
    ['a fixed model', {}, '/model-picker/chat', FIXED],
  ]) {
    it(`sends nothing once it is stricter, with ${kind}`, async () => {
      const { slow, state, route } = holding(end);
      await withPhone({ settings, route }, async (phone) => {
        await level(phone, 'api_ok');
        state.hold = true;
        await phone.say('Hello');
        await level(phone, 'local_only');
        slow.give(reply(200, answer));
        await phone.view.settle();
        assert.equal(phone.messages().length, 0);
        assert.equal(phone.box(), 'Hello');
        assert.match(phone.text(), STRICTER);
      });
    });
  }

  it('sends at the level of the press once it is wider', async () => {
    const { slow, state, route } = holding('/resolve');
    await withPhone({ settings: { a: AUTO }, route }, async (phone) => {
      state.hold = true;
      await phone.say('Hello');
      await level(phone, 'api_ok');
      slow.give(reply(200, RESOLVED));
      await phone.view.settle();
      assert.deepEqual(phone.messages().map((r) => r.body.privacy_class), ['local_only']);
    });
  });

  it('queues nothing once it is stricter', async () => {
    const { slow, state, route } = holding('/resolve');
    state.streams = true;
    await withPhone({ settings: { a: AUTO }, route }, async (phone) => {
      await level(phone, 'api_ok');
      await phone.say('First');
      state.hold = true;
      await phone.say('Second');
      await level(phone, 'local_only');
      slow.give(reply(200, RESOLVED));
      await phone.view.settle();
      assert.equal(phone.queued().length, 0);
      assert.equal(phone.box(), 'Second');
      assert.match(phone.text(), STRICTER);
    });
  });

  it('queues nothing when the gateway was busy and the level got stricter', async () => {
    const slow = held();
    await withPhone({ route: (r) => (r.path.endsWith('/messages/stream') ? slow.promise : undefined) }, async (phone) => {
      await level(phone, 'api_ok');
      await phone.say('Hello');
      await level(phone, 'local_only');
      slow.give(reply(409, { status: 'working' }));
      await phone.view.settle();
      assert.equal(phone.queued().length, 0);
      assert.equal(phone.box(), 'Hello');
    });
  });
});

describe('Stop and a chat switch on the phone', () => {
  const waits = [
    ['the setting', { settings: { a: AUTO } }, '/model-picker/chat', reply.bind(null, 200, AUTO)],
    ['the pin', { settings: { a: AUTO } }, '/model-picker/pin', reply.bind(null, 200, { pin: null })],
    ['the pin of a pinned chat', { pins: { a: PIN } }, '/model-picker/pin', reply.bind(null, 200, { pin: PIN })],
    ['the lock', { settings: { a: AUTO } }, '/settings/local-only', reply.bind(null, 200, { enabled: false, airplane: false })],
    ['the pick',{ settings: { a: AUTO } }, '/model-picker/resolve', reply.bind(null, 200, RESOLVED)],
    ['the check of the picked model', { settings: { a: AUTO } }, '/model-picker/use', reply.bind(null, 200, PICK)],
    ['the check of a pinned model', { pins: { a: PIN } }, '/model-picker/use', reply.bind(null, 200, PICK)],
  ];
  for (const [what, options, end, answer] of waits) {
    for (const [how, leave] of [
      ['Stop', (phone) => phone.stop()],
      ['a chat switch', (phone) => phone.openChat('b')],
    ]) {
      it(`ends the wait for ${what} with ${how}, and sends nothing`, async () => {
        const slow = held();
        let hold = false;
        const route = (r) => (hold && r.method !== 'PUT' && r.path.endsWith(end) ? slow.promise : undefined);
        await withPhone({ ...options, route }, async (phone) => {
          const pinned = phone.pill();
          hold = true;
          await phone.say('//Hello');
          assert.equal(phone.box(), '', 'the words are on their way');
          await leave(phone);
          // The words are back before the gateway has answered anything.
          assert.equal(phone.box(), '//Hello');
          if (how === 'Stop') assert.equal(phone.pill(), pinned);
          hold = false;
          slow.give(answer());
          await phone.view.settle();
          assert.equal(phone.messages().length, 0);
          assert.doesNotMatch(phone.text(), /Nothing was sent/);
        });
      });
    }
  }

  it('does not queue a message when Stop is pressed while the lock is read', async () => {
    const slow = held();
    const stream = held();
    let hold = false;
    const route = (r) => {
      if (hold && r.path.endsWith('/settings/local-only')) return slow.promise;
      return r.path.endsWith('/messages/stream') ? stream.promise : undefined;
    };
    await withPhone({ settings: { a: AUTO }, route }, async (phone) => {
      await phone.say('First');
      hold = true;
      await phone.say('Second');
      await phone.stop();
      hold = false;
      slow.give(reply(200, { enabled: false }));
      await phone.view.settle();
      assert.equal(phone.queued().length, 0);
      assert.match(phone.text(), /You pressed Stop, so nothing was sent\./);
    });
  });

  it('does not queue a message picked while Stop was pressed', async () => {
    const slow = held();
    const stream = held();
    let hold = false;
    const route = (r) => {
      if (hold && r.path.endsWith('/resolve')) return slow.promise;
      return r.path.endsWith('/messages/stream') ? stream.promise : undefined;
    };
    await withPhone({ settings: { a: AUTO }, route }, async (phone) => {
      await phone.say('First');
      hold = true;
      await phone.say('Second');
      await phone.stop();
      slow.give(reply(200, RESOLVED));
      await phone.view.settle();
      assert.equal(phone.queued().length, 0);
      assert.match(phone.text(), /You pressed Stop, so nothing was sent\./);
    });
  });
});

describe('what else Automatic touches on the phone', () => {
  for (const [settings, loads] of [[{ a: AUTO }, 0], [{}, 1]]) {
    it(`loads ${loads} models while typing when the chat is ${loads ? 'fixed' : 'Automatic'}`, () =>
      withPhone({ settings, typing: true }, async (phone) => {
        await phone.type('A long enough message');
        await new Promise((r) => setTimeout(r, 600));
        assert.equal(phone.preloads().length, loads);
      }));
  }

  it('gives the model list the chat\'s setting, and drops it from the pinned case', () =>
    withPhone({ settings: { a: AUTO } }, async (phone) => {
      const picker = await phone.picker();
      assert.equal(picker.automatic.mode, 'auto');
      assert.equal(picker.automatic.effort, 'high');
      assert.equal(picker.automatic.pinned, false);
    }));

  it('names no model for a side question, and says so', () =>
    withPhone({ settings: { a: AUTO } }, async (phone) => {
      await phone.press(() => phone.at.chat.setBtw({ sid: 'a', question: '', n: 1 }));
      const side = find(phone.view.tree, (e) => e.type === BtwPanel).props;
      assert.equal(side.current.model_id, '');
      assert.equal((await side.checkCurrent('a')).model.model_id, '');
      assert.match(phone.text(), /Side questions do not use Automatic\./);
    }));
});

describe('a setting the screen did not know at Send', () => {
  /** The chat is Automatic, and its setting cannot be read until `readable`. */
  const lost = () => {
    const at = { readable: false };
    const route = (r) => (isSetting(r) && !at.readable ? reply(500, {}) : undefined);
    return { at, options: { settings: { a: AUTO }, route } };
  };

  it('is not named as the chosen model', async () => {
    const { options } = lost();
    await withPhone(options, async (phone) => {
      assert.match(phone.pill(), /^Model: not known: Automatic, or else .+/);
    });
  });

  it('that turns out to be Automatic sends nothing the first time and keeps the words', async () => {
    const { at, options } = lost();
    await withPhone(options, async (phone) => {
      at.readable = true;
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.resolves().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      assert.match(phone.pill(), /^Model: Automatic/);
      await phone.enter();
      assert.deepEqual(models(phone), ['small:latest']);
    });
  });

  it('that turns out to be a chosen model sends to it', async () => {
    const { at, options } = lost();
    await withPhone({ ...options, settings: { a: FIXED } }, async (phone) => {
      at.readable = true;
      await phone.say('Hello');
      assert.deepEqual(models(phone), [BUILT_IN]);
    });
  });
});

describe('a pin removed from an Automatic chat, on the phone', () => {
  it('sends nothing the first time, and then Automatic picks', async () => {
    const pins = { a: PIN };
    await withPhone({ settings: { a: AUTO }, pins }, async (phone) => {
      delete pins.a;
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.resolves().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      await phone.enter();
      assert.deepEqual(models(phone), ['small:latest']);
    });
  });
});

describe('a side question on the phone while Automatic is not known', () => {
  it('names no model on the screen', async () => {
    const route = (r) => (isSetting(r) ? reply(500, {}) : undefined);
    await withPhone({ route }, async (phone) => {
      await phone.press(() => phone.at.chat.setBtw({ sid: 'a', question: '', n: 1 }));
      assert.equal(find(phone.view.tree, (e) => e.type === BtwPanel).props.current.model_id, '');
    });
  });
});

describe('Automatic turned on elsewhere, on the phone', () => {
  it('is refused once: the screen showed a chosen model', () =>
    withPhone({}, async (phone) => {
      phone.stored.set('a', AUTO);
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), /set to Automatic, but the screen did not show that when you pressed Send\. Nothing was sent\./);
      await phone.enter();
      assert.deepEqual(models(phone), ['small:latest']);
    }));
});
describe('a pin set elsewhere after the phone read none', () => {
  it('is not used unseen', async () => {
    const pins = {};
    await withPhone({ pins }, async (phone) => {
      pins.a = PIN;
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), /which the screen had not read/);
      await phone.enter();
      assert.equal(phone.messages().length, 1);
    });
  });
});

describe('a phone chat whose messages are being read', () => {
  it('says so, and not once they are read', async () => {
    const slow = held();
    const route = (r) => (r.path.endsWith('/events') ? slow.promise : undefined);
    await withPhone({ route }, async (phone) => {
      const messages = () => find(phone.view.tree, (e) => e.type === Messages).props.chat;
      assert.equal(messages().linesReading, true);
      slow.give(reply(200, []));
      await phone.view.settle();
      assert.equal(messages().linesReading, false);
    });
  });
});

describe('a phone chat whose messages were not read', () => {
  it('keeps saying so, with a way to read them again', async () => {
    let fail = true;
    const route = (r) => (fail && r.path.endsWith('/events') ? reply(500, {}) : undefined);
    await withPhone({ route }, async (phone) => {
      const composer = () => find(phone.view.tree, (e) => e.type === Composer);
      assert.match(phone.text(), /This chat's messages could not be read\./);
      assert.ok(composer());
      fail = false;
      await phone.press(() => phone.at.chat.readLines());
      assert.doesNotMatch(phone.text(), /could not be read/);
    });
  });
});

describe('a phone chat never read, with a message not confirmed', () => {
  it('says so, not that they are being read, when the chat is opened again', async () => {
    const route = (r) => {
      if (r.path.endsWith('/messages/stream')) throw new TypeError('lost');
      if (r.path.endsWith('/events')) return reply(500, {});
      return undefined;
    };
    await withPhone({ route }, async (phone) => {
      await phone.say('Hello');
      assert.equal(phone.messages().length, 1);
      await phone.openChat('b');
      await phone.openChat('a');
      assert.match(phone.text(), /This chat's messages could not be read\./);
      assert.doesNotMatch(phone.text(), /Reading…/);
    });
  });
});

describe('a pin the phone did not read', () => {
  it('is said, and a pin found at Send is not used unseen', async () => {
    const at = { fail: true };
    const route = (r) => (at.fail && r.path.endsWith('/model-picker/pin') ? reply(500, {}) : undefined);
    await withPhone({ route, pins: { a: PIN } }, async (phone) => {
      assert.match(phone.text(), /Could not read whether this chat has a pinned model\./);
      at.fail = false;
      await phone.say('Hello');
      assert.equal(phone.messages().length, 0);
      assert.equal(phone.box(), 'Hello');
      assert.match(phone.text(), /which the screen had not read/);
      await phone.enter();
      assert.equal(phone.messages().length, 1);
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

describe('commands that open something, on the phone', () => {
  for (const [name, opens] of [
    ['tasks', 'tasks'],
    ['voice', 'screen: voice'],
    ['context', 'not here: Context'],
    ['memory', 'screen: settings at memory'],
    ['skills', 'screen: plugins'],
    ['agents', 'not here: Agents'],
    ['eval', 'not here: Eval'],
    ['settings', 'screen: settings'],
    ['usage', 'screen: usage'],
  ]) {
    it(`/${name}`, () =>
      withPhone({ route: named }, async (phone) => {
        await phone.say(`/${name}`);
        assert.deepEqual(phone.opened, [opens]);
        assert.equal(phone.box(), '');
        assert.equal(phone.messages().length, 0);
      }));
  }

  it('are handed to the app by the phone shell', () => {
    const shell = readFileSync(new URL('../shell/MobileShell.tsx', import.meta.url), 'utf8');
    assert.match(shell, /showTasks: \(\) => showTab\('agent'\),/);
    assert.match(shell, /openScreen: \(id, item\) => openScreen\(id, item\),/);
    assert.match(shell, /setItemId\(item \?\? null\);/);
  });
});

describe('/autocompact on the phone', () => {
  it('is told the model picked last under Automatic, and of none before that', async () => {
    await withPhone({ settings: { a: AUTO }, route: compaction }, async (phone) => {
      await phone.say('/autocompact');
      assert.match(phone.text(), /Automatic has not picked a model for this chat yet/);
      await phone.say('Hi');
      await phone.say('/autocompact');
      assert.match(phone.text(), /of the window of small:latest/);
      assert.equal(phone.sent.filter((r) => r.path.endsWith('/autocompact')).at(-1).query.get('endpoint'), PICK.endpoint);
    });
  });

  it('drops its answer when words are queued past the command reader', async () => {
    const { SendChoices } = await import('../../components/ChatQueue.tsx');
    const stream = held();
    const route = (r) => (r.path.endsWith('/messages/stream') ? stream.promise : compaction(r));
    await withPhone({ route }, async (phone) => {
      await phone.say('one');
      const queue = [
        () => phone.press(() => find(phone.view.tree, (e) => e.type === SendChoices).props.onSend('queue')),
        () => phone.press(() => find(phone.view.tree, (e) => e.props['aria-label'] === 'Message').props.onKeyDown({ key: 'Enter', ctrlKey: true, preventDefault: nothing, nativeEvent: {} })),
      ];
      for (const press of queue) {
        await phone.say('/autocompact');
        assert.match(phone.text(), /Automatic compaction is on for this chat/);
        await phone.type('more');
        await press();
        assert.doesNotMatch(phone.text(), /Automatic compaction is on for this chat/);
      }
      stream.give(reply(200, 'event: done\ndata: {}\n\n'));
      await phone.view.settle();
    });
  });
});