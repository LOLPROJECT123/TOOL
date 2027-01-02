// Dictating into the message box, with stand-ins for the gateway, the
// microphone and the chat.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const listeners = {};
globalThis.window.addEventListener = (name, fn) => (listeners[name] = fn);
globalThis.document.addEventListener = (name, fn) => (listeners[name] = fn);
const show = (state) => {
  globalThis.document.visibilityState = state;
  listeners.visibilitychange();
};

const { useDictation } = await import('./useDictation.tsx');
const { paired } = await import('../shell/reach.ts');

const lost = () => Promise.reject(new TypeError('lost'));
const ready = (...models) => ({ ready: true, problem: null, models, max_seconds: 60 });
const SETUP = 'GET /api/voice/recording';
const POST = 'POST /api/voice/recording?model=ggml-tiny.bin';

function standInMic({ refused = false } = {}) {
  const mic = { opened: 0, tracksStopped: 0 };
  const stream = { getTracks: () => [{ stop: () => mic.tracksStopped++ }] };
  mic.tools = {
    open: async () => {
      mic.opened++;
      if (refused) throw new DOMException('no', 'NotAllowedError');
      return stream;
    },
    recorder: () => ({
      state: 'inactive',
      mimeType: 'audio/webm',
      start() {
        this.state = 'recording';
      },
      stop() {
        this.state = 'inactive';
        this.ondataavailable({ data: new Blob(['sound']) });
        this.onstop();
      },
    }),
    decode: async () => new Float32Array(160),
  };
  return mic;
}

/** A chat that keeps its draft as `useChat` does, as far as dictation asks. */
function standInChat() {
  const chat = {
    prompt: '',
    id: 'a',
    draftMark: () => chat.id,
    sameDraft: (mark) => mark === chat.id,
    addToDraft: (text) => (chat.prompt = chat.prompt ? `${chat.prompt} ${text}` : text),
  };
  return chat;
}

/** The hook's two parts in one tree. */
function Probe(props) {
  // Lets a test render again after it changed a prop.
  const [, setRound] = globalThis.standInReact.useState(0);
  props.render = () => setRound((n) => n + 1);
  const { bar, button: mic } = useDictation(props);
  return { type: 'div', props: { children: [bar, mic] } };
}

async function open(routes = {}, { mic = standInMic(), chat = standInChat() } = {}) {
  gateway({ [SETUP]: () => ready('ggml-tiny.bin'), ...routes });
  const caret = [];
  const box = {
    current: {
      get value() {
        return chat.prompt;
      },
      selectionStart: 0,
      selectionEnd: 0,
      focus: () => caret.push('focus'),
      setSelectionRange: (a, b) => caret.push([a, b]),
    },
  };
  globalThis.document.activeElement = null;
  globalThis.document.querySelector = () => null;
  const opened = [];
  const props = { chat, active: true, openVoice: () => opened.push('voice'), box, mic: mic && mic.tools };
  const view = mount(Probe, props);
  Object.assign(view, { mic, chat, props, caret, opened, field: box.current });
  const dictate = (tree) => find(tree, (e) => e.type === 'button' && e.props['aria-label'] === 'Dictate');
  view.dictate = () => {
    dictate(view.tree).props.onClick();
    return view.settle();
  };
  view.press = async (label) => {
    button(view.tree, label).props.onClick();
    return view.settle();
  };
  view.stop = () => {
    find(view.tree, (e) => e.props['aria-label'] === 'Stop recording').props.onClick();
    return view.settle();
  };
  await view.settle();
  return view;
}

const has = (tree, label) => elements(tree).some((e) => e.type === 'button' && words(e).trim() === label);

