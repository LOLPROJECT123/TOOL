import assert from 'node:assert/strict';
import fs from 'node:fs';
import { describe, it } from 'node:test';
import { ALLOW_PAID_FIRST, decidePaid, paidCandidate, paidStep } from './startModel.ts';

const providers = [
  { provider: 'gemini', configured: true },
  { provider: 'openrouter', configured: true },
];
const empty = { start: { model: null, local_models: false, changed_only: false }, scanFoundLocal: false, locked: false, providers };

describe('paidCandidate', () => {
  it('names a paid model where there is none on this computer and a key is saved', () => {
    assert.deepEqual(paidCandidate(empty), { provider: 'gemini', model_id: 'gemini-3.5-flash-lite' });
    assert.deepEqual(paidCandidate({ ...empty, providers: [providers[1]] }), {
      provider: 'openrouter',
      model_id: 'openai/gpt-4.1-mini',
    });
  });

  it('names none without a key', () => {
    for (const none of [undefined, [], [{ provider: 'gemini', configured: false }], [{ provider: 'claude', configured: true }]]) {
      assert.equal(paidCandidate({ ...empty, providers: none }), null);
    }
  });

  it('names none where there is a model on this computer', () => {
    assert.equal(paidCandidate({ ...empty, scanFoundLocal: true }), null);
    assert.equal(paidCandidate({ ...empty, start: { local_models: true } }), null);
    assert.equal(paidCandidate({ ...empty, start: { model: { model_id: 'm' }, local_models: false } }), null);
    assert.equal(paidCandidate({ ...empty, start: {} }), null);
  });

  it('names none where the only models were changed to refuse less', () => {
    assert.equal(paidCandidate({ ...empty, start: { local_models: false, changed_only: true } }), null);
  });

  it('names none while Local Only is locked', () => {
    assert.equal(paidCandidate({ ...empty, locked: true }), null);
  });
});

describe('paidStep', () => {
  const on = { allow_paid: true };
  const off = { allow_paid: false };
  const open = { enabled: false };

  it('looks again, then selects, when paid models are allowed', () => {
    assert.equal(paidStep({ first: on }, false), 'look');
    assert.equal(paidStep({ first: on, lock: open, again: on }, false), 'select');
  });

  it('says so when paid models are off', () => {
    assert.equal(paidStep({ first: off }, false), 'say');
  });

  it('says so when the answer is unreadable, lacks the field or is not a clear true', () => {
    for (const first of [null, undefined, {}, { allow_paid: 'true' }, { allow_paid: 1 }, 'true', true]) {
      assert.equal(paidStep({ first }, false), 'say', JSON.stringify(first));
      assert.equal(paidStep({ first: on, lock: open, again: first ?? null }, false), 'say', JSON.stringify(first));
    }
  });

  it('lets the later answer count', () => {
    assert.equal(paidStep({ first: on, lock: open, again: off }, false), 'say');
    assert.equal(paidStep({ first: off, lock: open, again: on }, false), 'say');
  });

  it('keeps the built-in when the lock is on or unreadable', () => {
    for (const lock of [{ enabled: true }, null, {}, { enabled: 'false' }]) {
      assert.equal(paidStep({ first: on, lock, again: on }, false), 'keep', JSON.stringify(lock));
    }
  });

  it('does and says nothing once the owner has chosen', () => {
    assert.equal(paidStep({ first: on }, true), 'keep');
    assert.equal(paidStep({ first: off }, true), 'keep');
    assert.equal(paidStep({ first: on, lock: open, again: on }, true), 'keep');
    assert.equal(paidStep({ first: on, lock: open, again: off }, true), 'keep');
  });
});

