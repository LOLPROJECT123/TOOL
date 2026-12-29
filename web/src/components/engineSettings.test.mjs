import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  changes,
  EMPTY_SETTINGS,
  layersText,
  processorWarning,
  settingTexts,
  sourceText,
  toForm,
  toSettings,
  valueLine,
  isReady,
  focusIfUntouched, modelSettingsStore,
  SAVE_UNCONFIRMED,
} from './engineSettings.ts';

const file = { file_context: 32768, default_cache_ram_mib: 1024 };
const none = toSettings(EMPTY_SETTINGS);

describe('llama.cpp load settings', () => {
  it('sends an empty field as not set, and zero as zero', () => {
    assert.deepEqual(Object.values(none), Array(11).fill(null));
    const set = toSettings({ ...EMPTY_SETTINGS, gpu_layers: '0', cache_ram_mib: '0', kv_type_v: 'q8_0' });
    assert.equal(set.gpu_layers, 0);
    assert.equal(set.cache_ram_mib, 0);
    assert.equal(set.kv_type_v, 'q8_0');
    assert.deepEqual(toSettings(toForm(set)), set);
    assert.deepEqual(toForm(null), EMPTY_SETTINGS);
  });

  it('shows the change before saving', () => {
    assert.deepEqual(changes(none, none, file), []);
    assert.deepEqual(changes(none, { ...none, context: 65536 }, file), [
      'Context: up to 32K -> 64K',
      'Context per slot: up to 32K -> 64K',
    ]);
    assert.deepEqual(changes({ ...none, context: 32768 }, { ...none, context: 65536 }, file)[0], 'Context: 32K -> 64K');
  });

  it('lists a chosen value that looks like the default', () => {
    assert.deepEqual(changes(none, { ...none, cache_ram_mib: 1024, parallel: 1 }, file), [
      "Parallel slots: 1 (TOOL's default) -> 1 (you set it)",
      "Prompt cache in RAM: 1024 MiB (TOOL's default) -> 1024 MiB (you set it)",
    ]);
  });

  it('says where a value comes from once', () => {
    const lines = settingTexts(none, file).map(([label, text]) => valueLine(label, text, none, file));
    assert.equal(lines[0], 'Context: up to 32K (from the model file)');
    assert.equal(lines[4], 'Flash attention: engine default (auto; off on older builds)');
    assert.equal(lines[5], 'KV cache type K: engine default');
    const unread = { file_context: null, default_cache_ram_mib: 1024 };
    assert.equal(valueLine('Context', 'from the model file', none, unread), 'Context: from the model file');
    assert.equal(valueLine('Context per slot', 'unknown', none, unread), 'Context per slot: unknown');
  });

  it('gives the context in all and per slot', () => {
    const texts = new Map(settingTexts({ ...none, context: 65536, parallel: 4 }, file));
    assert.equal(texts.get('Context'), '64K');
    assert.equal(texts.get('Context per slot'), '16K');
    const unread = new Map(settingTexts(none, { file_context: null, default_cache_ram_mib: null }));
    assert.equal(unread.get('Context per slot'), 'unknown');
  });

  it('does not show a prompt cache default to a build without the flag', () => {
    const without = { ...file, no_cache_ram: true };
    const texts = new Map(settingTexts(none, without));
    assert.equal(texts.get('Prompt cache in RAM'), "the engine's own (this build has no --cache-ram)");
    assert.equal(sourceText('Prompt cache in RAM', none, without), "the engine's default");
  });

  it('says where each value comes from', () => {
    assert.equal(sourceText('Context', none, file), 'from the model file');
    assert.equal(sourceText('GPU layers', none, file), "TOOL's default");
    assert.equal(sourceText('GPU layers', { ...none, gpu_layers: 0 }, file), 'you set it');
    assert.equal(sourceText('Context per slot', none, file), 'from the model file');
    assert.equal(sourceText('Context per slot', { ...none, context: 8192 }, file), 'you set it');
    assert.equal(sourceText('Context per slot', { ...none, parallel: 2 }, file), 'you set it');
    assert.equal(sourceText('Context per slot', none, { ...file, file_context: null }), 'unknown');
  });

  it('leaves sampling as the server has it until a value is set', () => {
    const lines = (s, d = file) => settingTexts(s, d).slice(8).map(([label, text]) => valueLine(label, text, s, d));
    assert.deepEqual(lines(none), [
      'Top-k: as the server has it',
      'Top-p: as the server has it',
      'Min-p: as the server has it',
      'Repeat penalty: as the server has it',
    ]);
    const set = toSettings({ ...EMPTY_SETTINGS, top_k: '0', min_p: '0.05' });
    assert.deepEqual([set.top_k, set.min_p, set.top_p], [0, 0.05, null]);
    assert.deepEqual(toSettings(toForm(set)), set);
    assert.equal(lines(set)[0], 'Top-k: 0 (you set it)');
    assert.deepEqual(changes(none, set, file), ['Top-k: as the server has it -> 0', 'Min-p: as the server has it -> 0.05']);
  });

  it('gives no number for sampling that has not been read', () => {
    const unread = settingTexts(none, { ...file, unread: true }).slice(8);
    assert.deepEqual(unread.map(([label, text]) => valueLine(label, text, none, { ...file, unread: true })), [
      'Top-k: not known',
      'Top-p: not known',
      'Min-p: not known',
      'Repeat penalty: not known',
    ]);
  });

  it('warns about layers on the processor only when the server said so', () => {
    assert.equal(
      processorWarning(28, 40),
      '12 of 40 layers run on the processor. Replies are slower. A smaller context or a smaller file may fit.',
    );
    assert.equal(processorWarning(40, 40), null);
    assert.equal(processorWarning(null, null), null);
    assert.equal(layersText(null, null), 'unknown');
    assert.equal(layersText(0, 33), '0 of 33');
  });
});

