// "+ Add Local Helper" adds only a local model that a server really lists.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { TeamsAndRouterView } = await import('./Phase2Views.tsx');

const NONE =
  'TOOL found no local model it can add. Start one in Ollama, LM Studio or on the Hardware & Local Models page, press Rescan, then try again.';
const NOT_READ = 'Could not read which local models are running.';
const ALL = 'Every local model TOOL found is already on the team.';
const NOBODY = 'No one is on the team. Add a local helper, or unmute a participant, to run it.';
const hosted = (name) => ({ state: 'ready', endpoint: 'http://127.0.0.1:50123/v1', run: { model_name: name } });

const model = (source_runtime, name, endpoint, path_or_ref = name) => ({ source_runtime, name, path_or_ref, quant: 'unknown', endpoint });
const OLLAMA = model('ollama', 'llama3.2:3b', 'http://127.0.0.1:11434/v1');
/** A file in a folder: found, but nothing answers for it. */
const FILE = model('llamacpp_dir', 'some-file', null, '/models/some-file.gguf');
const CLOUD = model('ollama', 'big:cloud', 'http://127.0.0.1:11434/v1');
const EMBED = model('ollama', 'nomic-embed-text:latest', 'http://127.0.0.1:11434/v1');
const IDLE = { state: 'stopped' };

/** A gateway whose scan lists `models` and whose own server is `server`. */
const serve = (models, server = IDLE) =>
  gateway({ 'GET /api/discovery': () => ({ local_models: models }), 'GET /api/engine-host': () => server });

const rows = (view) => elements(view.tree).filter((e) => e.type === 'tr' && elements(e).some((c) => c.type === 'td'));
const helpers = (view) => rows(view).map(words).filter((w) => w.includes('Local Helper'));
const add = (view) => button(view.tree, '+ Add Local Helper');
const note = (view) => words(find(view.tree, (e) => e.props.id === 'helper-note')).trim();
const press = async (view) => {
  add(view).props.onClick();
  await view.settle();
};

