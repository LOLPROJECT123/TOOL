import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { afterEach, beforeEach, test } from 'node:test';
import { fileURLToPath } from 'node:url';

// The card imports its neighbours without an extension; resolve the local .ts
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

const { createCard } = await import('./card.ts');
const { signedOut } = await import('../../mobile/shell/reach.ts');

const LIST = '/api/provider-balances';
const KEY = 'made-up-ollama-key-0001';

const entry = (provider, name, over = {}) => ({
  provider,
  name,
  enabled: false,
  key_stored: true,
  what_on_means: `TOOL asks ${name}.`,
  state: 'Off.',
  old: false,
  amounts: [],
  ...over,
});

let server;
let calls;
let locked;
let hold;
let answers;

const json = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });
const originalFetch = globalThis.fetch;

beforeEach(() => {
  server = {
    deepseek: entry('deepseek', 'DeepSeek'),
    openrouter: entry('openrouter', 'OpenRouter'),
    ollama_cloud: entry('ollama_cloud', 'Ollama Cloud', { key_stored: false }),
  };
  calls = [];
  locked = false;
  hold = {};
  answers = {};
  globalThis.fetch = async (url, init) => {
    const what = `${init?.method ?? 'GET'} ${url}`;
    calls.push({ what, body: init?.body });
    // The answer is made when the request arrives, and may be delivered later.
    const give = respond(what, url, init);
    if (hold[what]) await hold[what].promise;
    return give();
  };
});
afterEach(() => {
  globalThis.fetch = originalFetch;
});

function respond(what, url, init) {
  if (answers[what]) return answers[what];
  if (url === '/api/settings/local-only') {
    const enabled = locked;
    return () => json(200, { enabled, airplane: false });
  }
  if (what === `GET ${LIST}`) {
    const body = structuredClone({ providers: Object.values(server) });
    return () => json(200, body);
  }
  if (url === '/api/providers/key') {
    server.ollama_cloud.key_stored = true;
    return () => json(200, { ok: true, note: 'Kept in memory only.', notice: null });
  }
  const [, provider] = /^\/api\/provider-balances\/([a-z_]+)/.exec(url);
  if (init.method === 'PUT') {
    const { enabled } = JSON.parse(init.body);
    server[provider] = { ...server[provider], enabled, state: enabled ? 'Up to date.' : 'Off.' };
  }
  const body = structuredClone(server[provider]);
  return () => json(200, body);
}

const held = () => {
  let release;
  const promise = new Promise((r) => (release = r));
  return { promise, release };
};
const settle = () => new Promise((r) => setImmediate(r));
const asked = (what) => calls.filter((c) => c.what === what).length;
const reads = () => asked(`GET ${LIST}`);
const of = (card, provider) => card.get().providers.find((p) => p.provider === provider);
const opened = async () => {
  const card = createCard(() => 0);
  await card.open();
  return card;
};

test('nothing is asked before the card is opened, and each open reads once', async () => {
  const card = createCard(() => 0);
  await card.setEnabled('deepseek', true);
  await card.ask('deepseek');
  await card.retry();
  const field = { value: KEY };
  await card.saveKey(field);
  assert.deepEqual(calls, []);
  await card.open();
  await card.open();
  assert.equal(reads(), 1);
  card.close();
  assert.equal(reads(), 1);
  await card.open();
  assert.equal(reads(), 2);
});

test('each action of the owner is one write and one read', async () => {
  const card = await opened();
  await card.setEnabled('deepseek', true);
  assert.equal(asked('PUT /api/provider-balances/deepseek'), 1);
  assert.equal(reads(), 2);
  assert.equal(of(card, 'deepseek').enabled, true);
  await card.ask('deepseek');
  assert.equal(asked('POST /api/provider-balances/deepseek/refresh'), 1);
  assert.equal(reads(), 3);
  await card.saveKey({ value: KEY });
  assert.equal(asked('POST /api/providers/key'), 1);
  assert.equal(reads(), 4);
});

