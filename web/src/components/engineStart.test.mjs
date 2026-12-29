// The llama.cpp panel's Start button, when the picked model stops being usable.

import assert from 'node:assert/strict';
import { it } from 'node:test';
import { button, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { EngineHostPanel } = await import('./EngineHostPanel.tsx');

it('Start is off, with the reason, only while a read list says the picked model is not usable', async () => {
  globalThis.window.setInterval = () => 0;
  globalThis.window.clearInterval = () => {};
  const model = { id: 'm1', name: 'tiny.gguf', status: 'unverified', usable: true, note: null };
  let models = () => [model];
  gateway({
    'GET /api/engine-host': () => ({ state: 'stopped' }),
    'GET /api/engine-host/options': () => ({
      programs: [{ path: '/bin/llama-server', version: null, cache_ram: null }],
      models: models(),
      hidden_programs: 0,
    }),
    'GET /api/engine-host/settings/m1': () => ({
      sha256: 'a',
      saved: null,
      file_context: null,
      default_cache_ram_mib: null,
    }),
  });
  const screen = mount(EngineHostPanel);
  let tree = await screen.settle();
  const select = (first) => find(tree, (e) => e.type === 'select' && words(e).startsWith(first));
  select('Pick llama-server').props.onChange({ target: { value: '/bin/llama-server' } });
  select('Pick a model file').props.onChange({ target: { value: 'm1' } });
  tree = await screen.settle();

  const readAgain = async () => {
    button(tree, 'Refresh lists').props.onClick();
    tree = await screen.settle();
  };
  const startIsOff = () => button(tree, 'Start').props.disabled;
  const reason = () => words(find(tree, (e) => e.props.id === 'engine-start-blocked'));
  assert.equal(startIsOff(), false);
  assert.equal(reason(), '');

  for (const [change, why] of [
    [{ usable: false, note: 'The file is no longer there.' }, 'The file is no longer there.'],
    [{ usable: false, status: 'changed' }, 'Changed — blocked'],
  ]) {
    models = () => [{ ...model, ...change }];
    await readAgain();
    assert.equal(startIsOff(), true);
    assert.equal(reason(), `The picked model cannot be started: ${why}`);
    assert.equal(select('Pick a model file').props.value, 'm1');
  }

  models = () => {
    throw new TypeError('lost');
  };
  await readAgain();
  assert.equal(startIsOff(), false);
  assert.equal(reason(), '');
  screen.unmount();
});
