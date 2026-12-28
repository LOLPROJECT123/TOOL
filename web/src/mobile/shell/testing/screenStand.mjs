// Runs a real screen in Node: a stand-in for the hooks of React it calls, and
// JSX turned into plain objects that a test can walk and press.
//
// Not imitated: the DOM, child components (they stay as named elements and are
// not run), batching, strict mode and layout effects. So this shows what a
// screen decides and passes on, not what is drawn.

import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { fileURLToPath } from 'node:url';
// The transformer Vite builds the app with.
import { transformSync } from 'rolldown/utils';

const url = (code) => `data:text/javascript,${encodeURIComponent(code)}`;
const STUBS = {
  react: 'export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = globalThis.standInReact; export default globalThis.standInReact;',
  'react-dom': 'export const flushSync = (f) => f();',
  'react/jsx-runtime':
    'export const Fragment = "fragment"; export const jsx = (type, props) => ({ type, props }); export const jsxs = jsx;',
};

registerHooks({
  resolve(specifier, context, next) {
    if (specifier in STUBS) return { url: url(STUBS[specifier]), shortCircuit: true };
    if (specifier.endsWith('.css')) return { url: url(''), shortCircuit: true };
    if (specifier.endsWith('/MarkdownRenderer')) {
      return { url: url('export const MarkdownRenderer = () => null;'), shortCircuit: true };
    }
    if (specifier.endsWith('/Sheet')) return { url: url('export const Sheet = () => null;'), shortCircuit: true };
    try {
      return next(specifier, context);
    } catch (e) {
      // The app leaves `.ts` and `.tsx` off.
      if (!specifier.startsWith('.')) throw e;
      try {
        return next(`${specifier}.ts`, context);
      } catch {
        return next(`${specifier}.tsx`, context);
      }
    }
  },
  load(address, context, next) {
    if (!address.endsWith('.tsx')) return next(address, context);
    const file = fileURLToPath(address);
    const { code, errors } = transformSync(file, readFileSync(file, 'utf8'), { jsx: { runtime: 'automatic' } });
    if (errors.length) throw new Error(errors[0].message);
    return { format: 'module', source: code, shortCircuit: true };
  },
});

let slots = [];
let at = 0;
let dirty = false;
let effects = [];
const changed = (a, b) => !a || !b || a.length !== b.length || a.some((v, i) => !Object.is(v, b[i]));
const slot = (make) => {
  const i = at++;
  if (!(i in slots)) slots[i] = make();
  return slots[i];
};
const memo = (make, deps) => {
  const kept = slot(() => ({}));
  if (changed(kept.deps, deps)) Object.assign(kept, { value: make(), deps });
  return kept.value;
};
const useEffect = (fn, deps) => {
  const kept = slot(() => ({}));
  if (deps === undefined || changed(kept.deps, deps)) effects.push({ kept, fn, deps });
};
globalThis.standInReact = {
  useState(first) {
    const s = slot(() => {
      const made = { value: typeof first === 'function' ? first() : first };
      made.set = (value) => {
        const is = typeof value === 'function' ? value(made.value) : value;
        if (Object.is(is, made.value)) return;
        made.value = is;
        dirty = true;
      };
      return made;
    });
    return [s.value, s.set];
  },
  useRef: (first) => slot(() => ({ current: first })),
  useMemo: memo,
  useCallback: (fn, deps) => memo(() => fn, deps),
  useId: () => slot(() => `id-${at}`),
  useEffect,
  useSyncExternalStore(subscribe, get) {
    useEffect(() => subscribe(() => (dirty = true)), [subscribe]);
    return get();
  },
};

const nothing = () => {};
globalThis.document = { visibilityState: 'visible', addEventListener: nothing, removeEventListener: nothing };
globalThis.window = {
  setTimeout: (...a) => setTimeout(...a),
  clearTimeout: (t) => clearTimeout(t),
  addEventListener: nothing,
  removeEventListener: nothing,
};
globalThis.localStorage = { getItem: () => null, setItem: nothing, removeItem: nothing };

/** Renders the screen again and again, as long as it changes its own state. */
export function mount(Screen, props = {}) {
  // Each screen keeps its own hooks, so two can be on the stand at once.
  const mine = [];
  const view = { tree: null };
  const render = () => {
    slots = mine;
    dirty = false;
    at = 0;
    effects = [];
    view.tree = Screen(props);
    for (const { kept, fn, deps } of effects) {
      if (typeof kept.leave === 'function') kept.leave();
      kept.deps = deps;
      kept.leave = fn();
    }
  };
  /** Lets the answers arrive and renders what follows. */
  view.settle = async () => {
    for (let i = 0; i < 40; i++) {
      if (dirty) render();
      await new Promise((r) => setImmediate(r));
    }
    if (dirty) render();
    return view.tree;
  };
  /** Renders again, for a test that changed `props`. */
  view.rerender = render;
  view.unmount = () => mine.forEach((s) => typeof s?.leave === 'function' && s.leave());
  render();
  return view;
}

/** Every element in a tree, outermost first. */
export function elements(node, found = []) {
  if (Array.isArray(node)) node.forEach((child) => elements(child, found));
  else if (node?.props) {
    found.push(node);
    elements(node.props.children, found);
  }
  return found;
}

/** The words in a tree. */
export function words(node) {
  if (Array.isArray(node)) return node.map(words).join('');
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  return node?.props ? words(node.props.children) : '';
}

export function find(tree, matches) {
  const found = elements(tree).find(matches);
  if (!found) throw new Error(`not on the screen: ${matches}\n${words(tree)}`);
  return found;
}

export const button = (tree, label) => find(tree, (e) => e.type === 'button' && words(e).trim() === label);

/**
 * A gateway: `routes` maps "GET /api/x" to a function of the call's number (from
 * 0), which gives the body, or `answer(status, body)`, or a promise of either.
 */
export const answer = (status, body) => ({ status, body, answer: true });

export function gateway(routes) {
  const counts = {};
  globalThis.fetch = async (input, init) => {
    const route = `${init?.method ?? 'GET'} ${input}`;
    if (!routes[route]) throw new Error(`no stand-in for ${route}`);
    const n = (counts[route] = (counts[route] ?? -1) + 1);
    const given = await routes[route](n);
    const { status, body } = given?.answer ? given : { status: 200, body: given };
    return new Response(JSON.stringify(body), { status });
  };
}

/** An answer the test gives when it wants to. */
export function held() {
  let give;
  const promise = new Promise((resolve) => (give = resolve));
  return { promise, give };
}
