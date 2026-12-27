// The "Check what this model can do" panel on the real component, with a
// stand-in gateway.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

globalThis.window.setInterval = () => 0;
globalThis.window.clearInterval = () => {};

const { EngineCheckPanel } = await import('./EngineCheckPanel.tsx');

const READ = 'GET /api/engine-check';
const server = { model_name: 'tiny.gguf', sha256: 'abc', program: 'llama-server', version: null };
const run = (more) => ({
  id: 'r1',
  model_name: 'tiny.gguf',
  program: 'llama-server',
  version: null,
  state: 'done',
  standing: 'current',
  started_at: '2026-12-24T10:00:00Z',
  results: [{ check: 'plain', outcome: 'works', note: 'A reply with text arrived.', tries: 2, differed: true }],
  ...more,
});
const view = (more) => ({ server, running: null, runs: [], more: 0, ...more });

const status = (tree) => words(find(tree, (e) => e.props.role === 'status'));
/** The list entries are components of their own: run them. */
const entries = (tree) => elements(tree).filter((e) => e.type?.name === 'Run').map((e) => e.type(e.props));

/** Stands in for the heading, and counts how often focus is put on it. */
function watchFocus(tree) {
  const focus = { count: 0 };
  find(tree, (e) => e.type === 'h3').props.ref.current = { focus: () => focus.count++ };
  return focus;
}

describe('engine check panel', () => {
  it('says that it is reading, then that it is ready', async () => {
    const first = held();
    gateway({ [READ]: () => first.promise });
    const panel = mount(EngineCheckPanel);
    assert.equal(status(await panel.settle()), 'Reading the check results.');
    assert.equal(button(panel.tree, 'Check this model').props.disabled, true);
    first.give(view());
    const tree = await panel.settle();
    assert.equal(status(tree), 'Ready to check tiny.gguf.');
    assert.equal(button(tree, 'Check this model').props.disabled, false);
    panel.unmount();
  });

  it('says what is sent, pictures too, before the button is pressed', async () => {
    gateway({ [READ]: () => view() });
    const panel = mount(EngineCheckPanel);
    const text = words(await panel.settle());
    assert.match(text, /To check pictures it also sends two small ones that it makes itself\. Nothing of yours is sent\./);
    panel.unmount();
  });

  it('offers Cancel only while a check runs, and then says how it ended', async () => {
    const after = view({ runs: [run({ state: 'cancelled' })] });
    gateway({
      [READ]: (n) => (n === 0 ? view({ running: 'r1', runs: [run({ state: 'running' })] }) : after),
      'POST /api/engine-check/cancel': () => after,
    });
    const panel = mount(EngineCheckPanel);
    let tree = await panel.settle();
    assert.equal(button(tree, 'Check this model').props.disabled, true);
    const focus = watchFocus(tree);
    button(tree, 'Cancel').props.onClick();
    tree = await panel.settle();
    assert.equal(status(tree), 'The last check was cancelled. Ready to check tiny.gguf.');
    assert.throws(() => button(tree, 'Cancel'));
    assert.equal(focus.count, 1);
    panel.unmount();
  });

  it('sends no Cancel when the page is left', async () => {
    let cancelled = 0;
    gateway({
      [READ]: () => view({ running: 'r1', runs: [run({ state: 'running' })] }),
      'POST /api/engine-check/cancel': () => {
        cancelled++;
        return view();
      },
    });
    const panel = mount(EngineCheckPanel);
    await panel.settle();
    panel.unmount();
    await panel.settle();
    assert.equal(cancelled, 0);
  });

  for (const [state, said] of [
    ['done', 'finished'],
    ['ended_early', 'ended early'],
  ]) {
    it(`says that the last check ${said}`, async () => {
      gateway({ [READ]: () => view({ runs: [run({ state })] }) });
      const panel = mount(EngineCheckPanel);
      assert.equal(status(await panel.settle()), `The last check ${said}. Ready to check tiny.gguf.`);
      panel.unmount();
    });
  }

  it('names each delete button, keeps focus after it and says what is not listed', async () => {
    gateway({
      [READ]: (n) => (n === 0 ? view({ runs: [run()], more: 3 }) : view()),
      'DELETE /api/engine-check/r1': () => view(),
    });
    const panel = mount(EngineCheckPanel);
    let tree = await panel.settle();
    assert.match(words(tree), /The newest 1 results are shown\. 3 older ones are stored/);
    const [entry] = entries(tree);
    assert.match(words(entry), /For the server that runs now/);
    const label = find(entry, (e) => e.type === 'strong' && words(e).startsWith('Worked'));
    assert.equal(words(label), 'Worked in 1 of 2 tries');
    assert.equal(words(entry).match(/1 of 2 tries/g).length, 1);
    const remove = button(entry, 'Delete this result');
    assert.match(remove.props['aria-label'], /^Delete the result for tiny\.gguf from .+/);
    const focus = watchFocus(tree);
    remove.props.onClick();
    tree = await panel.settle();
    assert.equal(entries(tree).length, 0);
    assert.equal(focus.count, 1);
    panel.unmount();
  });

  it('after a failed read it no longer says which server a result is for', async () => {
    gateway({
      [READ]: (n) => (n === 0 ? view({ runs: [run()] }) : answer(500, {})),
      'POST /api/engine-check': () => answer(409, { error: 'A check is already running.' }),
    });
    const panel = mount(EngineCheckPanel);
    let tree = await panel.settle();
    button(tree, 'Check this model').props.onClick();
    tree = await panel.settle();
    assert.equal(status(tree), 'Could not read the check results.');
    assert.equal(button(tree, 'Check this model').props.disabled, true);
    const [entry] = entries(tree);
    assert.match(words(entry), /Not known whether this is for the server that runs now/);
    assert.match(words(find(tree, (e) => e.props.role === 'alert')), /already running/);
    panel.unmount();
  });
});
