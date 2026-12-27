// Real screens, shown again after a switch was turned elsewhere, with a stand-in
// gateway whose reads can be held back.
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// Some components also import React itself, which the stand-in does not give.
const react = 'export default globalThis.standInReact; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = globalThis.standInReact;';
const trap = 'export const useFocusTrap = () => {};';
registerHooks({
  resolve: (specifier, context, next) => {
    const stand = specifier === 'react' ? react : specifier === '../i18n/a11y' ? trap : null;
    return stand ? { url: `data:text/javascript,${encodeURIComponent(stand)}`, shortCircuit: true } : next(specifier, context);
  },
});

const { StrategistRunCard } = await import('./StrategistRunCard.tsx');
const { AgentHubView } = await import('./AgentHubView.tsx');
const { ModelDownloadsPanel } = await import('./ModelDownloadsPanel.tsx');
const { FirstLaunchFlow } = await import('./onboarding/FirstLaunchFlow.tsx');
const { default: VoiceScreen } = await import('../mobile/voice/VoiceScreen.tsx');
const { default: OsScreen } = await import('../mobile/os/OsIntegrationScreen.tsx');
const { default: SettingsScreen } = await import('../mobile/settings/SettingsScreen.tsx');

const LOCK = '/api/settings/local-only';
const UNKNOWN = 'Unknown — treating as on';

let listeners = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && listeners.push(run);
const shownAgain = () => listeners.forEach((run) => run());
const opened = [];
test.afterEach(() => {
  opened.splice(0).forEach((view) => view.unmount());
  listeners = [];
});

/**
 * The switches stand as `on` says. `routes` answers other paths; any other read
 * gets an empty answer. While `slow` is set, reads of the switches wait for it.
 */
function gateway(routes = {}) {
  const g = { on: false, slow: null, asked: [] };
  g.switches = () => ({ enabled: g.on, airplane: g.on, source: g.on ? 'airplane' : null });
  g.count = (path) => g.asked.filter((a) => a.url === path).length;
  globalThis.fetch = async (url, init) => {
    g.asked.push({ url, body: init?.body ? JSON.parse(init.body) : undefined });
    if (url === LOCK && g.slow) await g.slow.promise;
    const made = url === LOCK ? g.switches() : routes[url] ? await routes[url](init) : {};
    return new Response(JSON.stringify(made));
  };
  return g;
}
const show = async (Screen, props) => {
  const view = mount(Screen, props);
  opened.push(view);
  await view.settle();
  return view;
};
/** Turns the switches on elsewhere and shows the screen again with the read held. */
const awayAndBack = async (g, view) => {
  g.on = true;
  g.slow = held();
  shownAgain();
  await view.settle();
};
const answerNow = async (g, view) => {
  g.slow.give();
  g.slow = null;
  await view.settle();
};

test('loading is shown as unknown on the voice screen and in the first-run checks', async () => {
  const g = gateway();
  g.slow = held();
  const voice = await show(VoiceScreen, {});
  assert.match(words(voice.tree), new RegExp(`Local Only lock: ${UNKNOWN}`));
  const first = await show(FirstLaunchFlow, { forceOpen: true });
  assert.match(words(first.tree), new RegExp(UNKNOWN));
  g.slow.give();
});

test('the voice screen does not keep the old lock words', async () => {
  const g = gateway();
  const view = await show(VoiceScreen, {});
  assert.match(words(view.tree), /Local Only lock off/);
  await awayAndBack(g, view);
  assert.match(words(view.tree), new RegExp(`Local Only lock: ${UNKNOWN}`));
  await answerNow(g, view);
  assert.match(words(view.tree), /Airplane Mode/);
});

test('the Device & OS screen does not keep the old lock words', async () => {
  const g = gateway();
  const view = await show(OsScreen, {});
  assert.match(words(view.tree), /Off \(read-only\)/);
  await awayAndBack(g, view);
  assert.match(words(view.tree), new RegExp(`Local Only lock: ${UNKNOWN}`));
  assert.doesNotMatch(words(view.tree), /Off \(read-only\)/);
  await answerNow(g, view);
  assert.match(words(view.tree), /Airplane Mode on/);
});

test('phone settings reads the switches again', async () => {
  const g = gateway();
  const view = await show(SettingsScreen, {});
  assert.match(words(view.tree), /The lock is off\./);
  await awayAndBack(g, view);
  assert.doesNotMatch(words(view.tree), /The lock is off\./);
  await answerNow(g, view);
  assert.equal(g.count(LOCK), 2);
});

test('the first-run checks are made again', async () => {
  const g = gateway();
  const view = await show(FirstLaunchFlow, { forceOpen: true });
  assert.equal(g.count(LOCK), 1);
  await awayAndBack(g, view);
  assert.equal(g.count(LOCK), 2);
  await answerNow(g, view);
});

test('the bots page reads its list of models again, and keeps a picked model from being swapped', async () => {
  const mine = { provider: 'ollama', model_id: 'Small', name: 'Small', paid: false, running: true, endpoint: 'http://127.0.0.1:11434/v1' };
  const builtin = { provider: 'local_builtin', model_id: 'qwen3-4b-local', name: 'Built-in diagnostic' };
  let slow = null;
  gateway({
    '/api/bots': () => ({ bots: [] }),
    '/api/channels': () => ({ channels: [] }),
    '/api/model-picker': async () => {
      if (slow) await slow.promise;
      return { entries: [mine, builtin], privacy_class: 'api_ok', allow_paid: false };
    },
  });
  const view = await show(AgentHubView, {});
  const press = find(view.tree, (e) => e.type === 'button' && /New Bot/.test(words(e)));
  press.props.onClick();
  await view.settle();
  const picker = () => find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Model');
  const create = () => find(view.tree, (e) => e.type === 'button' && words(e) === 'Create Bot');
  const other = elements(picker()).filter((e) => e.type === 'option').map((e) => e.props.value)[0];
  picker().props.onChange({ target: { value: other } });
  await view.settle();
  assert.equal(create().props.disabled, false);
  slow = held();
  shownAgain();
  await view.settle();
  assert.equal(create().props.disabled, true);
  assert.match(words(view.tree), /The model you picked is being checked again\./);
  // The dropdown still names the picked model.
  assert.equal(picker().props.value, other);
  const named = elements(picker()).find((e) => e.type === 'option' && e.props.value === other);
  assert.equal(words(named), 'Small');
  slow.give();
  slow = null;
  await view.settle();
  assert.equal(create().props.disabled, false);
  assert.equal(picker().props.value, other);
});