test('nothing in the card reads on a timer or on focus', () => {
  const folder = new URL('./', import.meta.url);
  const sources = readdirSync(folder).filter((f) => /\.tsx?$/.test(f));
  assert.ok(sources.length >= 4);
  for (const file of sources) {
    const text = readFileSync(new URL(file, folder), 'utf8');
    assert.doesNotMatch(text, /setInterval|setTimeout|requestAnimationFrame|requestIdleCallback/, file);
    assert.doesNotMatch(text, /'focus'|visibilitychange|onFocus|'online'/, file);
  }
  const view = readFileSync(new URL('ProviderBalances.tsx', folder), 'utf8');
  // The only effect closes the card; opening is the button.
  assert.equal(view.match(/useEffect\(/g).length, 1);
  assert.equal(view.match(/card\.open\(\)/g).length, 1);
  assert.match(view, /onClick=\{\(\) => \(view\.open \? card\.close\(\) : void card\.open\(\)\)\}/);
});

test('a switch shows what the gateway confirmed', async () => {
  const card = await opened();
  const gate = (hold['PUT /api/provider-balances/deepseek'] = held());
  const done = card.setEnabled('deepseek', true);
  await settle();
  assert.equal(of(card, 'deepseek').enabled, false);
  gate.release();
  await done;
  assert.equal(of(card, 'deepseek').enabled, true);
});

test('a refused change leaves the switch where it was and says why', async () => {
  const card = await opened();
  answers['PUT /api/provider-balances/deepseek'] = () => json(404, { error: 'Made-up reason.' });
  // No later read puts the switch right: it must not have moved.
  answers[`GET ${LIST}`] = () => json(500, {});
  await card.setEnabled('deepseek', true);
  assert.equal(of(card, 'deepseek').enabled, false);
  assert.equal(card.get().said.deepseek, 'Could not turn DeepSeek on. Made-up reason.');
  assert.match(card.get().status, /^Could not turn DeepSeek on\. Made-up reason\. Could not read the balances \(500\)\./);
});

test('a lost answer is not confirmed, and the list is read again', async () => {
  for (const answer of [() => { throw new TypeError('gone'); }, () => json(500, { error: 'x' }), () => json(200, '{"half":')]) {
    const card = await opened();
    const before = reads();
    answers['PUT /api/provider-balances/deepseek'] = answer;
    await card.setEnabled('deepseek', true);
    assert.equal(card.get().said.deepseek, 'Could not confirm that DeepSeek was turned on.');
    assert.equal(of(card, 'deepseek').enabled, false);
    assert.equal(reads(), before + 1);
    delete answers['PUT /api/provider-balances/deepseek'];
  }
});

test('a list that cannot be read is an error, and keeps what was there', async () => {
  answers[`GET ${LIST}`] = () => json(200, { providers: [{ provider: 'deepseek' }] });
  const card = await opened();
  assert.equal(card.get().providers, null);
  assert.equal(card.get().problem, 'The answer from TOOL could not be read.');
  assert.equal(card.get().status, 'The answer from TOOL could not be read.');
  delete answers[`GET ${LIST}`];
  server.deepseek = { ...server.deepseek, enabled: true, state: 'Up to date.' };
  await card.retry();
  assert.equal(card.get().providers.length, 3);
  assert.equal(card.get().problem, '');
  answers[`GET ${LIST}`] = () => json(500, { error: 'Could not read the balance records.' });
  await card.ask('deepseek');
  assert.equal(card.get().providers.length, 3);
  assert.equal(card.get().problem, 'Could not read the balance records.');
  assert.equal(card.get().status, 'DeepSeek: Up to date. Could not read the balance records.');
});

test('Local Only is known from the setting or from a provider state', async () => {
  locked = true;
  assert.equal((await opened()).get().localOnly, true);
  locked = false;
  assert.equal((await opened()).get().localOnly, false);
  server.deepseek.state = 'Local Only is on, so nothing is asked of DeepSeek.';
  server.deepseek.held = 'local_only';
  const held = (await opened()).get();
  assert.equal(held.localOnly, true);
  assert.equal(held.offWords, server.deepseek.state);
});

test('a lock that cannot be read counts as on', async () => {
  for (const given of [() => json(500, {}), () => json(200, { enabled: false }), () => json(200, { enabled: false, airplane: 'no' })]) {
    answers['GET /api/settings/local-only'] = given;
    const view = (await opened()).get();
    assert.equal(view.localOnly, true);
    assert.match(view.offWords, /could not tell whether Local Only or Airplane Mode is on/);
  }
});

test('one change at a time per provider, and providers do not wait for each other', async () => {
  const card = await opened();
  const gate = (hold['PUT /api/provider-balances/deepseek'] = held());
  const first = card.setEnabled('deepseek', true);
  await card.setEnabled('deepseek', false);
  await card.ask('deepseek');
  assert.equal(asked('PUT /api/provider-balances/deepseek'), 1);
  assert.equal(asked('POST /api/provider-balances/deepseek/refresh'), 0);
  await card.setEnabled('openrouter', true);
  assert.equal(of(card, 'openrouter').enabled, true);
  assert.ok(card.get().busy.deepseek);
  gate.release();
  await first;
  assert.deepEqual(card.get().busy, {});
});

test('an older read that ends last does not overwrite a newer one', async () => {
  const card = await opened();
  const slow = (hold[`GET ${LIST}`] = held());
  const first = card.setEnabled('deepseek', true);
  await settle();
  delete hold[`GET ${LIST}`];
  // Storing a key confirms no entry, so only the order of the reads is at work.
  await card.saveKey({ value: KEY });
  assert.equal(of(card, 'ollama_cloud').key_stored, true);
  slow.release();
  await first;
  assert.equal(of(card, 'ollama_cloud').key_stored, true);
});

test('an older read that ends first does not take a confirmed change back', async () => {
  const card = await opened();
  const earlier = (hold[`GET ${LIST}`] = held());
  const first = card.setEnabled('deepseek', true);
  await settle();
  const later = (hold[`GET ${LIST}`] = held());
  const second = card.setEnabled('openrouter', true);
  await settle();
  earlier.release();
  await first;
  // The newer read is still out.
  assert.equal(of(card, 'openrouter').enabled, true);
  later.release();
  await second;
});

test('a provider can be turned off while the read is slow', async () => {
  const card = await opened();
  const slow = (hold[`GET ${LIST}`] = held());
  const on = card.setEnabled('deepseek', true);
  await settle();
  assert.deepEqual(card.get().busy, {});
  const off = card.setEnabled('deepseek', false);
  await settle();
  assert.equal(asked('PUT /api/provider-balances/deepseek'), 2);
  slow.release();
  await Promise.all([on, off]);
  assert.equal(of(card, 'deepseek').enabled, false);
});

test('a confirmation that arrives for an earlier opening is not applied', async () => {
  const card = await opened();
  const write = (hold['PUT /api/provider-balances/deepseek'] = held());
  const done = card.setEnabled('deepseek', true);
  card.close();
  // Turned off again elsewhere before the card is opened.
  server.deepseek = { ...server.deepseek, enabled: false };
  await card.open();
  const slow = (hold[`GET ${LIST}`] = held());
  write.release();
  await settle();
  assert.equal(of(card, 'deepseek').enabled, false);
  slow.release();
  await done;
});

test('closing forgets what was said, and a change still on its way may say it later', async () => {
  const card = await opened();
  answers['PUT /api/provider-balances/deepseek'] = () => json(500, {});
  await card.setEnabled('deepseek', true);
  assert.ok(card.get().said.deepseek);
  card.close();
  await card.open();
  assert.deepEqual(card.get().said, {});
  const write = (hold['PUT /api/provider-balances/deepseek'] = held());
  const done = card.setEnabled('deepseek', true);
  card.close();
  write.release();
  await done;
  assert.equal(card.get().said.deepseek, 'Could not confirm that DeepSeek was turned on.');
});

test('signing out empties the card, also of what a change under way would say', async () => {
  const card = await opened();
  answers['PUT /api/provider-balances/openrouter'] = () => json(500, {});
  await card.setEnabled('openrouter', true);
  const write = (hold['PUT /api/provider-balances/deepseek'] = held());
  const done = card.setEnabled('deepseek', true);
  const before = reads();
  signedOut();
  assert.equal(card.get().open, false);
  assert.equal(card.get().providers, null);
  write.release();
  await done;
  assert.deepEqual(card.get().said, {});
  assert.deepEqual(card.get().busy, {});
  assert.equal(reads(), before);
});

test('Ask now sends nothing when there is nothing to ask', async () => {
  const card = await opened();
  await card.ask('deepseek');
  server.deepseek.enabled = true;
  locked = true;
  const lockedCard = await opened();
  await lockedCard.ask('deepseek');
  assert.equal(asked('POST /api/provider-balances/deepseek/refresh'), 0);
});

test('a refusal without words is a plain sentence, and is not said twice', async () => {
  answers[`GET ${LIST}`] = () => json(404, {});
  assert.equal((await opened()).get().problem, 'Could not read the balances. This gateway does not have it.');
  answers[`GET ${LIST}`] = () => json(500, {});
  assert.equal((await opened()).get().problem, 'Could not read the balances (500).');
  delete answers[`GET ${LIST}`];
  const card = await opened();
  answers['PUT /api/provider-balances/deepseek'] = () => json(401, {});
  answers[`GET ${LIST}`] = () => json(401, {});
  await card.setEnabled('deepseek', true);
  assert.equal(card.get().status, 'Could not turn DeepSeek on. Not signed in.');
});
test('a late answer for a closed card does not reopen it, read again or change it', async () => {
  const card = await opened();
  const gate = (hold['PUT /api/provider-balances/deepseek'] = held());
  const done = card.setEnabled('deepseek', true);
  card.close();
  const before = reads();
  gate.release();
  await done;
  assert.equal(card.get().open, false);
  assert.equal(card.get().providers, null);
  assert.equal(card.get().status, '');
  assert.equal(reads(), before);

  const slow = (hold[`GET ${LIST}`] = held());
  const opening = card.open();
  card.close();
  slow.release();
  await opening;
  assert.equal(card.get().providers, null);
  assert.equal(card.get().status, '');
});

test('a card opened again stays busy for a change on its way, and reads when it ends', async () => {
  const card = await opened();
  const gate = (hold['PUT /api/provider-balances/deepseek'] = held());
  const done = card.setEnabled('deepseek', true);
  card.close();
  await card.open();
  await card.setEnabled('deepseek', false);
  assert.equal(asked('PUT /api/provider-balances/deepseek'), 1);
  const before = reads();
  gate.release();
  await done;
  assert.equal(reads(), before + 1);
  assert.equal(of(card, 'deepseek').enabled, true);
});

test('the key field is emptied after success, refusal and a lost answer, and the key goes nowhere else', async () => {
  const outcomes = [
    [undefined, 'Kept in memory only.'],
    [() => json(403, { error: KEY }), 'Could not store the key. This device may not do this.'],
    [() => { throw new TypeError(KEY); }, 'Could not confirm that the key was stored.'],
  ];
  for (const [answer, said] of outcomes) {
    calls = [];
    const card = await opened();
    answers['POST /api/providers/key'] = answer;
    const field = { value: KEY };
    const done = card.saveKey(field);
    assert.equal(field.value, '');
    await done;
    assert.equal(card.get().said.ollama_cloud, said);
    const sent = calls.filter((c) => c.what === 'POST /api/providers/key');
    assert.deepEqual(sent.map((c) => JSON.parse(c.body)), [{ provider: 'ollama_cloud', api_key: KEY }]);
    for (const c of calls) if (!sent.includes(c)) assert.ok(!`${c.what} ${c.body}`.includes(KEY), c.what);
    assert.ok(!JSON.stringify(card.get()).includes(KEY));
  }
});

test('an empty key is not sent', async () => {
  const card = await opened();
  await card.saveKey({ value: '   ' });
  assert.equal(asked('POST /api/providers/key'), 0);
});

for (const [was, before, now] of [['Off', false, true], ['On', true, false]]) {
  test(`shown again, an older "${was}" does not stay while the switches are read`, async () => {
    const listeners = [];
    globalThis.document = { visibilityState: 'visible', addEventListener: (type, run) => listeners.push(run), removeEventListener() {} };
    try {
      locked = before;
      const card = createCard(() => 0);
      const leave = card.subscribe(() => {});
      await card.open();
      assert.equal(card.get().localOnly, before);
      const slow = held();
      hold['GET /api/settings/local-only'] = slow;
      locked = now;
      calls = [];
      for (const run of listeners) run();
      assert.equal(card.get().localOnly, true);
      assert.match(card.get().offWords, /Unknown|could not/i);
      slow.release();
      for (let i = 0; i < 10; i++) await settle();
      assert.equal(card.get().localOnly, now);
      // No provider is asked for this.
      assert.deepEqual(calls.map((c) => c.what), ['GET /api/settings/local-only']);
      leave();
    } finally {
      delete globalThis.document;
    }
  });
}

test('a switch that is on is shown even when the list of balances fails', async () => {
  locked = true;
  answers[`GET ${LIST}`] = () => json(500, {});
  const card = await opened();
  assert.equal(card.get().localOnly, true);
});

test('the key field is a password field that nothing keeps', () => {
  const folder = new URL('./', import.meta.url);
  const view = readFileSync(new URL('ProviderBalances.tsx', folder), 'utf8');
  assert.match(view, /type="password"/);
  for (const file of readdirSync(folder).filter((f) => /\.tsx?$/.test(f))) {
    assert.doesNotMatch(readFileSync(new URL(file, folder), 'utf8'), /localStorage|sessionStorage|indexedDB|console\./, file);
  }
});
