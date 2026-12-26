// What the whole page says about a hardware scan that did or did not come in.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { elements, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The page asks React for more than the stand-in gives a single screen.
const react = `const r = globalThis.standInReact; export default r;
  export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r;
  export const useLayoutEffect = () => {}; export const memo = (c) => c; export const forwardRef = (c) => c;
  export const lazy = (c) => c; export const Suspense = 'suspense'; export const Fragment = 'fragment';
  export const createContext = () => ({}); export const useContext = () => ({});
  export const createElement = (type, props, ...children) => ({ type, props: { ...props, children } });`;
registerHooks({
  resolve: (s, context, next) =>
    s === 'react' ? { url: `data:text/javascript,${encodeURIComponent(react)}`, shortCircuit: true } : next(s, context),
});
const { default: App } = await import('../App.tsx');
const { HardwareFacts } = await import('./HardwareFacts.tsx');
const { detectedModels } = await import('../mobile/home/models.ts');

document.documentElement = { setAttribute() {}, style: {}, classList: { add() {}, remove() {}, toggle() {} } };
Object.assign(window, {
  innerWidth: 1200,
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
  setInterval: () => 0,
  clearInterval() {},
  location: { search: '', hash: '', origin: 'http://127.0.0.1' },
});

const field = (value) => ({ value, source: 'x', confidence: 'high', timestamp: '' });
const scan = {
  probe_duration_ms: 5,
  os: field({ family: 'linux', name: 'An OS', arch: 'x86_64', kernel: '1', topology_note: '' }),
  cpu: field({ brand: 'A processor', physical_cores: 4, logical_cores: 8, simd_features: [] }),
  memory: field({ total_gb: 16, available_gb: 8, usable_for_models_gb: 9 }),
  gpus: field([]),
  storage: field({ disk_kind: 'SSD', free_gb: 100, total_gb: 200, warning: null }),
  local_models: [],
  runtimes: [],
  api_providers: [],
  never_auto_changed: [],
  recommendations: { usable_compute_gb: 9 },
};

const json = (body, status = 200) => new Response(JSON.stringify(body), { status });

/** The page on a gateway where only the named routes answer. */
async function page(routes) {
  globalThis.fetch = async (input, init) => {
    const route = routes[`${init?.method ?? 'GET'} ${input}`];
    return route ? route() : json({}, 404);
  };
  const view = mount(App);
  await view.settle();
  const press = async (matches) => {
    elements(view.tree).find(matches).props.onClick();
    await view.settle();
  };
  const hardware = async () => {
    await press((e) => e.props.id === 'nav-discovery');
    return elements(view.tree).find((e) => e.type === HardwareFacts).props;
  };
  return { view, press, hardware };
}

test('a first scan that did not come in is a failed scan', async () => {
  for (const answer of [() => json({}, 500), () => Promise.reject(new Error('off'))]) {
    const { view, hardware } = await page({ 'GET /api/discovery': answer });
    assert.equal((await hardware()).failed, true);
    view.unmount();
  }
});

test('something else failing to load does not make the scan a failed one', async () => {
  const { view, hardware } = await page({
    'GET /api/discovery': () => json(scan),
    'GET /api/sessions': () => new Response('not json'),
  });
  const shown = await hardware();
  assert.equal(shown.failed, false);
  assert.equal(shown.discovery.os.value.name, 'An OS');
  view.unmount();
});

test('a rescan that did not work is a failed scan', async () => {
  for (const answer of [() => json({}, 500), () => Promise.reject(new Error('off'))]) {
    const { view, press, hardware } = await page({
      'GET /api/discovery': () => json(scan),
      'POST /api/discovery/rescan': answer,
    });
    assert.equal((await hardware()).failed, false);
    await press((e) => e.props.id === 'rescan-btn');
    assert.equal((await hardware()).failed, true);
    view.unmount();
  }
});

test('the providers view stops saying it is scanning once the scan failed', async () => {
  const { view, press } = await page({ 'GET /api/discovery': () => json({}, 500) });
  await press((e) => e.props.id === 'nav-providers');
  assert.match(words(view.tree), /the scan failed/);
  assert.doesNotMatch(words(view.tree), /scanning…/);
  view.unmount();
});

test('a model name carries the quantization only where it is known', async () => {
  const model = (name, quant) => ({ id: name, name, source_runtime: 'ollama', quant, size_gb: null, path_or_ref: name });
  const local_models = [model('first', 'unknown'), model('second', 'Q8_0')];
  const wanted = ['first (ollama)', 'second (ollama, Q8_0)'];
  assert.deepEqual(detectedModels({ ...scan, local_models }).map((m) => m.label), wanted);
  const { view } = await page({ 'GET /api/discovery': () => json({ ...scan, local_models }) });
  const offered = elements(view.tree).filter((e) => e.type === 'option').map(words);
  for (const label of wanted) assert.ok(offered.includes(label), `${label} in ${offered}`);
  assert.doesNotMatch(words(view.tree), /unknown\)/);
  view.unmount();
});
