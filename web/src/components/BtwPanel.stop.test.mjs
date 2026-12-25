// A Stop whose answer is lost, on the real side-question panel.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { button, elements, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The panel also imports React itself, which the stand-in does not give.
const react = 'export default {}; export const { useState, useRef, useEffect } = globalThis.standInReact;';
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === 'react' ? { url: `data:text/javascript,${encodeURIComponent(react)}`, shortCircuit: true } : next(specifier, context),
});

const { BtwPanel } = await import('./BtwPanel.tsx');
const { STOP_FAILED, stopFailed } = await import('../stops.ts');

globalThis.HTMLElement = class {};

const json = (status, body) => new Response(JSON.stringify(body), { status });

const local = { provider: 'ollama', model_id: 'qwen3', label: 'Qwen', residency: 'Local' };
const answered = {
  id: 'a1', question: 'q', answer: 'The answer', backed: true, note: null, unknown_citations: [], snapshot: [],
  provider: 'ollama', model: 'qwen3', residency: 'Local', cost_usd: 0, cost_source: 'local',
};

test('the text of a stop that could not be confirmed', () => {
  assert.equal(stopFailed(false), 'Could not confirm the stop. It may still be running. You can press Stop again.');
  assert.equal(stopFailed(true), `${STOP_FAILED} The provider may still bill this call.`);
});

for (const [how, reply, then] of [
  ['the reply says it was stopped', () => json(409, { stopped: true }), /TOOL ended the request/],
  ['the answer arrives', () => json(200, answered), /The answer/],
]) {
  test(`that text goes away when ${how}`, async () => {
    const asked = held();
    globalThis.fetch = async (url) => {
      if (url.startsWith('/api/btw/history/')) return json(200, { items: [], shown_limit: 20 });
      if (url === '/api/btw/ask') return asked.promise;
      throw new TypeError('the answer to the stop is lost');
    };
    const view = mount(BtwPanel, {
      sessionId: 's1',
      question: 'q',
      onAsked() {},
      models: [],
      current: local,
      checkCurrent: async () => ({ model: local }),
      privacyClass: 'local_only',
      onClose() {},
      onAddToChat() {},
    });
    await view.settle();
    button(view.tree, 'Stop').props.onClick({ detail: 1 });
    await view.settle();
    assert.ok(words(view.tree).includes(STOP_FAILED), words(view.tree));

    asked.give(reply());
    await view.settle();
    assert.ok(!words(view.tree).includes(STOP_FAILED), words(view.tree));
    assert.match(words(view.tree), then);
    view.unmount();
  });
}

const UNKNOWN =
  "Could not reach the gateway, so TOOL can't tell whether the question was answered. A paid model may still bill it.";
const alerts = (view) => elements(view.tree).filter((e) => e.props.role === 'alert').map(words);
const panel = (checkCurrent = async () => ({ model: local })) =>
  mount(BtwPanel, {
    sessionId: 's1', question: 'q', onAsked() {}, models: [], current: local, checkCurrent,
    privacyClass: 'local_only', onClose() {}, onAddToChat() {},
  });
const gone = () => Promise.reject(new TypeError('gone'));
const history = () => json(200, { items: [], shown_limit: 20 });

for (const [how, pressStop] of [['alone', false], ["together with the Stop's", true]]) {
  test(`a question whose connection is lost ${how} is not said to be unanswered`, async () => {
    const asked = held();
    globalThis.fetch = async (url) => {
      if (url.startsWith('/api/btw/history/')) return history();
      if (url === '/api/btw/ask') return asked.promise;
      return gone();
    };
    const view = panel();
    await view.settle();
    if (pressStop) {
      button(view.tree, 'Stop').props.onClick({ detail: 1 });
      await view.settle();
    }
    asked.give(gone());
    await view.settle();
    assert.deepEqual(alerts(view), [UNKNOWN]);
    view.unmount();
  });
}

test('a question that never left is said to be unanswered', async () => {
  globalThis.fetch = async () => history();
  const view = panel(gone);
  await view.settle();
  assert.deepEqual(alerts(view), ['Could not reach the gateway. The question was not answered.']);
  view.unmount();
});

test("a refusal by the gateway keeps the gateway's sentence", async () => {
  globalThis.fetch = async (url) => (url === '/api/btw/ask' ? json(403, { error: 'Not allowed here.' }) : history());
  const view = panel();
  await view.settle();
  assert.deepEqual(alerts(view), ['Not allowed here.']);
  view.unmount();
});