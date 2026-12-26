// The focus trap's Escape, run against stand-ins for React and the page.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import '../mobile/shell/testing/screenStand.mjs';

const effects = [];
globalThis.trapReact = { useRef: (current) => ({ current }), useEffect: (run) => effects.push(run) };
const react = `export const { useRef, useEffect } = globalThis.trapReact;
export const createContext = () => ({}); export const createElement = () => null; export const useCallback = (f) => f;
export const useContext = () => null; export const useMemo = (f) => f(); export const useState = (v) => [v, () => {}];`;
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === 'react' ? { url: `data:text/javascript,${encodeURIComponent(react)}`, shortCircuit: true } : next(specifier, context),
});

const { useFocusTrap } = await import('./a11y.tsx');

test('Escape closes, but not while text is being composed', () => {
  const listeners = [];
  globalThis.HTMLElement ??= class {};
  const was = globalThis.document;
  globalThis.document = {
    activeElement: null,
    addEventListener: (type, listener) => listeners.push(listener),
    removeEventListener: () => {},
  };
  try {
    let closed = 0;
    const container = { contains: () => true, hasAttribute: () => true, getAttribute: () => null };
    effects.length = 0;
    useFocusTrap({ current: container }, true, () => { closed += 1; });
    effects.forEach((run) => run());
    const escape = (more) => listeners.at(-1)({ key: 'Escape', preventDefault() {}, stopPropagation() {}, ...more });
    escape({ isComposing: true });
    escape({ isComposing: false, keyCode: 229 });
    assert.equal(closed, 0);
    escape({ isComposing: false, keyCode: 27 });
    assert.equal(closed, 1);
  } finally {
    globalThis.document = was;
  }
});