describe('dictating into the message box', () => {
  it('asks only after the press, and adds the text behind what is typed', async () => {
    let asked = 0;
    const view = await open({
      [SETUP]: () => (asked++, ready('ggml-tiny.bin')),
      [POST]: () => ({ text: 'and this.' }),
    });
    assert.equal(asked, 0);
    assert.equal(view.mic.opened, 0);
    view.chat.prompt = 'Typed.';

    let tree = await view.dictate();
    assert.equal(view.mic.opened, 1);
    assert.match(words(tree), /Recording… 0:00/);
    tree = await view.stop();
    assert.equal(view.chat.prompt, 'Typed. and this.');
    assert.deepEqual(view.caret, ['focus', [16, 16]]);
    view.unmount();
  });

  it('says in one sentence that it is not ready, with the way to the Voice screen', async () => {
    const view = await open({ [SETUP]: () => ({ ready: false, problem: 'Voice is turned off.', models: [] }) });
    const tree = await view.dictate();
    assert.equal(view.mic.opened, 0);
    assert.match(words(tree), /Speech to text isn’t ready: the Voice screen says what to set up\./);
    await view.press('Open Voice');
    assert.deepEqual(view.opened, ['voice']);
    view.unmount();
  });

  it('says so when the set-up cannot be checked, or this address cannot record', async () => {
    const unread = await open({ [SETUP]: () => answer(500, { error: 'No.' }) });
    await unread.dictate();
    assert.equal(unread.mic.opened, 0);
    assert.ok(has(unread.tree, 'Open Voice'));
    unread.unmount();

    const none = await open({ [SETUP]: () => assert.fail('nothing to check') }, { mic: null });
    const tree = await none.dictate();
    assert.match(words(tree), /cannot (record|use the microphone)/);
    assert.ok(has(tree, 'Open Voice'));
    none.unmount();
  });

  it('lets the person choose among several models before the microphone is asked for', async () => {
    const view = await open({
      [SETUP]: () => ready('ggml-base.bin', 'ggml-tiny.bin'),
      [POST]: () => ({ text: 'Picked.' }),
    });
    let tree = await view.dictate();
    assert.equal(view.mic.opened, 0);
    assert.match(words(tree), /Choose a speech model, then press the microphone again\./);
    find(tree, (e) => e.type === 'select').props.onChange({ target: { value: 'ggml-tiny.bin' } });
    await view.settle();
    await view.dictate();
    await view.stop();
    assert.equal(view.chat.prompt, 'Picked.');
    view.unmount();
  });

  it('keeps the text for the chat it was recorded in, and offers it in another', async () => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    await view.dictate();
    await view.stop();
    view.chat.id = 'b';
    view.chat.prompt = 'Other chat.';
    answerIt.give({ text: 'For the first one.' });
    let tree = await view.settle();
    assert.equal(view.chat.prompt, 'Other chat.');
    assert.match(words(tree), /For the first one\./);
    tree = await view.press('Add it here');
    assert.equal(view.chat.prompt, 'Other chat. For the first one.');
    assert.ok(!has(tree, 'Add it here'));
    view.unmount();
  });

  it('adds to the box as it is when the answer arrives', async () => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    await view.dictate();
    await view.stop();
    view.chat.prompt = 'Typed while waiting.';
    answerIt.give({ text: 'Spoken.' });
    await view.settle();
    assert.equal(view.chat.prompt, 'Typed while waiting. Spoken.');
    view.unmount();
  });

  it('keeps a recording whose answer was lost for one more try', async () => {
    const view = await open({ [POST]: (n) => (n === 0 ? lost() : { text: 'Second time.' }) });
    await view.dictate();
    const tree = await view.stop();
    assert.match(words(tree), /kept for one more try/);
    assert.equal(view.chat.prompt, '');
    await view.press('Try again');
    assert.equal(view.chat.prompt, 'Second time.');
    view.unmount();
  });

  it('lets go of the microphone when Home is left, and sends nothing', async () => {
    const view = await open({ [POST]: () => assert.fail('nothing is sent') });
    await view.dictate();
    view.props.active = false;
    view.props.render();
    const tree = await view.settle();
    assert.equal(view.mic.tracksStopped, 1);
    assert.doesNotMatch(words(tree), /Recording…/);
    view.unmount();
  });

  const leave = (view, active = false) => {
    view.props.active = active;
    view.props.render();
    return view.settle();
  };

  it('keeps the text still being written down when Home is left, as a draft that takes no focus', async () => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    view.chat.prompt = 'Typed.';
    await view.dictate();
    await view.stop();
    await leave(view);
    answerIt.give({ text: 'Spoken.' });
    await view.settle();
    assert.equal(view.chat.prompt, 'Typed. Spoken.');
    await leave(view, true);
    assert.deepEqual(view.caret, []);
    view.unmount();
  });

  it('offers text written down after Home was left, if another chat is open by then', async () => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    await view.dictate();
    await view.stop();
    await leave(view);
    view.chat.id = 'b';
    answerIt.give({ text: 'For the first one.' });
    await view.settle();
    const tree = await leave(view, true);
    assert.equal(view.chat.prompt, '');
    assert.match(words(tree), /For the first one\./);
    assert.ok(has(tree, 'Add it here'));
    view.unmount();
  });

  it('keeps a recording whose answer was lost while Home was away', async () => {
    let fail;
    const view = await open({ [POST]: () => new Promise((_, reject) => (fail = reject)) });
    await view.dictate();
    await view.stop();
    await leave(view);
    fail(new TypeError('lost'));
    await view.settle();
    const tree = await leave(view, true);
    assert.match(words(tree), /kept for one more try/);
    view.unmount();
  });

  it('keeps a recording made while the page was hidden, unsent', async () => {
    const view = await open({ [POST]: () => ({ text: 'Sent by hand.' }) });
    await view.dictate();
    show('hidden');
    await view.settle();
    show('visible');
    assert.equal(view.mic.tracksStopped, 1);
    assert.equal(view.chat.prompt, '');
    await view.press('Write it down');
    assert.equal(view.chat.prompt, 'Sent by hand.');
    view.unmount();
  });

  it('does not start when the page is hidden while the set-up is read', async () => {
    const setup = held();
    const view = await open({ [SETUP]: () => setup.promise });
    await view.dictate();
    show('hidden');
    show('visible');
    setup.give(ready('ggml-tiny.bin'));
    await view.settle();
    assert.equal(view.mic.opened, 0);
    view.unmount();
  });

  it('forgets the recording and the offered text at a new pairing', async () => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    await view.dictate();
    await view.stop();
    view.chat.id = 'b';
    answerIt.give({ text: 'Private words.' });
    await view.settle();
    paired();
    const tree = await view.settle();
    assert.doesNotMatch(words(tree), /Private words/);
    view.unmount();
  });

  const arrive = async (setUp) => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    view.chat.prompt = 'Typed here.';
    await view.dictate();
    await view.stop();
    setUp(view);
    answerIt.give({ text: 'Spoken.' });
    await view.settle();
    assert.equal(view.chat.prompt, 'Typed here. Spoken.');
    view.unmount();
    return view.caret;
  };

  it('takes the focus from no other field and no open sheet', async () => {
    assert.deepEqual(await arrive(() => (globalThis.document.activeElement = { tagName: 'INPUT' })), []);
    const sheet = (selector) => (selector === 'dialog[open]' ? {} : null);
    assert.deepEqual(await arrive(() => (globalThis.document.querySelector = sheet)), []);
  });

  it('keeps the cursor and selection of someone typing in the box', async () => {
    const at = (start, end) => (view) => {
      globalThis.document.activeElement = view.field;
      view.field.selectionStart = start;
      view.field.selectionEnd = end;
    };
    assert.deepEqual(await arrive(at(3, 3)), [[3, 3]]);
    assert.deepEqual(await arrive(at(0, 11)), [[0, 11]]);
    assert.deepEqual(await arrive(at(11, 11)), [[19, 19]]);
  });

  it('keeps a waiting recording while the set-up is checked again', async () => {
    const again = held();
    const view = await open({
      [SETUP]: (n) =>
        n === 0 ? ready('ggml-tiny.bin') : n === 1 ? { ready: false, problem: 'Off.', models: [] } : again.promise,
      [POST]: (n) => (n === 0 ? answer(422, { error: 'Whisper failed.' }) : { text: 'In the end.' }),
    });
    await view.dictate();
    let tree = await view.stop();
    assert.match(words(tree), /Speech to text isn’t ready\. Leaving Home discards the recording\./);
    assert.doesNotMatch(words(tree), /Voice screen/);
    assert.match(words(tree), /kept for one more try/);
    assert.ok(!has(tree, 'Open Voice'), 'leaving Home would discard it');
    tree = await view.press('Check again');
    assert.match(words(tree), /Checking speech to text…/);
    again.give(ready('ggml-tiny.bin'));
    await view.settle();
    await view.press('Try again');
    assert.equal(view.chat.prompt, 'In the end.');
    view.unmount();
  });

  it('offers to check again after a failed read, and sets its sentence apart', async () => {
    const view = await open({
      [SETUP]: (n) => (n === 0 ? ready('ggml-tiny.bin') : answer(500, { error: 'No set-up (500)' })),
      [POST]: () => answer(422, { error: 'Whisper failed.' }),
    });
    await view.dictate();
    const tree = await view.stop();
    assert.ok(has(tree, 'Check again'));
    assert.match(words(tree), /No set-up \(500\)\. Whisper failed\./);
    view.unmount();
  });

  it('shows the models again while a recording waits', async () => {
    const view = await open({
      [SETUP]: (n) => (n < 1 ? ready('ggml-tiny.bin') : ready('ggml-base.bin', 'ggml-small.bin')),
      [POST]: () => answer(409, { error: 'The speech model changed.' }),
    });
    await view.dictate();
    const tree = await view.stop();
    find(tree, (e) => e.type === 'select');
    view.unmount();
  });

  it('says that it is checking while the set-up is read', async () => {
    const setup = held();
    const view = await open({ [SETUP]: () => setup.promise });
    const tree = await view.dictate();
    assert.match(words(tree), /Checking speech to text…/);
    await view.press('Discard');
    setup.give(answer(500, { error: 'Late.' }));
    const after = await view.settle();
    assert.equal(view.mic.opened, 0);
    assert.doesNotMatch(words(after), /Late|Checking|Open Voice/);
    view.unmount();
  });

  it('keeps no failed set-up check after Home was left', async () => {
    const view = await open({ [SETUP]: () => answer(500, { error: 'No set-up.' }) });
    assert.match(words(await view.dictate()), /No set-up\./);
    view.props.active = false;
    view.props.render();
    assert.doesNotMatch(words(await view.settle()), /No set-up|Open Voice/);
    view.unmount();
  });

  it('throws the offered text away when asked', async () => {
    const answerIt = held();
    const view = await open({ [POST]: () => answerIt.promise });
    await view.dictate();
    await view.stop();
    view.chat.id = 'b';
    answerIt.give({ text: 'Not wanted.' });
    await view.settle();
    const tree = await view.press('Discard text');
    assert.doesNotMatch(words(tree), /Not wanted/);
    assert.equal(view.chat.prompt, '');
    view.unmount();
  });

  it('records once at a time, also across the Voice screen', async () => {
    // The browser has not answered yet, so no recording timer is left running:
    // the stand can unmount only the screen it mounted last.
    const asking = standInMic();
    asking.tools.open = () => new Promise(() => {});
    const first = await open({}, { mic: asking });
    await first.dictate();
    const { default: RecordCard } = await import('../voice/RecordCard.tsx');
    const mic = standInMic();
    const card = mount(RecordCard, { mic: mic.tools, reloadKey: true });
    await card.settle();
    button(card.tree, 'Record').props.onClick();
    const tree = await card.settle();
    assert.equal(mic.opened, 0);
    assert.match(words(tree), /already under way/);
    card.unmount();
  });
});