describe('decidePaid', () => {
  const on = { allow_paid: true };
  const off = { allow_paid: false };
  const open = { enabled: false };
  const PICKER = '/api/model-picker';
  const LOCK = '/api/settings/local-only';

  /** Gives the answers in turn. The owner starts once `startAfter` reads are made. */
  const run = async ({ answers = [on, on, open], startAfter = Infinity, found = empty } = {}) => {
    const asked = [];
    const answer = await decidePaid(
      found,
      async (url) => {
        asked.push(url);
        return answers[asked.length - 1];
      },
      () => asked.length >= startAfter,
    );
    return { step: answer.step, paid: answer.paid?.provider, asked };
  };

  it('reads the switch, then the switch again and the lock last', async () => {
    assert.deepEqual(await run(), { step: 'select', paid: 'gemini', asked: [PICKER, PICKER, LOCK] });
  });

  it('does nothing once the owner has chosen, sent or opened a chat, whenever that is', async () => {
    for (const startAfter of [0, 1, 2, 3]) {
      assert.equal((await run({ startAfter })).step, 'keep', `after ${startAfter} reads`);
      const said = await run({ startAfter, answers: [off, off, open] });
      assert.equal(said.step, startAfter <= 1 ? 'keep' : 'say', `paid off, after ${startAfter} reads`);
    }
    assert.deepEqual((await run({ startAfter: 0 })).asked, []);
  });

  it('asks nothing where there is a model on this computer or the lock is not known to be off', async () => {
    for (const found of [{ ...empty, scanFoundLocal: true }, { ...empty, locked: true }, { ...empty, providers: [] }]) {
      assert.deepEqual(await run({ found }), { step: 'keep', paid: undefined, asked: [] });
    }
  });

  it('keeps the built-in when the lock is on or unreadable at the last read', async () => {
    for (const lock of [{ enabled: true }, null]) {
      assert.equal((await run({ answers: [on, on, lock] })).step, 'keep', JSON.stringify(lock));
    }
  });

  it('takes the second read of the switch', async () => {
    for (const again of [off, null]) {
      assert.equal((await run({ answers: [on, again, open] })).step, 'say', JSON.stringify(again));
    }
  });
});

describe('the start of the full layout', () => {
  const app = fs.readFileSync(new URL('../App.tsx', import.meta.url), 'utf8');
  const from = app.indexOf("fetch('/api/model-picker/starting-model'");
  const block = app.slice(from, app.indexOf('// The built-in stays.', from));
  /** The body of a function of the page, up to its first `await`. */
  const opening = (name) => {
    const at = app.indexOf(`const ${name} = async`);
    assert.ok(at > 0, name);
    return app.slice(at, app.indexOf('await ', at));
  };

  it('chooses a paid model only where the helper says to select', () => {
    assert.ok(from > 0 && block.length > 0);
    assert.match(block, /const answer = await decidePaid\(found, read, chose\);/);
    assert.match(block, /if \(answer\.step === 'select'\) \{\s*first\(answer\.paid\.provider, answer\.paid\.model_id\);\s*setPrivacyClass\('api_ok'\);\s*\}/);
    assert.equal(block.match(/setPrivacyClass\(/g).length, 1);
    assert.equal(block.match(/\bfirst\(/g).length, 2);
    assert.doesNotMatch(block, /gemini|openrouter|setChosen\(\{/);
  });

  it('hands over what the owner has done and what the gateway said', () => {
    assert.match(block, /const chose = \(\) =>\s*chosenNow\.current !== waiting \|\| privacyTouched\.current \|\| started\.current;/);
    assert.match(block, /scanFoundLocal: Boolean\(d\.local_models\?\.length\), locked: !gatewayOff,/);
    assert.match(app, /gatewayOff = lockData\?\.enabled === false;/);
    assert.match(app, /pinNow\.current = Boolean\(pinModel\);/);
    assert.match(app, /let gatewayOff = false;/);
  });

  it('counts a send, a queued draft and a new or opened chat as started', () => {
    for (const name of ['sendMessage', 'queueDraft', 'ensureSession', 'handleNewChat']) {
      assert.match(opening(name), /started\.current = true;/, name);
    }
    assert.match(app, /started\.current = true;\s*setActiveSessionId\(s\.id\);/);
    assert.match(app, /started\.current = true;\s*setActiveSessionId\(data\.branch_id\);/);
  });

  it('counts typed words as started', () => {
    assert.match(app, /const handlePromptChange = \(val: string\) => \{[^}]*?started\.current = true;\s*setPrompt\(val\);/);
  });

  it('leaves the note out while the open chat has a pinned model', () => {
    assert.match(block, /if \(answer\.step === 'say' && !pinNow\.current\) setPaidNote\(true\);/);
  });

  it('asks within the time limit of the other reads', () => {
    assert.match(block, /signal: AbortSignal\.timeout\(10000\)/);
  });

  it('shows the note as a status, and takes it down when a model or privacy level is chosen', () => {
    assert.match(app, /<div role="status">\s*\{paidNote && \(/);
    assert.match(app, /setPaidNote\(false\);\s*\}, \[chosen, pinned, privacyClass\]\);/);
    assert.equal(
      ALLOW_PAID_FIRST,
      'There is no model on this computer yet. To use a paid model, set the privacy level to API Allowed (BYOK), then choose the model.',
    );
  });
});
