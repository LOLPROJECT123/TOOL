// What the page says of saved provider keys, and the owner's check for them.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { button, elements, find, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The full layout also uses a layout effect and a focus trap, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === '../i18n/a11y') return { url: 'data:text/javascript,export const useFocusTrap = () => {};', shortCircuit: true };
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
const nothing = () => {};
Object.assign(globalThis.document, { documentElement: { setAttribute: nothing }, querySelector: () => null, getElementById: () => null });
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerWidth: 1200, alert: nothing });

const { default: App } = await import('../App.tsx');
const { SavedKeysCheck } = await import('./SavedKeysCheck.tsx');
const { ModelPicker } = await import('./ModelPicker.tsx');
const { keyWords, useSavedKeys } = await import('./savedKeys.ts');

const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
const provider = (id, name, auth_source, configured = false) => ({ provider: id, display_name: name, configured, auth_source, residency_label: '' });
const unread = [provider('openai', 'OpenAI', 'not_checked'), provider('gemini', 'Google Gemini', 'not_checked')];
const field = (value) => ({ value, source: 't', confidence: 'high', timestamp: 't' });
const discovery = (api_providers) => ({
  detected_at: 't',
  probe_duration_ms: 0,
  os: field({ family: 'linux', name: 'l', version: '1', kernel: '1', arch: 'x86_64', is_wsl2: false, topology_note: '' }),
  cpu: field({ brand: 'c', physical_cores: 4, logical_cores: 8, simd_features: [], recommended_decode_threads: 4, recommended_prefill_threads: 8 }),
  memory: field({ total_gb: 16, available_gb: 8, swap_total_gb: 0, swap_used_gb: 0, unified_memory: false, usable_for_models_gb: 8 }),
  gpus: field([]),
  storage: field({ model_dir: 'm', free_gb: 100, total_gb: 200, disk_kind: 'SSD', est_read_gbps: 3, warning: null }),
  runtimes: [],
  local_models: [],
  api_providers,
  recommendations: { default_profile: 'Balanced', selected_backend: 'CPU', usable_compute_gb: 8, est_memory_bandwidth_gbps: 50, picks: [], profiles: [], summary_plain_language: '' },
  never_auto_changed: [],
});

/** A gateway that lists `before`, then `after`, and answers the check with `answered`. */
function stand(t, { before = unread, answered = () => json({}, 404), after = before } = {}) {
  const seen = { checks: 0, rescans: 0, lists: 0 };
  const real = globalThis.fetch;
  globalThis.fetch = async (input, init) => {
    const path = new URL(String(input), 'http://g').pathname;
    if (path === '/api/discovery') return json(discovery(before));
    if (path === '/api/discovery/rescan') {
      seen.rescans += 1;
      return json(discovery(after));
    }
    if (path === '/api/providers/saved-keys/check') {
      assert.equal(init?.method, 'POST');
      seen.checks += 1;
      return answered();
    }
    if (path === '/api/model-picker') seen.lists += 1;
    return json({}, 404);
  };
  t.after(() => {
    globalThis.fetch = real;
  });
  return seen;
}

async function open(t, Screen, props) {
  const view = mount(Screen, props);
  t.after(() => view.unmount());
  await view.settle();
  return view;
}

async function tab(view, name) {
  find(view.tree, (e) => e.props.id === `nav-${name}`).props.onClick();
  return view.settle();
}

/** The button and its words, as the two lists of providers show them. */
const checkOnly = (providers, after = nothing) =>
  function Stand() {
    return SavedKeysCheck({ providers, keys: useSavedKeys(after) });
  };

async function press(t, answered, providers = unread) {
  const ended = { count: 0 };
  stand(t, { answered });
  const view = await open(t, checkOnly(providers, () => (ended.count += 1)));
  button(view.tree, 'Check for saved keys').props.onClick();
  const tree = await view.settle();
  return { tree, text: words(tree), ended };
}