/** A stand-in for fetch: each request waits until the test answers it. */
function gateway() {
  const sent = [];
  const send = (url, init) =>
    new Promise((resolve, reject) => {
      init.signal.addEventListener('abort', () => reject(init.signal.reason));
      sent.push({
        model: url.split('/').pop(),
        method: init.method,
        body: init.body && JSON.parse(init.body),
        answer: (body, status = 200) => resolve(new Response(JSON.stringify(body), { status })),
      });
    });
  return { sent, send };
}

const held = (saved = null) => ({ sha256: 'h', saved, file_context: 32768, default_cache_ram_mib: 1024 });

/** A store with one model read. */
async function opened(model, waitMs) {
  const g = gateway();
  const store = modelSettingsStore(g.send, waitMs);
  const picked = store.pick(model);
  g.sent[0].answer(held());
  await picked;
  return { ...g, store };
}

/** Lets requests made after an answer or a time limit go out. */
const until = async (done) => {
  for (let i = 0; !done(); i++) {
    assert.ok(i < 400, 'the request never went out');
    await new Promise((r) => setTimeout(r, 5));
  }
};

describe('the settings of the picked model', () => {
  it('offers to try again after a failed read', async () => {
    const g = gateway();
    const store = modelSettingsStore(g.send);
    const picked = store.pick('a');
    assert.equal(isReady(store.get()), false);
    g.sent[0].answer({ error: 'broken' }, 500);
    await picked;
    assert.equal(store.get().readFailed, true);
    assert.equal(isReady(store.get()), false);
    const again = store.retry();
    g.sent[1].answer(held({ ...none, context: 4096 }));
    await again;
    assert.equal(store.get().readFailed, false);
    assert.equal(store.get().typed.context, '4096');
    assert.equal(isReady(store.get()), true);
  });

  it('reads again after a save that never answers', async () => {
    const { store, sent } = await opened('a', 20);
    store.type('context', '8192');
    const saved = store.save();
    assert.equal(isReady(store.get()), false);
    await until(() => sent.length === 3);
    assert.equal(sent[1].method, 'PUT');
    assert.equal(sent[2].method, 'GET');
    sent[2].answer(held());
    await saved;
    assert.equal(store.get().error, SAVE_UNCONFIRMED);
    assert.equal(isReady(store.get()), true);
  });

  it('lets another model be used while a save is out', async () => {
    const { store, sent } = await opened('a');
    store.type('context', '8192');
    const saved = store.save();
    const other = store.pick('b');
    sent[2].answer(held());
    await other;
    assert.equal(isReady(store.get()), true);
    store.type('parallel', '3');
    sent[1].answer(held({ ...none, context: 8192 }));
    await saved;
    assert.equal(store.get().model, 'b');
    assert.equal(store.get().typed.parallel, '3');
    assert.equal(store.get().typed.context, '');
  });

  it('waits for the answer when the model being saved is picked again', async () => {
    const { store, sent } = await opened('a');
    store.type('context', '8192');
    const saved = store.save();
    void store.pick('');
    await store.pick('a');
    assert.equal(sent.length, 2);
    assert.equal(isReady(store.get()), false);
    sent[1].answer(held({ ...none, context: 8192 }));
    await saved;
    assert.equal(store.get().typed.context, '8192');
    assert.equal(isReady(store.get()), true);
  });

  it('keeps the form of one model when another is refused', async () => {
    const { store, sent } = await opened('a');
    const other = store.pick('b');
    sent[1].answer(held());
    await other;
    store.type('context', '8192');
    const why = 'The model file is not the one this server was started with. Stop the server, pick the file again and press Start.';
    store.refused('a', why);
    assert.equal(store.get().model, 'b');
    assert.equal(store.get().typed.context, '8192');
    assert.equal(store.get().error, why);
    store.refused('b', why);
    assert.equal(store.get().model, '');
    assert.equal(store.get().typed.context, '');
  });

  it('removes with the hash, and without it what cannot be used', async () => {
    const { store, sent } = await opened('a');
    void store.remove();
    assert.deepEqual(sent[1].body, { sha256: 'h' });
    const other = store.pick('b');
    sent[2].answer({ error: 'cannot be used' }, 409);
    await other;
    assert.equal(store.get().unusable, true);
    assert.equal(isReady(store.get()), false);
    void store.remove();
    assert.equal(sent[3].method, 'DELETE');
    assert.equal(sent[3].body, undefined);
  });
});

describe('focus after Save or Remove', () => {
  /** What was focused when the answer came, after `meanwhile` happened on the page. */
  async function focused(meanwhile, closed = new AbortController().signal) {
    const page = new EventTarget();
    const calls = [];
    const list = { focus: (options) => calls.push(options) };
    let answer;
    const done = focusIfUntouched(page, () => new Promise((r) => (answer = r)), () => list, closed);
    meanwhile(page);
    answer();
    await done;
    return calls;
  }

  it('goes to the list when nothing was done meanwhile, without scrolling', async () => {
    assert.deepEqual(await focused(() => {}), [{ preventScroll: true }]);
  });

  it('stays where a click or a focus change put it', async () => {
    for (const type of ['pointerdown', 'focusin']) {
      assert.deepEqual(await focused((page) => page.dispatchEvent(new Event(type))), [], type);
    }
  });

  it('is left alone once the page is closed', async () => {
    const page = new AbortController();
    assert.deepEqual(await focused(() => page.abort(), page.signal), []);
  });
});
