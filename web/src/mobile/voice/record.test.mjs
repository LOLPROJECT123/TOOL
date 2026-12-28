// The Record card, with stand-ins for the gateway and the microphone.

import assert from 'node:assert/strict';
import { describe, it, mock } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const listeners = {};
globalThis.window.addEventListener = (name, fn) => (listeners[name] = fn);
globalThis.document.addEventListener = (name, fn) => (listeners[name] = fn);
const show = (state) => {
  globalThis.document.visibilityState = state;
  listeners.visibilitychange();
};

const { default: RecordCard } = await import('./RecordCard.tsx');
const { paired, signedOut } = await import('../shell/reach.ts');

const lost = () => Promise.reject(new TypeError('lost'));
const ready = (...models) => ({ ready: true, problem: null, models, max_seconds: 60 });
const POST = 'POST /api/voice/recording?model=ggml-tiny.bin';

function standInMic({ refused = false } = {}) {
  const mic = { opened: 0, tracksStopped: 0 };
  mic.track = { stop: () => mic.tracksStopped++ };
  const stream = { getTracks: () => [mic.track] };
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

async function open(routes, mic = standInMic()) {
  gateway({ 'GET /api/voice/recording': () => ready('ggml-tiny.bin'), ...routes });
  const screen = mount(RecordCard, { mic: mic.tools, reloadKey: true });
  screen.mic = mic;
  screen.press = async (label) => {
    button(screen.tree, label).props.onClick();
    return screen.settle();
  };
  await screen.settle();
  return screen;
}

const labels = (tree) => elements(tree).filter((e) => e.type === 'button').map((e) => words(e).trim());
const box = (tree) => find(tree, (e) => e.type === 'textarea');
const picker = (tree) => find(tree, (e) => e.type === 'select');
const hasBox = (tree) => elements(tree).some((e) => e.type === 'textarea');

describe('the Record card', () => {
  it('asks for the microphone only after the press, and shows the text to edit and copy', async () => {
    const screen = await open({ [POST]: () => ({ text: 'Hello there.' }) });
    const sent = [];
    const stand = globalThis.fetch;
    globalThis.fetch = (url, init) => {
      if (init?.method === 'POST') sent.push(init);
      return stand(url, init);
    };
    assert.equal(screen.mic.opened, 0);

    let tree = await screen.press('Record');
    assert.equal(screen.mic.opened, 1);
    assert.match(words(tree), /Recording… 0:00/);
    assert.deepEqual(labels(tree), ['Stop', 'Discard']);

    tree = await screen.press('Stop');
    assert.equal(screen.mic.tracksStopped, 1);
    assert.equal(sent.length, 1);
    assert.equal(sent[0].headers['content-type'], 'audio/wav');
    assert.equal(sent[0].body.length, 44 + 320);
    assert.equal(box(tree).props.value, 'Hello there.');
    box(tree).props.onChange({ target: { value: 'Hello again.' } });
    assert.equal(box(await screen.settle()).props.value, 'Hello again.');
    button(screen.tree, 'Copy');
    screen.unmount();
  });

  it('names the only model, and lets the person pick among several', async () => {
    const one = await open({});
    assert.match(words(one.tree), /Speech model: ggml-tiny\.bin/);
    assert.equal(button(one.tree, 'Record').props.disabled, false);
    one.unmount();

    const two = await open({
      'GET /api/voice/recording': () => ready('ggml-base.bin', 'ggml-tiny.bin'),
      [POST]: () => ({ text: 'Picked.' }),
    });
    assert.equal(picker(two.tree).props.value, '');
    assert.equal(button(two.tree, 'Record').props.disabled, true);
    picker(two.tree).props.onChange({ target: { value: 'ggml-tiny.bin' } });
    await two.settle();
    await two.press('Record');
    const tree = await two.press('Stop');
    assert.equal(box(tree).props.value, 'Picked.');
    two.unmount();
  });

  it('keeps the recording and looks again when the model has changed', async () => {
    const screen = await open({
      'GET /api/voice/recording': (n) => (n === 0 ? ready('ggml-tiny.bin') : ready('ggml-base.bin', 'ggml-small.bin')),
      [POST]: () => answer(409, { error: 'The speech model changed. Look again.' }),
      'POST /api/voice/recording?model=ggml-small.bin': () => ({ text: 'Got it.' }),
    });
    await screen.press('Record');
    let tree = await screen.press('Stop');
    assert.match(words(tree), /The speech model changed/);
    assert.equal(button(tree, 'Send again').props.disabled, true);
    picker(tree).props.onChange({ target: { value: 'ggml-small.bin' } });
    await screen.settle();
    tree = await screen.press('Send again');
    assert.equal(box(tree).props.value, 'Got it.');
    screen.unmount();
  });

  it('discards without sending anything', async () => {
    const screen = await open({});
    await screen.press('Record');
    const tree = await screen.press('Discard');
    assert.equal(screen.mic.tracksStopped, 1);
    assert.deepEqual(labels(tree), ['Record']);
    screen.unmount();
  });

  it('says where to set Whisper up, and does not ask for the microphone', async () => {
    const screen = await open({
      'GET /api/voice/recording': (n) =>
        n === 0 ? { ready: false, problem: 'Whisper is not set up. Install it.', models: [] } : ready('ggml-tiny.bin'),
    });
    assert.match(words(screen.tree), /Whisper is not set up\. Install it\./);
    assert.equal(button(screen.tree, 'Record').props.disabled, true);
    assert.equal(screen.mic.opened, 0);
    const tree = await screen.press('Check again');
    assert.equal(button(tree, 'Record').props.disabled, false);
    screen.unmount();
  });

  it('does not offer Record while the set-up is not known', async () => {
    for (const reply of [lost, () => answer(500, {}), () => ({ ready: 'yes' }), () => ready(), () => held().promise]) {
      const screen = await open({ 'GET /api/voice/recording': reply });
      assert.equal(button(screen.tree, 'Record').props.disabled, true);
      screen.unmount();
    }
  });

  it('says in plain words that this address has no microphone', async () => {
    const screen = mount(RecordCard, { mic: null, reloadKey: true });
    const tree = await screen.settle();
    assert.match(words(tree), /only over https or on the computer running TOOL/);
    assert.deepEqual(labels(tree), []);
    screen.unmount();
  });

  it('does not blame the address when the browser cannot record', async () => {
    globalThis.isSecureContext = true;
    try {
      const tree = await mount(RecordCard, { mic: null, reloadKey: true }).settle();
      assert.match(words(tree), /This browser cannot record\./);
      assert.doesNotMatch(words(tree), /https/);
    } finally {
      delete globalThis.isSecureContext;
    }
  });

  it('says when permission was refused', async () => {
    const screen = await open({}, standInMic({ refused: true }));
    const tree = await screen.press('Record');
    assert.match(words(tree), /Microphone permission was refused/);
    assert.deepEqual(labels(tree), ['Record']);
    screen.unmount();
  });

  it('says what happened when a recording gives nothing to send', async () => {
    const cases = [
      [(m) => (m.tools.decode = async () => new Float32Array(0)), /Nothing was recorded\./],
      [(m) => (m.tools.decode = () => Promise.reject(new DOMException('bad', 'EncodingError'))), /could not be read by this browser/],
      [
        (m) =>
          (m.tools.recorder = () => {
            throw new DOMException('no', 'NotSupportedError');
          }),
        /Recording could not start in this browser\./,
      ],
      [(m) => (m.tools.open = () => Promise.reject(new DOMException('none', 'NotFoundError'))), /Could not use the microphone\./],
    ];
    for (const [change, said] of cases) {
      const mic = standInMic();
      change(mic);
      const screen = await open({}, mic);
      let tree = await screen.press('Record');
      if (labels(tree).includes('Stop')) tree = await screen.press('Stop');
      assert.match(words(tree), said);
      if (!/microphone/.test(said.source)) assert.doesNotMatch(words(tree), /Could not use the microphone/);
      screen.unmount();
    }
  });

  it('keeps the recording for one more try when the answer is lost', async () => {
    for (const second of [() => ({ text: 'Got it.' }), lost, () => ({})]) {
      const screen = await open({ [POST]: (n) => (n === 0 ? lost() : second()) });
      await screen.press('Record');
      let tree = await screen.press('Stop');
      assert.match(words(tree), /Could not confirm/);
      assert.deepEqual(labels(tree), ['Send again', 'Discard']);
      tree = await screen.press('Send again');
      assert.deepEqual(labels(tree).filter((l) => l !== 'Copy'), ['Record']);
      if (/Got it/.test(second.toString())) assert.equal(box(tree).props.value, 'Got it.');
      else assert.match(words(tree), /recording was discarded/);
      screen.unmount();
    }
  });

  it('keeps the recording while another one is being written down', async () => {
    const busy = () => answer(409, { error: 'Another recording is being written down.' });
    const screen = await open({ [POST]: (n) => (n < 2 ? busy() : { text: 'Got it.' }) });
    await screen.press('Record');
    let tree = await screen.press('Stop');
    assert.match(words(tree), /Another recording/);
    tree = await screen.press('Send again');
    assert.deepEqual(labels(tree), ['Send again', 'Discard']);
    tree = await screen.press('Send again');
    assert.equal(box(tree).props.value, 'Got it.');
    screen.unmount();
  });

  it('says that the recording was discarded after a refusal', async () => {
    for (const status of [400, 401, 403, 413]) {
      const screen = await open({ [POST]: () => answer(status, { error: 'Refused.' }) });
      await screen.press('Record');
      const tree = await screen.press('Stop');
      assert.match(words(tree), /The recording was discarded\./, `${status}`);
      assert.deepEqual(labels(tree), ['Record'], `${status}`);
      screen.unmount();
    }
  });

  it('keeps a recording Whisper could not write down for one more try', async () => {
    const failed = () => answer(422, { error: 'Whisper could not write this down (exit code 1).' });
    const screen = await open({ [POST]: failed });
    await screen.press('Record');
    let tree = await screen.press('Stop');
    assert.match(words(tree), /exit code 1\)\. The recording is kept for one more try\./);
    assert.deepEqual(labels(tree), ['Send again', 'Discard']);
    tree = await screen.press('Send again');
    assert.match(words(tree), /exit code 1\)\. The recording was discarded\./);
    assert.deepEqual(labels(tree), ['Record']);
    screen.unmount();
  });

  it('adds a second recording below the text in the box', async () => {
    const screen = await open({ [POST]: (n) => ({ text: ['One.', 'Two.'][n] }) });
    await screen.press('Record');
    let tree = await screen.press('Stop');
    box(tree).props.onChange({ target: { value: 'One, edited.' } });
    await screen.settle();
    await screen.press('Record');
    tree = await screen.press('Stop');
    assert.equal(box(tree).props.value, 'One, edited.\nTwo.');
    screen.unmount();
  });

  it('starts one recording for two presses', async () => {
    const screen = await open({});
    const press = button(screen.tree, 'Record').props.onClick;
    press();
    press();
    await screen.settle();
    assert.equal(screen.mic.opened, 1);
    screen.unmount();
  });

  it('stops when the page is hidden and sends only when asked', async () => {
    const screen = await open({ [POST]: () => ({ text: 'Kept.' }) });
    await screen.press('Record');
    show('hidden');
    assert.equal(screen.mic.tracksStopped, 1);
    let tree = await screen.settle();
    assert.match(words(tree), /Recording stopped because the page was hidden\./);
    assert.deepEqual(labels(tree), ['Send', 'Discard']);
    show('visible');
    tree = await screen.settle();
    assert.deepEqual(labels(tree), ['Send', 'Discard']);
    tree = await screen.press('Send');
    assert.equal(box(tree).props.value, 'Kept.');
    screen.unmount();
  });

  it('keeps the recording unsent when the system ends the microphone', async () => {
    const screen = await open({});
    await screen.press('Record');
    screen.mic.track.onended();
    const tree = await screen.settle();
    assert.match(words(tree), /Recording stopped because the microphone was taken away\./);
    assert.deepEqual(labels(tree), ['Send', 'Discard']);
    screen.unmount();
  });

  it('sends nothing by itself when the page is hidden after Stop, before the sound is ready', async () => {
    const later = held();
    const mic = standInMic();
    mic.tools.decode = () => later.promise.then(() => new Float32Array(160));
    const screen = await open({}, mic);
    await screen.press('Record');
    await screen.press('Stop');
    show('hidden');
    later.give();
    const tree = await screen.settle();
    assert.deepEqual(labels(tree), ['Send', 'Discard']);
    show('visible');
    screen.unmount();
  });

  it('offers Check again also while a recording waits', async () => {
    const screen = await open({
      'GET /api/voice/recording': (n) => (n === 1 ? lost() : ready('ggml-tiny.bin')),
      [POST]: () => answer(409, { error: 'Another recording is being written down.' }),
    });
    await screen.press('Record');
    let tree = await screen.press('Stop');
    assert.deepEqual(labels(tree), ['Check again', 'Send again', 'Discard']);
    tree = await screen.press('Check again');
    assert.deepEqual(labels(tree), ['Send again', 'Discard']);
    assert.equal(button(tree, 'Send again').props.disabled, false);
    screen.unmount();
  });

  it('lets go of a microphone still being asked for when the page is hidden', async () => {
    const mic = standInMic();
    const real = mic.tools.open;
    const later = held();
    mic.tools.open = () => later.promise.then(real);
    const screen = await open({}, mic);
    await screen.press('Record');
    show('hidden');
    let tree = await screen.settle();
    assert.match(words(tree), /page was hidden/);
    assert.deepEqual(labels(tree), ['Record']);
    later.give();
    tree = await screen.settle();
    assert.equal(mic.tracksStopped, 1);
    show('visible');
    screen.unmount();
  });

  it('forgets the recording and the text at sign-out and at a new pairing', async () => {
    for (const leave of [signedOut, paired]) {
      const later = held();
      const screen = await open({ [POST]: (n) => (n === 0 ? { text: 'Private words.' } : later.promise) });
      await screen.press('Record');
      await screen.press('Stop');
      await screen.press('Record');
      await screen.press('Stop');
      leave();
      let tree = await screen.settle();
      assert.doesNotMatch(words(tree), /Writing it down/);
      assert.match(words(tree), /the recording was discarded/);
      assert.equal(hasBox(tree), false);
      later.give({ text: 'Late words.' });
      tree = await screen.settle();
      assert.equal(hasBox(tree), false);
      screen.unmount();
    }

    const recording = await open({});
    await recording.press('Record');
    signedOut();
    await recording.settle();
    assert.equal(recording.mic.tracksStopped, 1);
    recording.unmount();
  });

  it('can give up waiting for the text, and an older answer changes nothing', async () => {
    const later = held();
    const screen = await open({ [POST]: (n) => (n === 0 ? later.promise : { text: 'Newer.' }) });
    await screen.press('Record');
    let tree = await screen.press('Stop');
    assert.deepEqual(labels(tree), ['Discard']);
    tree = await screen.press('Discard');
    assert.deepEqual(labels(tree), ['Record']);
    await screen.press('Record');
    later.give({ text: 'Older.' });
    tree = await screen.settle();
    assert.match(words(tree), /Recording… 0:00/);
    assert.equal(hasBox(tree), false);
    tree = await screen.press('Stop');
    assert.equal(box(tree).props.value, 'Newer.');
    screen.unmount();
  });

  it('gives the request up a little after the gateway would', async () => {
    const screen = await open({});
    const stand = globalThis.fetch;
    globalThis.fetch = (url, init) =>
      init?.method === 'POST'
        ? new Promise((_, reject) => init.signal?.addEventListener('abort', () => reject(new DOMException('', 'AbortError'))))
        : stand(url, init);
    mock.timers.enable({ apis: ['setTimeout'] });
    try {
      await screen.press('Record');
      let tree = await screen.press('Stop');
      mock.timers.tick(134_999);
      tree = await screen.settle();
      assert.match(words(tree), /Writing it down/);
      mock.timers.tick(1);
      tree = await screen.settle();
      assert.match(words(tree), /Could not confirm/);
      assert.deepEqual(labels(tree), ['Send again', 'Discard']);
    } finally {
      mock.timers.reset();
    }
    screen.unmount();
  });

  it('lets the microphone go when the screen or the page is left', async () => {
    for (const leave of [(s) => s.unmount(), () => listeners.pagehide()]) {
      const screen = await open({});
      await screen.press('Record');
      assert.equal(screen.mic.tracksStopped, 0);
      leave(screen);
      await screen.settle();
      assert.equal(screen.mic.tracksStopped, 1);
      screen.unmount();
    }
  });
});