/** The bots page with New Bot open; `list` answers the read of the models. */
const newBot = async (list) => {
  gateway({ '/api/bots': () => ({ bots: [] }), '/api/channels': () => ({ channels: [] }), '/api/model-picker': list });
  const view = await show(AgentHubView, {});
  find(view.tree, (e) => e.type === 'button' && /New Bot/.test(words(e))).props.onClick();
  await view.settle();
  return view;
};
const createOff = (view) => find(view.tree, (e) => e.type === 'button' && words(e) === 'Create Bot').props.disabled;
const builtin = { provider: 'local_builtin', model_id: 'qwen3-4b-local', name: 'Built-in diagnostic' };

test('no bot is made while the first list is on its way, and one can be after it', async () => {
  const slow = held();
  const view = await newBot(async () => {
    await slow.promise;
    return { entries: [builtin], privacy_class: 'api_ok' };
  });
  assert.equal(createOff(view), true);
  assert.match(words(view.tree), /The list of models is being read\./);
  slow.give();
  await view.settle();
  assert.equal(createOff(view), false);
});

test('a bot can be made with the built-in model when the list cannot be read', async () => {
  const view = await newBot(() => {
    throw new TypeError('lost');
  });
  assert.equal(createOff(view), false);
});

test('a picked model and a list that is not ready say to open New Bot again', async () => {
  const mine = { provider: 'ollama', model_id: 'Small', name: 'Small', running: true, endpoint: 'http://127.0.0.1:11434/v1' };
  let entries = [mine, builtin];
  const view = await newBot(() => ({ entries, privacy_class: 'api_ok' }));
  const picker = find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Model');
  picker.props.onChange({ target: { value: elements(picker).find((e) => e.type === 'option').props.value } });
  await view.settle();
  entries = [mine];
  shownAgain();
  await view.settle();
  assert.equal(createOff(view), true);
  assert.match(words(view.tree), /Close this and open New Bot to try again\./);
});

test('a picked model that is gone is not replaced, and no bot is made until another is picked', async () => {
  const mine = { provider: 'ollama', model_id: 'Small', name: 'Small', running: true, endpoint: 'http://127.0.0.1:11434/v1' };
  let entries = [mine, builtin];
  const view = await newBot(() => ({ entries, privacy_class: 'api_ok' }));
  const picker = () => find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Model');
  const options = () => elements(picker()).filter((e) => e.type === 'option');
  const picked = options()[0].props.value;
  picker().props.onChange({ target: { value: picked } });
  await view.settle();
  entries = [builtin];
  shownAgain();
  await view.settle();
  assert.equal(picker().props.value, picked);
  assert.equal(words(options().find((e) => e.props.value === picked)), 'Small');
  assert.equal(createOff(view), true);
  assert.match(words(view.tree), /The model you picked is no longer offered\. Pick another one\./);
  picker().props.onChange({ target: { value: options().find((e) => e.props.value !== picked).props.value } });
  await view.settle();
  assert.equal(createOff(view), false);
  assert.doesNotMatch(words(view.tree), /no longer offered/);
});

test('the strategist asks for its list again, and an older list does not win', async () => {
  const model = (name) => ({ provider: 'ollama', model_id: name, name, paid: false, running: true, not_for_chat: null, allowed_by_privacy: true });
  const waiting = [];
  let hold = false;
  const g = gateway({
    '/api/router/strategist/run': () => ({ run: null, steps: [], session: null, limits: { max_usd: 0.5, max_steps: 8 } }),
    '/api/model-picker': async () => {
      if (!hold) return { entries: [model('First')] };
      const answer = held();
      waiting.push(answer);
      return { entries: [model(await answer.promise)] };
    },
  });
  const view = await show(StrategistRunCard, {});
  find(view.tree, (e) => e.props['aria-label'] === 'What may be used').props.onChange({ target: { value: 'api_ok' } });
  await view.settle();
  const before = g.count('/api/model-picker');
  hold = true;
  shownAgain();
  await view.settle();
  shownAgain();
  await view.settle();
  assert.equal(g.count('/api/model-picker'), before + 2);
  waiting[1].give('Newer');
  await view.settle();
  waiting[0].give('Older');
  await view.settle();
  assert.match(words(view.tree), /Newer/);
  assert.doesNotMatch(words(view.tree), /Older/);
});

test('model downloads says unknown before the first answer and after coming back', async () => {
  const g = gateway({ '/api/model-downloads': () => ({ downloads: [] }) });
  g.slow = held();
  const view = await show(ModelDownloadsPanel, {});
  const box = () => find(view.tree, (e) => e.props.id === 'model-search');
  assert.match(words(view.tree), /TOOL could not tell whether/);
  assert.equal(box().props.readOnly, true);
  await answerNow(g, view);
  assert.equal(box().props.readOnly, false);
  await awayAndBack(g, view);
  assert.equal(box().props.readOnly, true);
  assert.equal(box().props.disabled, undefined);
  await answerNow(g, view);
});
