// Dictation in the real message box, on the real Home screen and chat, with
// stand-ins for the gateway and the browser's recorder.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { button, elements, find, held, mount, words } from '../shell/testing/screenStand.mjs';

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
  querySelector: () => null,
});
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerHeight: 900 });
globalThis.ResizeObserver = class {
  observe() {}
  disconnect() {}
};
// A clock that moves only when a test says so.
let clock = 10_000;
performance.now = () => clock;

// A browser that can record.
globalThis.isSecureContext = true;
Object.defineProperty(globalThis.navigator, 'mediaDevices', {
  configurable: true,
  value: { getUserMedia: async () => ({ getTracks: () => [{ stop: nothing }] }) },
});
globalThis.MediaRecorder = class {
  state = 'inactive';
  mimeType = 'audio/webm';
  start() {
    this.state = 'recording';
  }
  stop() {
    this.state = 'inactive';
    this.ondataavailable({ data: new Blob(['sound']) });
    this.onstop();
  }
};
globalThis.OfflineAudioContext = class {
  decodeAudioData = async () => ({ length: 160, numberOfChannels: 1, getChannelData: () => new Float32Array(160) });
};

const { useState } = globalThis.standInReact;
const { useChat } = await import('./useChat.ts');
const { HomeScreen } = await import('./HomeScreen.tsx');
const { Composer } = await import('./Composer.tsx');
const { SendChoices } = await import('../../components/ChatQueue.tsx');

const reply = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });
const PICK = { provider: 'ollama', model_id: 'small:latest', hosted: false, endpoint: 'http://127.0.0.1:11434', name: 'Small' };

const READY = { ready: true, problem: null, models: ['ggml-tiny.bin'] };

async function open({ stream, active = true, setup = READY } = {}) {
  const sent = [];
  globalThis.fetch = async (input, init = {}) => {
    const url = new URL(String(input), 'http://gateway');
    const at = `${init.method ?? 'GET'} ${url.pathname}`;
    sent.push(at);
    if (at === 'GET /api/voice/recording') return reply(200, setup);
    if (at === 'POST /api/voice/recording') return reply(200, { text: 'Spoken.' });
    if (at === 'POST /api/prompt/improve') return reply(200, { changed: true, improved: 'Hello.', model: 'small', context_used: false });
    if (at === 'GET /api/settings/local-only') return reply(200, { enabled: false, airplane: false });
    if (at === 'GET /api/discovery') return reply(200, { local_models: [] });
    if (at === 'GET /api/model-picker/starting-model') return reply(404, {});
    if (at === 'GET /api/model-picker/predictive') return reply(200, { predictive: false });
    if (at === 'GET /api/model-picker/pin') return reply(200, { pin: { provider: 'ollama', model_id: 'small:latest' } });
    if (at === 'GET /api/model-picker/chat') return reply(200, { mode: 'fixed', effort: 'auto' });
    if (at === 'POST /api/model-picker/use') return reply(200, PICK);
    if (url.pathname.endsWith('/messages/stream')) return stream ?? reply(200, 'event: done\ndata: {}\n\n');
    if (url.pathname.endsWith('/events')) return reply(200, []);
    if (url.pathname.endsWith('/run')) return reply(200, { status: 'idle' });
    if (url.pathname.startsWith('/api/chat-queue/')) return reply(200, { items: [], paused: null, running: false, waiting_for_you: false });
    return reply(404, { error: 'no stand-in' });
  };
  const opened = [];
  const at = {};
  const Phone = () => {
    const [modelsOpen, setModelsOpen] = useState(false);
    const chat = useChat({
      chatId: 'a', chatPrivacy: null, setChatId: nothing, reachable: true,
      onListChanged: nothing, showList: nothing, showModels: nothing, notHere: nothing,
    });
    at.chat = chat;
    const home = HomeScreen({
      chat, chatId: 'a', sessions: [], sessionsProblem: null, openChat: nothing, showList: nothing, showRecents: nothing,
      modelsOpen, setModelsOpen, openTask: null, active, homeVisit: 0, reachable: true, signedOut: false,
      openScreen: (id) => opened.push(id),
    });
    at.home = home;
    at.box = find(home, (e) => e.type === Composer).props;
    // A test may put the chat into a state that is long to reach.
    return { type: 'div', props: { children: [Composer({ ...at.box, chat: { ...at.box.chat, ...at.override } })] } };
  };
  const view = mount(Phone);
  await view.settle();
  const press = async (act) => {
    act();
    await view.settle();
  };
  const labelled = (label) => find(view.tree, (e) => e.props['aria-label'] === label);
  const sends = () => sent.filter((a) => a.endsWith('/messages/stream') || a.endsWith('/items')).length;
  const dictate = async () => {
    await press(() => labelled('Dictate').props.onClick());
    await press(() => labelled('Stop recording').props.onClick());
    assert.equal(at.chat.prompt.endsWith('Spoken.'), true);
  };
  const enter = (repeat = false) =>
    press(() => labelled('Message').props.onKeyDown({ key: 'Enter', repeat, preventDefault: nothing, nativeEvent: {} }));
  const cancels = () => sent.filter((a) => a.endsWith('/cancel')).length;
  const queue = () => press(() => find(view.tree, (e) => e.type === SendChoices).props.onSend('queue'));
  /** The line that says why a press did nothing. */
  const why = () => find(view.tree, (e) => e.props.className === 'm-early');
  return { view, at, opened, press, labelled, sends, cancels, queue, why, dictate, enter };
}

