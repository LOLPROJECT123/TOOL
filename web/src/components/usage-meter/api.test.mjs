import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { afterEach, test } from 'node:test';
import { fileURLToPath } from 'node:url';

// api.ts imports its neighbours without an extension; resolve the local .ts
// files so Node's test runner can load it without altering production code.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !/\.[a-z]+$/i.test(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(fileURLToPath(candidate))) return nextResolve(candidate.href, context);
    }
    return nextResolve(specifier, context);
  },
});

const { fetchUsageHistory, fetchUsageMeter } = await import('./api.ts');

const originalFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = originalFetch;
});
const answer = (body) => {
  globalThis.fetch = async () => new Response(JSON.stringify(body), { status: 200 });
};

test('the meter answer reaches the screen only through the parser', async () => {
  answer({ nothing: true });
  await assert.rejects(fetchUsageMeter('s1'), /Could not read usage details|could not be loaded/i);

  answer({ context: {}, money: { chat: { spent: { kind: 'bogus', value: 7 } } } });
  const data = await fetchUsageMeter('s1');
  assert.deepEqual(data.money.chat.spent, { kind: 'unknown', unit: 'USD' });
  assert.deepEqual(data.balances, []);
});

test('the history answer reaches the screen only through the parser', async () => {
  answer({ from: '2026-12-01', to: '2026-12-02' });
  await assert.rejects(fetchUsageHistory(30), /Could not read usage history|could not be loaded/i);

  answer({ from: '2026-12-01', to: '2026-12-02', rows: [{ date: '2026-12-01' }] });
  await assert.rejects(fetchUsageHistory(30));

  answer({ from: '2026-12-01', to: '2026-12-02', rows: [] });
  assert.equal((await fetchUsageHistory(30)).currency, 'USD');
});
