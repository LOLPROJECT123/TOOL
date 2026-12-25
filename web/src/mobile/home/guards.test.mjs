import assert from 'node:assert/strict';
import fs from 'node:fs';
import { describe, it } from 'node:test';
import {
  isCreatedChat,
  isPickedModel,
  parseLockRead,
  parsePin,
  parseSetup,
  switchFailure,
} from './normalize.ts';

const source = (path) => fs.readFileSync(new URL(path, import.meta.url), 'utf8');

describe('guards of the chat', () => {
  const found = { local_models: [] };

  it('reads the lock only when it says on or off, also at the start', () => {
    assert.deepEqual(parseLockRead({ enabled: false }), { enabled: false, source: null });
    for (const bad of [null, {}, { enabled: 'false' }, { enabled: 0 }, []]) {
      assert.equal(parseLockRead(bad), null);
      assert.deepEqual(parseSetup(bad, found), { ok: false, error: 'Could not read the privacy level.' });
    }
    assert.equal(parseSetup({ enabled: true }, found).ok, true);
    assert.deepEqual(parseSetup({ enabled: true }, {}), { ok: false, error: 'Could not look for models.' });
  });

  it('takes a pin only when the answer clearly says one or none', () => {
    assert.equal(parsePin({ pin: null }), null);
    assert.deepEqual(parsePin({ pin: { provider: 'ollama', model_id: 'm' } }), { provider: 'ollama', model_id: 'm' });
    for (const bad of [null, {}, [], { pin: undefined }, { pin: {} }, { pin: { provider: 'a', model_id: 'b', hosted: 'x' } }]) {
      assert.throws(() => parsePin(bad));
    }
  });

  it('needs a named model and a chat with an id', () => {
    assert.equal(isPickedModel({ provider: 'a', model_id: 'b' }), true);
    assert.equal(isPickedModel({ provider: 'a' }), false);
    assert.equal(isPickedModel(null), false);
    assert.equal(isCreatedChat({ id: 's' }), true);
    assert.equal(isCreatedChat({ id: ' ' }), false);
    assert.equal(isCreatedChat(null), false);
  });
});

describe('a failed switch of the lock', () => {
  it('begins with what failed and says what the lock reads afterwards', () => {
    assert.equal(
      switchFailure('local_only', "Can't reach Harness.", 'off', 'local_only'),
      "Could not turn on Local Only: Can't reach Harness. The lock on the computer is off.",
    );
    assert.equal(
      switchFailure('local_only', 'busy', 'unknown', 'local_only'),
      'Could not turn on Local Only: busy. It is not known whether the lock on the computer is on.',
    );
    assert.match(switchFailure('local_only', 'Lost.', 'on', 'local_only'), /^Could not turn on Local Only: .* is on now\.$/);
    assert.match(switchFailure('api_ok', 'Lost.', 'on', 'local_only'), /^Could not allow online models: /);
  });

  // The screen is not run by any test.
  it('has its line on the page, and the lock is read when the Privacy sheet opens', () => {
    const screen = source('./HomeScreen.tsx');
    assert.match(screen, /lockLine\(chat\.privacy, chat\.gatewayLock, chat\.lockWarn\)/);
    assert.match(screen, /lockLine\(chat\.privacy, chat\.gatewayLock, true\)/);
    assert.match(screen, /useReadOnOpen\(privacyOpen, readLock\);/);
    assert.match(screen, /useReadOnOpen\(props\.active, readLock\);/);
  });
});

describe('words and room', () => {
  it('names every visible Close button with the word Close', () => {
    const composer = source('./Composer.tsx');
    const labels = [...composer.matchAll(/aria-label="([^"]*)"[^>]*>\s*Close\s*<\/button>/g)].map((m) => m[1]);
    assert.equal(labels.length, 3);
    for (const label of labels) assert.match(label, /\bClose\b/);
  });

  it('lets the profile explanation scroll with the list', () => {
    const sheet = source('../shell/ProfilesSheet.tsx');
    assert.match(sheet, /<div className="m-scroll">\s*<p>Profiles only change/);
  });
});