describe('adding a local helper', () => {
  it('asks nothing until it is pressed', async () => {
    const asked = [];
    globalThis.fetch = async (url) => {
      asked.push(url);
      return new Response('{}');
    };
    await mount(TeamsAndRouterView).settle();
    assert.deepEqual(asked, []);
  });

  it('adds the first model a server lists, and sends it as it was found', async () => {
    serve([FILE, CLOUD, EMBED, OLLAMA]);
    const view = mount(TeamsAndRouterView);
    assert.ok(words(view.tree).includes(NOBODY));
    await press(view);
    assert.equal(helpers(view).length, 1);
    assert.match(helpers(view)[0], /ollama:llama3\.2:3b/);
    assert.equal(note(view), 'Added llama3.2:3b (ollama).');
    assert.ok(!words(view.tree).includes(NOBODY));
    assert.equal(button(view.tree, 'Run Team Project').props.disabled, false);
    // It is on this computer, so nothing calls it paid.
    assert.doesNotMatch(words(view.tree), /A paid participant/);

    let sent;
    globalThis.fetch = async (url, init) => {
      sent = JSON.parse(init.body);
      return new Response('{}');
    };
    button(view.tree, 'Run Team Project').props.onClick();
    await view.settle();
    const { provider, model_id, endpoint, role } = sent.participants.at(-1);
    assert.deepEqual([provider, model_id, endpoint], ['ollama', 'llama3.2:3b', OLLAMA.endpoint]);
    // No one else is on the team, so it does the work.
    assert.equal(role, 'implementer');

    // Muting the only active member turns Run off again.
    button(view.tree, 'Active (Mute)').props.onClick();
    await view.settle();
    assert.equal(button(view.tree, 'Run Team Project').props.disabled, true);
    assert.ok(words(view.tree).includes(NOBODY));
  });

  it('takes the server TOOL started, and never a model already on the team', async () => {
    serve([OLLAMA], hosted('hosted-one'));
    const view = mount(TeamsAndRouterView);
    await press(view);
    await press(view);
    assert.equal(helpers(view).length, 2);
    assert.match(helpers(view)[0], /llamacpp:hosted-one.*implementer/);
    assert.match(helpers(view)[1], /ollama:llama3\.2:3b/);
    const roles = elements(view.tree).filter((e) => e.type === 'select' && ['implementer', 'verifier'].includes(e.props.value));
    assert.deepEqual(roles.map((e) => e.props.value), ['implementer', 'verifier']);
    await press(view);
    assert.equal(helpers(view).length, 2);
    assert.equal(note(view), ALL);
  });

  it('adds nothing when TOOL found no model to add, and says what to do', async () => {
    serve([FILE, CLOUD, EMBED], hosted('nomic-embed-text'));
    const view = mount(TeamsAndRouterView);
    await press(view);
    assert.deepEqual(helpers(view), []);
    assert.equal(note(view), NONE);
    assert.equal(add(view).props['aria-disabled'], false);
  });

  it('says it is still reading, and takes no second press meanwhile', async () => {
    const scan = held();
    let reads = 0;
    gateway({ 'GET /api/discovery': () => (reads++, scan.promise), 'GET /api/engine-host': () => IDLE });
    const view = mount(TeamsAndRouterView);
    await press(view);
    assert.equal(note(view), 'Looking for local models…');
    // Marked off, not disabled, so that the focus stays on it.
    assert.equal(add(view).props['aria-disabled'], true);
    assert.equal(add(view).props.disabled, undefined);
    await press(view);
    assert.equal(reads, 1);
    scan.give({ local_models: [OLLAMA] });
    await view.settle();
    assert.equal(helpers(view).length, 1);
    assert.equal(add(view).props['aria-disabled'], false);
  });

  it('never calls a failed read "already on the team"', async () => {
    const lists = { 'GET /api/discovery': { local_models: [OLLAMA] }, 'GET /api/engine-host': hosted('hosted-one') };
    for (const failing of Object.keys(lists)) {
      // Two presses add both; the third read of one route fails, the fourth does not.
      gateway(Object.fromEntries(Object.entries(lists).map(([route, body]) => [route, (n) => (route === failing && n === 2 ? answer(500, {}) : body)])));
      const view = mount(TeamsAndRouterView);
      await press(view);
      await press(view);
      await press(view);
      assert.equal(helpers(view).length, 2, failing);
      assert.ok(note(view).startsWith(NOT_READ), `${failing}: ${note(view)}`);
      let focused = 0;
      add(view).props.ref.current = { focus: () => focused++ };
      button(view.tree, 'Try again').props.onClick();
      await view.settle();
      assert.equal(focused, 1, failing);
      assert.equal(note(view), ALL, failing);
    }
  });

  it('tells a failed read from none running, and reads again when asked', async () => {
    for (const failing of ['GET /api/discovery', 'GET /api/engine-host']) {
      const good = { 'GET /api/discovery': { local_models: [] }, 'GET /api/engine-host': IDLE };
      gateway(Object.fromEntries(Object.entries(good).map(([route, body]) => [route, (n) => (route === failing && n === 0 ? answer(500, {}) : body)])));
      const view = mount(TeamsAndRouterView);
      await press(view);
      assert.deepEqual(helpers(view), [], failing);
      assert.ok(note(view).startsWith(NOT_READ), `${failing}: ${note(view)}`);
      button(view.tree, 'Try again').props.onClick();
      await view.settle();
      assert.equal(note(view), NONE, failing);
    }
  });

  it('writes nothing into a page that was left', async () => {
    const scan = held();
    gateway({ 'GET /api/discovery': () => scan.promise, 'GET /api/engine-host': () => IDLE });
    const view = mount(TeamsAndRouterView);
    await press(view);
    view.unmount();
    scan.give({ local_models: [OLLAMA] });
    await view.settle();
    assert.deepEqual(helpers(view), []);
  });
});
