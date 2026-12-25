// A side question whose connection is lost, on the real panel.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { elements, mount, words } from '../../mobile/shell/testing/screenStand.mjs';

// The panel also imports React itself, which the stand-in does not give.
const react = 'export default {}; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = globalThis.standInReact;';
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === 'react' ? { url: `data:text/javascript,${encodeURIComponent(react)}`, shortCircuit: true } : next(specifier, context),
});

const { SideQuestionPanel } = await import('./SideQuestionPanel.tsx');

const json = (status, body) => new Response(JSON.stringify(body), { status });
const local = { provider: 'ollama', model_id: 'qwen3', label: 'Qwen', residency: 'Local' };
const history = () => json(200, { items: [], shown_limit: 20 });
const gone = () => Promise.reject(new TypeError('gone'));

/** Opens the panel as "/btw q" does, and gives back what it says went wrong. */
async function askedWith(ask, checkCurrent = async () => ({ model: local })) {
  globalThis.fetch = async (url) => (url === '/api/btw/ask' ? ask() : history());
  const view = mount(SideQuestionPanel, {
    sessionId: 's1', initialQuestion: 'q', models: [], current: local, checkCurrent,
    privacyClass: 'local_only', onClose() {}, onPromoteToMain() {},
  });
  // The panel asks on a timer.
  await new Promise((done) => setTimeout(done, 5));
  await view.settle();
  const said = elements(view.tree).filter((e) => e.props.className === 'qs-error').map(words);
  view.unmount();
  return said;
}

test('a question whose connection is lost is not said to be unanswered', async () => {
  assert.deepEqual(await askedWith(gone), [
    "Could not reach the gateway, so TOOL can't tell whether the question was answered. A paid model may still bill it.",
  ]);
});

test('a question that never left is said to be unanswered', async () => {
  assert.deepEqual(await askedWith(gone, gone), ["Can't reach Harness. The question was not answered."]);
});

test('a refusal by the gateway keeps its own sentence', async () => {
  assert.deepEqual(await askedWith(() => json(403, { error: 'Not allowed here.' })), ['This device may not do this.']);
});
