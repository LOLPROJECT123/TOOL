// The vision file in the llama.cpp panel: offered, off by default, saved, sent
// with a start, and "on" only when the server says so.

import assert from 'node:assert/strict';
import { it } from 'node:test';
import { button, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import { fileSize, modelSettingsStore, picturesText, visionChange } from './engineSettings.ts';

const { EngineHostPanel } = await import('./EngineHostPanel.tsx');

const file = { sha256: 'v1', name: 'mmproj-tiny.gguf', size: 3 * 1024 * 1024, status: 'unverified', usable: true };

it('pictures are on only when the running server reports them', () => {
  assert.equal(picturesText('m.gguf', true), 'Pictures: on, m.gguf');
  assert.equal(picturesText('m.gguf', null), 'Pictures: asked for (m.gguf), not confirmed');
  assert.equal(picturesText('m.gguf', undefined), 'Pictures: asked for (m.gguf), not confirmed');
  assert.match(picturesText('m.gguf', false), /not confirmed: the server reports that it takes no pictures$/);
  assert.equal(fileSize(file.size), '3 MiB');
  assert.equal(visionChange('', '', [file]), null);
  assert.equal(visionChange('', 'v1', [file]), 'Vision file: Off -> mmproj-tiny.gguf');
  assert.match(visionChange('gone', '', [file]), /not beside this model -> Off$/);
});

it('the saved vision file is filled in, and a save sends the choice', async () => {
  const sent = [];
  const answer = (saved_vision) => ({ sha256: 'h', saved: null, saved_vision, file_context: null });
  const store = modelSettingsStore(async (url, init) => {
    if (init.method === 'PUT') sent.push(JSON.parse(init.body));
    return new Response(JSON.stringify(answer(init.method === 'PUT' ? null : 'v1')));
  });
  await store.pick('m1');
  assert.equal(store.get().vision, 'v1');
  store.pickVision('');
  await store.save();
  assert.equal(sent[0].vision, null);
  await store.pick('');
  assert.equal(store.get().vision, '');
});

it('a vision file is off until picked, goes with the start, and shows what the server says', async () => {
  globalThis.window.setInterval = () => 0;
  globalThis.window.clearInterval = () => {};
  let status = { state: 'stopped', metrics: {} };
  let lost = false;
  const started = [];
  gateway({
    'GET /api/engine-host': () => {
      if (lost) throw new TypeError('lost');
      return status;
    },
    'GET /api/engine-host/options': () => ({
      programs: [{ path: '/bin/llama-server', version: null, cache_ram: null }],
      models: [{ id: 'm1', name: 'tiny.gguf', status: 'unverified', usable: true, note: null, vision_files: [file] }],
      hidden_programs: 0,
    }),
    'GET /api/engine-host/settings/m1': () => ({
      sha256: 'a',
      saved: null,
      saved_vision: null,
      file_context: null,
      default_cache_ram_mib: null,
    }),
    'POST /api/engine-host/stop': () => ({}),
    'POST /api/engine-host/start': () => {
      status = {
        state: 'ready',
        metrics: { vision: true },
        run: { model_name: 'tiny.gguf', program: '/bin/llama-server', settings: {}, vision: { file: file.name, size: file.size } },
      };
      return status;
    },
  });
  const asked = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (input === '/api/engine-host/start') started.push(JSON.parse(init.body));
    return asked(input, init);
  };
  const screen = mount(EngineHostPanel);
  let tree = await screen.settle();
  const select = (first) => find(tree, (e) => e.type === 'select' && words(e).startsWith(first));
  select('Pick llama-server').props.onChange({ target: { value: '/bin/llama-server' } });
  select('Pick a model file').props.onChange({ target: { value: 'm1' } });
  tree = await screen.settle();

  const picker = () => find(tree, (e) => e.type === 'select' && words(e).startsWith('Off'));
  assert.equal(picker().props.value, '');
  assert.match(words(picker()), /mmproj-tiny\.gguf, 3 MiB/);
  picker().props.onChange({ target: { value: 'v1' } });
  tree = await screen.settle();
  button(tree, 'Start').props.onClick();
  tree = await screen.settle();
  assert.equal(started[0].vision_sha256, 'v1');
  assert.match(words(tree), /Pictures: on, mmproj-tiny\.gguf/);
  assert.match(words(tree), /TOOL's chats can't send pictures yet; for now only Check this model uses it\./);
  assert.match(words(tree), /Vision file: mmproj-tiny\.gguf/);

  // A status that cannot be read says nothing about pictures.
  lost = true;
  button(tree, 'Stop').props.onClick();
  tree = await screen.settle();
  assert.match(words(tree), /Pictures: not known/);
  assert.doesNotMatch(words(tree), /Pictures: on/);
  screen.unmount();
});