describe('a key not looked for yet', () => {
  it('has the button, and says that the system may ask', async (t) => {
    const seen = stand(t);
    const view = await open(t, checkOnly(unread));
    button(view.tree, 'Check for saved keys');
    assert.match(words(view.tree), /Your system may ask for a password\./);
    assert.equal(seen.checks, 0, 'nothing is checked by itself');
  });

  it('is said so in the list', async (t) => {
    stand(t);
    const view = await open(t, App);
    const text = words(await tab(view, 'providers'));
    assert.match(text, /OpenAINot checked yet/);
    assert.doesNotMatch(text, /Not configured|No saved key found/);
    find(view.tree, (e) => e.type === SavedKeysCheck);
  });

  it('a check says what was found and what was not checked', async (t) => {
    const { text } = await press(t, () => json({ found: ['openai'], not_found: ['gemini'], not_checked: ['ollama_cloud'] }));
    assert.match(text, /Found saved keys: OpenAI\./);
    assert.match(text, /Not checked: Ollama Cloud\. You can check again\./);
  });

  it('the button stays after a check, to check again', async (t) => {
    const seen = stand(t, { answered: () => json({ found: [], not_found: ['openai', 'gemini'], not_checked: [] }) });
    const providers = [...unread];
    const view = await open(t, checkOnly(providers));
    button(view.tree, 'Check for saved keys').props.onClick();
    await view.settle();
    // Read again, nothing is left unchecked.
    providers.splice(0, providers.length, provider('openai', 'OpenAI', 'not_configured'));
    view.rerender();
    button(view.tree, 'Check again').props.onClick();
    await view.settle();
    assert.equal(seen.checks, 2);
  });

  it('a check that found none says so', async (t) => {
    const { text } = await press(t, () => json({ found: [], not_found: ['openai', 'gemini'], not_checked: [] }));
    assert.match(text, /Checked\. No saved key found\./);
  });

  it('with no answer that can be read is not confirmed', async (t) => {
    for (const answered of [
      () => Promise.reject(new TypeError('lost')),
      () => new Response('<html>', { status: 200 }),
      () => json({}, 200),
      () => json({ found: [], not_found: [], not_checked: [] }, 500),
    ]) {
      const { text, ended } = await press(t, answered);
      assert.match(text, /Could not confirm which keys are saved\./);
      assert.doesNotMatch(text, /No saved key found|Found saved keys/);
      assert.equal(ended.count, 1, 'what may have changed is read again');
    }
  });

  it('after a check the list and the model picker are read again', async (t) => {
    const after = [provider('openai', 'OpenAI', 'keychain_store', true), provider('gemini', 'Google Gemini', 'not_configured')];
    const answered = () => json({ found: ['openai'], not_found: ['gemini'], not_checked: [] });
    const seen = stand(t, { answered, after });
    const view = await open(t, App);
    const picker = () => elements(view.tree).find((e) => e.type === ModelPicker);
    await tab(view, 'discovery');
    const before = picker().props.reread;
    const check = find(view.tree, (e) => e.type === SavedKeysCheck);
    await check.props.keys.check(check.props.providers);
    await view.settle();
    assert.equal(seen.rescans, 1, 'the list is read again');
    assert.notEqual(picker().props.reread, before, 'the picker is told');
    const text = words(await tab(view, 'providers'));
    assert.match(text, /OpenAIKey saved/);
    assert.match(text, /Google GeminiNo saved key found/);
  });

  it('the picker asks for its list again when told to', async (t) => {
    const seen = stand(t);
    const props = { sessionId: 'a', privacyClass: 'local_only', reread: 0 };
    const view = await open(t, ModelPicker, props);
    const asked = seen.lists;
    props.reread = 1;
    view.rerender();
    await view.settle();
    assert.equal(seen.lists, asked + 1);
  });
});

describe('the words for a key', () => {
  it('say where it is', () => {
    const say = (source, configured, missing = []) => keyWords(provider('openai', 'OpenAI', source, configured), missing);
    assert.equal(say('keychain_store', true), 'Key saved');
    assert.equal(say('memory', true), 'Key in memory only, gone after a restart');
    assert.equal(say('env_var', true), 'Key from environment');
    assert.equal(say('not_checked', false), 'Not checked yet');
    assert.equal(say('not_configured', false, ['openai']), 'No saved key found');
  });

  it('a key listed since the check was answered is never said to be missing', () => {
    for (const source of ['keychain_store', 'memory', 'env_var']) {
      assert.notEqual(keyWords(provider('openai', 'OpenAI', source, true), ['openai']), 'No saved key found', source);
    }
  });

  it('stay as they were for a gateway without the new words', async (t) => {
    stand(t, { before: [provider('openai', 'OpenAI', 'keychain_store', true), provider('gemini', 'Google Gemini', 'not_configured')] });
    const view = await open(t, App);
    const text = words(await tab(view, 'providers'));
    assert.match(text, /OpenAIKey saved/);
    assert.match(text, /Google GeminiNot configured/);
    assert.doesNotMatch(text, /No saved key found|Not checked/);
    const check = find(view.tree, (e) => e.type === SavedKeysCheck);
    const alone = await open(t, checkOnly(check.props.providers));
    assert.doesNotMatch(words(alone.tree), /Check for saved keys|password/);
  });
});
