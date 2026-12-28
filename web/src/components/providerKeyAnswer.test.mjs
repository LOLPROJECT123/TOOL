// What the page says after a provider key was saved or removed.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { button, find, mount, words } from '../mobile/shell/testing/screenStand.mjs';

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

const REFUSED = "The key could not be removed from this computer's key store. It is still saved there.";
const json = (body, status = 200) => new Response(JSON.stringify(body), { status });

/** Presses "Save key" with `typed` in the box, against a gateway that answers `answered`. */
async function press(typed, answered) {
  const seen = { rescans: 0 };
  const real = globalThis.fetch;
  globalThis.fetch = async (input) => {
    const path = new URL(String(input), 'http://g').pathname;
    if (path === '/api/providers/key') return answered();
    if (path === '/api/discovery/rescan') seen.rescans += 1;
    return json({}, 404);
  };
  const view = mount(App);
  await view.settle();
  find(view.tree, (e) => e.props.id === 'nav-providers').props.onClick();
  const box = async () => find(await view.settle(), (e) => e.type === 'input' && e.props.type === 'password');
  (await box()).props.onChange({ target: { value: typed } });
  button(await view.settle(), 'Save key').props.onClick();
  const left = (await box()).props.value;
  const text = words(view.tree);
  view.unmount();
  globalThis.fetch = real;
  return { text, left, rescans: seen.rescans };
}

describe('removing a key', () => {
  it('is said once the gateway says it was done', async () => {
    const { text } = await press('', () => json({ ok: true, kept: false }));
    assert.match(text, /Removed the openrouter key\./);
  });

  it('that the key store refused says why, not that it was removed', async () => {
    const { text } = await press('', () => json({ error: REFUSED }, 500));
    assert.ok(text.includes(REFUSED), text);
    assert.doesNotMatch(text, /Removed the|Could not confirm/);
  });

  it('with no answer that can be read is not confirmed', async () => {
    for (const answered of [
      () => Promise.reject(new TypeError('lost')),
      () => new Response('<html>', { status: 200 }),
      () => json({}, 200),
      () => json({}, 502),
      () => json({ ok: true }, 500),
    ]) {
      const { text, rescans } = await press('', answered);
      assert.match(text, /Could not confirm that the openrouter key was removed\. Check the list before you try again\./);
      assert.doesNotMatch(text, /Removed the/);
      assert.equal(rescans, 1, 'the list is read again');
    }
  });
});

describe('saving a key', () => {
  it('with a lost answer is not confirmed, and the typed key stays', async () => {
    const { text, left } = await press('made-up-key', () => Promise.reject(new TypeError('lost')));
    assert.match(text, /Could not confirm that the openrouter key was saved\./);
    assert.doesNotMatch(text, /Saved the/);
    assert.equal(left, 'made-up-key');
  });

  it('that was done says where it went and empties the box', async () => {
    const { text, left } = await press('made-up-key', () => json({ ok: true, kept: true }));
    assert.match(text, /Saved the openrouter key in your system's key store\./);
    assert.equal(left, '');
  });
});
