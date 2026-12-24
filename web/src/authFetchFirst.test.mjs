// A page that never had a token is not reloaded by its pairing.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !/\.[a-z]+$/i.test(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(fileURLToPath(candidate))) return nextResolve(candidate.href, context);
    }
    return nextResolve(specifier, context);
  },
});

const kept = new Map();
let reloads = 0;
globalThis.localStorage = {
  getItem: (key) => kept.get(key) ?? null,
  setItem: (key, value) => kept.set(key, value),
  removeItem: (key) => kept.delete(key),
};
globalThis.sessionStorage = globalThis.localStorage;
globalThis.history = { replaceState() {} };
globalThis.document = {
  getElementById: () => null,
  createElement: () => ({ setAttribute() {}, style: {} }),
  body: { prepend() {} },
};
globalThis.window = {
  location: { hash: '#pair=abc', origin: 'http://page', pathname: '/', search: '', reload: () => (reloads += 1) },
  addEventListener() {},
  fetch: async () => new Response(JSON.stringify({ token: 'first' })),
};

await import('./authFetch.ts');

test('the first pairing of a page does not reload it', async () => {
  await window.fetch('/api/x');
  assert.equal(kept.get('harness-owner-session'), 'first');
  assert.equal(reloads, 0);
});
