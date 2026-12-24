import assert from 'node:assert/strict';
import fs from 'node:fs';
import { describe, it } from 'node:test';
import {
  isCreatedChat,
  isPickedModel,
  lockLine,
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

describe('a failed switch to Local Only', () => {
  it('shows the line only for a strict page over an unlocked computer', () => {
    assert.equal(
      lockLine('local_only', 'off'),
      'This page sends as Local Only, but the lock on the computer is off. Bots and other devices may still use online models.',
    );
    assert.equal(lockLine('local_only', 'on'), null);
    assert.equal(lockLine('local_only', 'unknown'), null);
    assert.equal(lockLine('api_ok', 'off'), null);
  });

  it('begins with what failed and says what the lock reads afterwards', () => {
    assert.equal(
      switchFailure('local_only', "Can't reach Harness.", 'off'),
      "Could not turn on Local Only: Can't reach Harness. The lock on the computer is off.",
    );
    assert.equal(
      switchFailure('local_only', 'busy', 'unknown'),
      'Could not turn on Local Only: busy. It is not known whether the lock on the computer is on.',
    );
    assert.match(switchFailure('local_only', 'Lost.', 'on'), /^Could not turn on Local Only: .* is on now\.$/);
    assert.match(switchFailure('api_ok', 'Lost.', 'on'), /^Could not allow online models: /);
  });

  it('is shown on the page and in the Privacy sheet', () => {
    const screen = source('./HomeScreen.tsx');
    assert.match(screen, /lockLine\(chat\.privacy, chat\.gatewayLock\)/);
    assert.equal(screen.match(/\{offLine\}/g)?.length, 2);
    const chat = source('./useChat.ts');
    assert.match(chat, /await readLock\(\);\s*\/\/[^\n]*\n\s*if \(mine === lockChanges\.current\) setError\(switchFailure\(/);
    assert.match(chat, /next === 'local_only' && !parsed\.enabled/);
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
