// Runs the real `useChat` in Node. A stand-in for the hooks of React that it
// calls, and for the components it takes its helpers from.
//
// Needs Node 22.15 or later (`module.registerHooks`).
//
// Not imitated: rendering anything, batching and the order React runs things
// in, strict mode's double effects, layout effects, other hooks, timing of
// real browser events, and the model picker, queue and slash commands (they
// do nothing here, except that submit sends the draft). So this shows what the hook decides, not what is drawn.

import { registerHooks } from 'node:module';

const STUBS = {
  '/ModelPicker': `
    export const UNAVAILABLE_MESSAGE = 'unavailable';
    export const resolveSelection = (options, want, gone) => {
      const key = (m) => m.provider + ':' + m.model_id;
      const listed = options.some((m) => key(m) === key(want));
      const missing = !listed && (!want.fromPicker || gone === key(want));
      return { model: { label: 'm', ...want }, problem: missing ? 'unavailable' : null, listed };
    };
    export const useTypingLoads = () => false;`,
  '/EngineHostPanel': `
    export const HOSTED_STOPPED_MESSAGE = 'stopped';
    export const hostedModelEntries = () => [];
    export const modelKey = (m) => m.provider + ':' + m.model_id;
    export const useHostedModel = () => null;`,
  '/ChatQueue': `export const useChatQueue = (o) => ((globalThis.standInQueueSent = o.onSent), { add: async (...a) => (globalThis.standInQueued.push(a), null), show() {}, panel: null });`,
  '/CommandMenu': `export const useSlashCommands = (o) => ({ submit: async () => { await globalThis.standInParsing; o.send(); } });`,
};
const url = (code) => `data:text/javascript,${encodeURIComponent(code)}`;

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === 'react') return { url: url('export const { useState, useRef, useEffect, useCallback, useMemo } = globalThis.standInReact;'), shortCircuit: true };
    const stub = Object.keys(STUBS).find((end) => specifier.endsWith(end));
    if (stub) return { url: url(STUBS[stub]), shortCircuit: true };
    try {
      return next(specifier, context);
    } catch (e) {
      // The app leaves `.ts` off.
      if (!specifier.startsWith('.')) throw e;
      return next(`${specifier}.ts`, context);
    }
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
globalThis.standInReact = {
  useState(first) {
    const s = slot(() => {
      const made = { value: typeof first === 'function' ? first() : first };
      made.set = (next) => {
        const value = typeof next === 'function' ? next(made.value) : next;
        if (Object.is(value, made.value)) return;
        made.value = value;
        dirty = true;
      };
      return made;
    });
    return [s.value, s.set];
  },
  useRef: (first) => slot(() => ({ current: first })),
  useMemo: memo,
  useCallback: (fn, deps) => memo(() => fn, deps),
  useEffect(fn, deps) {
    const kept = slot(() => ({}));
    if (deps === undefined || changed(kept.deps, deps)) effects.push({ kept, fn, deps });
  },
};

/** What was put in the stand-in queue. */
globalThis.standInQueued = [];

const nothing = () => {};
globalThis.document = { visibilityState: 'visible', addEventListener: nothing, removeEventListener: nothing };
globalThis.window = {
  setTimeout: (...a) => setTimeout(...a),
  clearTimeout: (t) => clearTimeout(t),
  addEventListener: nothing,
  removeEventListener: nothing,
};

/** Calls the hook again and again, as long as it changes its own state. */
export function mount(hook) {
  slots = [];
  const view = { now: null };
  const render = () => {
    dirty = false;
    at = 0;
    effects = [];
    view.now = hook();
    for (const { kept, fn, deps } of effects) {
      if (typeof kept.leave === 'function') kept.leave();
      kept.deps = deps;
      kept.leave = fn();
    }
  };
  /** Lets the answers arrive and shows what the hook says then. */
  view.settle = async () => {
    // Counted turns, not a length of time, so that a slow computer only takes
    // longer. Every tenth waits for timers; all of them doing so would take
    // about 15 ms each on Windows.
    for (let i = 0; i < 40; i++) {
      if (dirty) render();
      await new Promise((r) => (i % 10 === 9 ? setTimeout(r, 1) : setImmediate(r)));
    }
    if (dirty) render();
    return view.now;
  };
  view.unmount = () => slots.forEach((s) => typeof s?.leave === 'function' && s.leave());
  render();
  return view;
}