describe('dictation in the message box', () => {
  it('has the microphone beside the box and its line above it', async () => {
    const screen = await open();
    assert.equal(screen.labelled('Dictate').type, 'button');
    assert.ok(elements(screen.view.tree).some((e) => e.props.className === 'm-dictate'));
    screen.view.unmount();
  });

  it('knows from Home whether it is shown, and opens the Voice screen', async () => {
    const hidden = await open({ active: false });
    assert.equal(hidden.at.box.active, false);
    hidden.at.box.openVoice();
    assert.deepEqual(hidden.opened, ['voice']);
    hidden.view.unmount();
  });

  it('leads from the message box to the Voice screen when speech to text is not ready', async () => {
    const screen = await open({ setup: { ready: false, problem: 'Voice is turned off.', models: [] } });
    await screen.press(() => screen.labelled('Dictate').props.onClick());
    await screen.press(() => button(screen.view.tree, 'Open Voice').props.onClick());
    assert.deepEqual(screen.opened, ['voice']);
    screen.view.unmount();
  });

  it('sends text that has just arrived neither by Enter nor by Send for half a second', async () => {
    const screen = await open();
    await screen.dictate();
    clock += 400;
    await screen.enter();
    await screen.press(() => screen.labelled('Send').props.onClick());
    assert.equal(screen.sends(), 0);
    assert.equal(words(screen.why()), 'Dictated text had just arrived, so the press did nothing.');

    clock += 200;
    await screen.enter(true);
    assert.equal(screen.sends(), 0, 'a key held down does not send');
    await screen.enter();
    assert.equal(screen.sends(), 1);
    screen.view.unmount();
  });

  it('nor by Queue, Enter or "Send it again" while a reply runs, and Stop still stops', async () => {
    const stream = held();
    const screen = await open({ stream: stream.promise });
    await screen.press(() => screen.at.chat.changePrompt('hello'));
    await screen.enter();
    assert.equal(screen.sends(), 1);
    clock += 1000;
    await screen.dictate();
    let again = 0;
    screen.at.override = { asking: true, sendAnyway: () => again++ };
    await screen.press(() => screen.at.chat.closeError());
    await screen.press(() => screen.at.chat.changePrompt(`${screen.at.chat.prompt} `));
    await screen.queue();
    await screen.enter();
    await screen.press(() => button(screen.view.tree, 'Send it again').props.onClick());
    assert.equal(screen.sends(), 1);
    assert.equal(again, 0);
    await screen.press(() => screen.labelled('Stop the reply').props.onClick());
    assert.equal(screen.cancels(), 1);

    clock += 600;
    await screen.press(() => button(screen.view.tree, 'Send it again').props.onClick());
    assert.equal(again, 1);
    stream.give(reply(200, 'event: done\ndata: {}\n\n'));
    await screen.view.settle();
    screen.view.unmount();
  });

  it('does not stop on a press just as the Send button became Stop', async () => {
    const stream = held();
    const screen = await open({ stream: stream.promise });
    await screen.press(() => screen.at.chat.changePrompt('hello'));
    await screen.enter();
    await screen.press(() => screen.labelled('Stop the reply').props.onClick());
    assert.equal(screen.cancels(), 0);
    assert.equal(words(screen.why()), 'That button had just changed, so the press did nothing.');
    clock += 600;
    await screen.press(() => screen.labelled('Stop the reply').props.onClick());
    assert.equal(screen.cancels(), 1);
    stream.give(reply(200, 'event: done\ndata: {}\n\n'));
    await screen.view.settle();
    screen.view.unmount();
  });

  it('offers Improve prompt from Home, above the box only when there is text', async () => {
    const screen = await open();
    const offers = () => elements(screen.view.tree).filter((e) => e.type === 'button' && words(e) === 'Improve prompt');
    assert.equal(offers().length, 0);
    await screen.press(() => screen.at.chat.changePrompt('hello'));
    assert.equal(offers().length, 1);
    const inHome = () => elements(screen.at.home);
    const improveSheet = () => inHome().filter((e) => e.props.title === 'Improve prompt').length;
    await screen.press(() => offers()[0].props.onClick());
    assert.equal(improveSheet(), 1);
    await screen.press(() => inHome().find((e) => e.props.title === 'Improve prompt').props.onClose());
    assert.equal(improveSheet(), 0);

    // With hardly any height the offer is in the settings sheet.
    await screen.press(() => screen.at.box.onSettings());
    await screen.press(() => button(screen.at.home, 'Improve prompt').props.onClick());
    assert.equal(improveSheet(), 1);
    assert.equal(inHome().some((e) => e.props.title === 'Model and privacy'), false);
    screen.view.unmount();
  });

  it('puts the focus into the message box itself after an accepted suggestion', async () => {
    const screen = await open();
    let focused = 0;
    assert.equal(screen.labelled('Message').props.ref, screen.at.box.boxRef);
    screen.at.box.boxRef.current = { focus: () => focused++ };
    await screen.press(() => screen.at.chat.changePrompt('hello'));
    await screen.press(() => button(screen.view.tree, 'Improve prompt').props.onClick());
    await screen.press(() => button(screen.at.home, 'Suggest a clearer version').props.onClick());
    clock += 600;
    await screen.press(() => button(screen.at.home, 'Accept').props.onClick());
    assert.equal(screen.at.chat.prompt, 'Hello.');
    assert.equal(focused, 1);
    screen.view.unmount();
  });

  it('queues at once when the Send button has only just become Stop', async () => {
    const stream = held();
    const screen = await open({ stream: stream.promise });
    await screen.press(() => screen.at.chat.changePrompt('hello'));
    await screen.enter();
    await screen.press(() => screen.at.chat.changePrompt('and more'));
    await screen.queue();
    assert.equal(screen.sends(), 2);
    stream.give(reply(200, 'event: done\ndata: {}\n\n'));
    await screen.view.settle();
    screen.view.unmount();
  });
});
