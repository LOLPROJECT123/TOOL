// What the page holds is emptied when the owner is signed out or signs in.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

// authFetch.ts imports without an extension, as the page does.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !/\.[a-z]+$/i.test(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(fileURLToPath(candidate))) return nextResolve(candidate.href, context);
    }
    return nextResolve(specifier, context);
  },
});

const storage = () => {
  const kept = new Map();
  return {
    getItem: (key) => kept.get(key) ?? null,
    setItem: (key, value) => kept.set(key, value),
    removeItem: (key) => kept.delete(key),
  };
};

const listeners = {};
let status = 200;
globalThis.localStorage = storage();
globalThis.sessionStorage = storage();
globalThis.history = { replaceState() {} };
globalThis.document = {
  getElementById: () => null,
  createElement: () => ({ setAttribute() {}, style: {} }),
  body: { prepend() {} },
};
const reloads = [];
globalThis.window = {
  // What is stored at the moment of a reload is what the fresh page finds.
  location: { hash: '', origin: 'http://page', pathname: '/', search: '', reload: () => reloads.push(localStorage.getItem('harness-owner-session')) },
  addEventListener: (name, listener) => (listeners[name] = listener),
  fetch: async (url) => {
    if (!String(url).includes('pair')) calls.push(String(url));
    return new Response(JSON.stringify({ token: 'new-session' }), { status: String(url).includes('pair') ? 200 : status });
  },
};
const calls = [];

localStorage.setItem('harness-owner-session', 'first-session');
const { onPaired, onSignOut } = await import('./mobile/shell/reach.ts');
let emptied = 0;
let pairings = 0;
onSignOut(() => (emptied += 1));
onPaired(() => (pairings += 1));
await import('./authFetch.ts');

test('the first 401 of a session empties the page, later ones do not', async () => {
  await window.fetch('/api/x');
  assert.equal(emptied, 0);
  status = 401;
  await Promise.all([window.fetch('/api/x'), window.fetch('/api/y')]);
  assert.equal(emptied, 1);
  await window.fetch('/api/x');
  assert.equal(emptied, 1);
  assert.equal(pairings, 0, 'a sign-out is not a new pairing');
});

test('a new pairing empties the page', async () => {
  const before = emptied;
  window.location.hash = '#pair=abc';
  listeners.hashchange();
  status = 200;
  // Asked while the pairing runs, as by a create that was waiting.
  let answered = false;
  const sent = calls.length;
  void window.fetch('/api/sessions', { method: 'POST' }).then(() => (answered = true));
  await new Promise((r) => setTimeout(r, 50));
  assert.equal(emptied, before + 1);
  assert.equal(pairings, 1);
  // This page had used a token: it starts afresh, with the new one stored.
  assert.deepEqual(reloads, ['new-session']);
  // Nothing of the old page goes out with the new token.
  assert.deepEqual([answered, calls.slice(sent)], [false, []]);
});
