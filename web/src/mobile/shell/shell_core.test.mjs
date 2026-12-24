import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { readEntries, readRecents, SCREEN_TABS } from './entries.ts';
import {
  chooseLayout,
  LAYOUT_KEY,
  NOT_SWITCHED,
  readChoice,
  readDevice,
  switchLayout,
} from './layout.ts';
import {
  activeProfile,
  addProfile,
  arrangeTiles,
  changeActive,
  forgetChat,
  MAX_PINS,
  MAX_PROFILES,
  movePin,
  newProfile,
  opened,
  PROFILES_KEY,
  readProfiles,
  removeProfile,
  togglePin,
} from './profiles.ts';
import {
  FORBIDDEN,
  GatewayProblem,
  getJson,
  messageOf,
  postJson,
  problemText,
  READ_MS,
  SIGNED_OUT,
  signedOut,
  openKept,
  listCheck,
  chatCheck,
  afterDismiss,
  UNREACHABLE,
  changeBoard,
  followDraft,
  namedProblem,
  NO_CHANGES,
  shortName,
  stillRunning,
  failuresFor,
  statusText,
  paired,
  FIRST_READ_MS,
} from './reach.ts';

const savedDescriptors = new Map();

function stubGlobal(name, value) {
  if (!savedDescriptors.has(name)) {
    savedDescriptors.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
  }
  Object.defineProperty(globalThis, name, {
    value,
    configurable: true,
    writable: true,
  });
}

afterEach(() => {
  for (const [name, desc] of savedDescriptors.entries()) {
    if (desc) {
      Object.defineProperty(globalThis, name, desc);
    } else {
      delete globalThis[name];
    }
  }
  savedDescriptors.clear();
});

const fakeComponent = () => null;
const makeEntry = (overrides = {}) => ({
  id: 'notes',
  title: 'Notes',
  icon: 'M4 4h16v16H4z',
  place: 'tile',
  Component: fakeComponent,
  ...overrides,
});

describe('entries.ts', () => {
  it('exposes agent and images as the only screen tabs', () => {
    assert.deepEqual([...SCREEN_TABS], ['agent', 'images']);
  });

  it('accepts valid tab and tile entries sorted by path', () => {
    const result = readEntries([
      { path: './z-notes/entry.tsx', module: makeEntry({ id: 'notes', title: 'Notes', place: 'tile' }) },
      { path: './b-images/entry.tsx', module: makeEntry({ id: 'images', title: 'Images', place: 'tab' }) },
      { path: './a-agent/entry.tsx', module: makeEntry({ id: 'agent', title: 'Agent', place: 'tab' }) },
    ]);
    assert.deepEqual(
      result.entries.map((e) => e.id),
      ['agent', 'images', 'notes'],
    );
    assert.deepEqual(result.problems, []);
  });

  it('rejects invalid id formats without crashing sibling entries', () => {
    const badIds = ['', 'Upper', '1start', 'bad_id', 'has space', 'a'.repeat(33)];
    const found = [
      ...badIds.map((id, i) => ({ path: `./bad-${i}/entry.tsx`, module: makeEntry({ id }) })),
      { path: './good/entry.tsx', module: makeEntry({ id: 'valid-1' }) },
    ];
    const result = readEntries(found);
    assert.deepEqual(result.entries.map((e) => e.id), ['valid-1']);
    assert.equal(result.problems.length, badIds.length);
    for (const msg of result.problems) {
      assert.match(msg, /does not fit and is left out/);
    }
  });

  it('rejects reserved ids home and more', () => {
    const result = readEntries([
      { path: './home-mod/entry.tsx', module: makeEntry({ id: 'home', place: 'tile' }) },
      { path: './more-mod/entry.tsx', module: makeEntry({ id: 'more', place: 'tile' }) },
      { path: './ok/entry.tsx', module: makeEntry({ id: 'files', place: 'tile' }) },
    ]);
    assert.deepEqual(result.entries.map((e) => e.id), ['files']);
    assert.equal(result.problems.length, 2);
  });

  it('rejects place tab for ids other than agent and images', () => {
    const result = readEntries([
      { path: './notes/entry.tsx', module: makeEntry({ id: 'notes', place: 'tab' }) },
      { path: './agent/entry.tsx', module: makeEntry({ id: 'agent', place: 'tab' }) },
      { path: './images/entry.tsx', module: makeEntry({ id: 'images', place: 'tab' }) },
      { path: './weird/entry.tsx', module: makeEntry({ id: 'weird', place: 'drawer' }) },
    ]);
    assert.deepEqual(result.entries.map((e) => e.id), ['agent', 'images']);
    assert.equal(result.problems.length, 2);
  });

  it('keeps the first duplicate id by folder path and reports the collision', () => {
    const first = makeEntry({ id: 'shared', title: 'First' });
    const second = makeEntry({ id: 'shared', title: 'Second' });
    const result = readEntries([
      { path: './z-folder/entry.tsx', module: second },
      { path: './a-folder/entry.tsx', module: first },
    ]);
    assert.equal(result.entries.length, 1);
    assert.equal(result.entries[0].title, 'First');
    assert.equal(result.problems.length, 1);
    assert.match(result.problems[0], /"a-folder" and "z-folder" share an id/);
  });

  it('rejects null, missing Component, bad title/icon, and throwing getters safely', () => {
    const throwing = {};
    Object.defineProperty(throwing, 'id', {
      get() {
        throw new Error('getter exploded');
      },
    });
    const result = readEntries([
      { path: './null-mod/entry.tsx', module: null },
      { path: './no-comp/entry.tsx', module: makeEntry({ id: 'nocomp', Component: undefined }) },
      { path: './bad-icon/entry.tsx', module: makeEntry({ id: 'badicon', icon: 123 }) },
      { path: './blank-title/entry.tsx', module: makeEntry({ id: 'blank', title: '   ' }) },
      { path: './throws/entry.tsx', module: throwing },
      { path: './ok/entry.tsx', module: makeEntry({ id: 'alive' }) },
    ]);
    assert.deepEqual(result.entries.map((e) => e.id), ['alive']);
    assert.equal(result.problems.length, 5);
    assert.ok(result.problems.some((p) => p.includes('"blank-title" does not fit')));
    assert.ok(result.problems.some((p) => p.includes('"null-mod" could not be loaded')));
    assert.ok(result.problems.some((p) => p.includes('"throws" does not fit')));
  });

  it('returns empty recents when omitted and filters malformed items', async () => {
    assert.deepEqual(await readRecents(makeEntry()), []);
    const items = await readRecents(
      makeEntry({
        recents: async () => [
          { id: 'c1', title: 'Chat 1' },
          { id: 'missing-title' },
          { title: 'missing-id' },
          null,
          { id: 123, title: 'bad id' },
          { id: 'c2', title: 'Chat 2' },
        ],
      }),
    );
    assert.deepEqual(items, [
      { id: 'c1', title: 'Chat 1' },
      { id: 'c2', title: 'Chat 2' },
    ]);
  });

  it('rejects readRecents when the callback returns a non-list or throws', async () => {
    await assert.rejects(
      readRecents(makeEntry({ recents: async () => ({ id: 'x', title: 'y' }) })),
      /not a list/,
    );
    await assert.rejects(
      readRecents(
        makeEntry({
          recents: () => {
            throw new Error('boom');
          },
        }),
      ),
      /boom/,
    );
  });
});

describe('profiles.ts', () => {
  it('falls back to a single default profile on empty or corrupt input', () => {
    for (const raw of [null, '', '{not json', '[]', '{"list":"nope"}']) {
      const result = readProfiles(raw);
      assert.equal(result.active, 'me');
      assert.deepEqual(result.list, [newProfile('me', 'Me')]);
    }
  });

  it('round-trips through mocked localStorage and strips unexpected chat text/titles', () => {
    const store = new Map();
    stubGlobal('localStorage', {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => {
        store.set(k, String(v));
      },
    });

    const raw = JSON.stringify({
      active: 'work',
      list: [
        {
          id: 'work',
          name: 'Work',
          pins: ['files', 'notes', 'files'],
          recent: ['notes', 'files'],
          last: { tab: 'agent', screen: 'files', chatId: 'c-1', chatTitle: 'Secret', text: 'Private' },
          chatText: 'Should never survive',
        },
      ],
    });
    localStorage.setItem(PROFILES_KEY, raw);

    const parsed = readProfiles(localStorage.getItem(PROFILES_KEY));
    assert.equal(parsed.active, 'work');
    const work = activeProfile(parsed);
    assert.deepEqual(work.pins, ['files', 'notes']);
    assert.deepEqual(work.recent, ['notes', 'files']);
    assert.deepEqual(work.last, { tab: 'agent', screen: 'files', chatId: 'c-1' });
    assert.equal('chatText' in work, false);
    assert.equal('chatTitle' in work.last, false);
    assert.equal('text' in work.last, false);
  });

  it('safely handles localStorage SecurityError and QuotaExceededError when reading or saving', () => {
    stubGlobal('localStorage', {
      getItem: () => {
        const err = new Error('blocked');
        err.name = 'SecurityError';
        throw err;
      },
      setItem: () => {
        const err = new Error('full');
        err.name = 'QuotaExceededError';
        throw err;
      },
    });

    let readError = null;
    let raw = null;
    try {
      raw = localStorage.getItem(PROFILES_KEY);
    } catch (err) {
      readError = err;
    }
    assert.equal(readError?.name, 'SecurityError');
    const fallback = readProfiles(raw);
    assert.equal(fallback.active, 'me');
    assert.equal(fallback.list.length, 1);

    assert.throws(
      () => localStorage.setItem(PROFILES_KEY, JSON.stringify(fallback)),
      (err) => err?.name === 'QuotaExceededError',
    );
  });

  it('repairs invalid active ids, tabs, duplicates, and caps pins/recent/profiles', () => {
    const many = Array.from({ length: MAX_PROFILES + 3 }, (_, i) => ({
      id: `p${i}`,
      name: `Profile ${i}`,
      pins: ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'],
      recent: ['r1', 'r2', 'r3', 'r4', 'r5', 'r6'],
      last: { tab: 'invalid-tab', screen: 's'.repeat(81), chatId: '' },
    }));
    const parsed = readProfiles(
      JSON.stringify({
        active: 'missing',
        list: [{ id: 'p0', name: '' }, ...many, { id: 'p0', name: 'Duplicate' }],
      }),
    );
    assert.equal(parsed.list.length, MAX_PROFILES);
    assert.equal(parsed.active, 'p0');
    assert.equal(parsed.list[0].pins.length, MAX_PINS);
    assert.equal(parsed.list[0].recent.length, 5);
    assert.deepEqual(parsed.list[0].last, { tab: 'home', screen: null, chatId: null });
  });

  it('creates, switches, renames, updates, forgets chats, and deletes profiles', () => {
    let all = readProfiles(null);
    all = addProfile(all, 'work', '  Work  ');
    assert.equal(all.active, 'work');
    assert.equal(activeProfile(all).name, 'Work');

    // Blank name is ignored
    assert.equal(addProfile(all, 'blank', '   ').list.length, 2);

    // Rename active profile via changeActive
    all = changeActive(all, (p) => ({ ...p, name: 'Studio', last: { ...p.last, chatId: 'c-42' } }));
    assert.equal(activeProfile(all).name, 'Studio');

    // forgetChat clears matching chatId everywhere
    all = forgetChat(all, 'c-42');
    assert.equal(activeProfile(all).last.chatId, null);

    // Remove active profile falls back to first remaining
    all = removeProfile(all, 'work');
    assert.equal(all.active, 'me');
    assert.equal(all.list.length, 1);

    // Cannot remove the last profile
    const stillOne = removeProfile(all, 'me');
    assert.equal(stillOne.list.length, 1);
    assert.equal(stillOne.active, 'me');
  });

  it('enforces MAX_PROFILES in addProfile', () => {
    let all = readProfiles(null);
    for (let i = 1; i < MAX_PROFILES; i += 1) {
      all = addProfile(all, `u${i}`, `User ${i}`);
    }
    assert.equal(all.list.length, MAX_PROFILES);
    const overflow = addProfile(all, 'extra', 'Extra');
    assert.equal(overflow.list.length, MAX_PROFILES);
  });

  it('pins, unpins, enforces MAX_PINS, reorders, records recents, and arranges tiles', () => {
    let pins = [];
    for (let i = 1; i <= MAX_PINS; i += 1) {
      const next = togglePin(pins, `t${i}`);
      assert.equal(next.full, false);
      pins = next.pins;
    }
    const over = togglePin(pins, 'overflow');
    assert.equal(over.full, true);
    assert.deepEqual(over.pins, pins);

    assert.deepEqual(togglePin(pins, 't2').pins, ['t1', 't3', 't4', 't5', 't6']);
    assert.deepEqual(movePin(['a', 'b', 'c'], 'b', -1), ['b', 'a', 'c']);
    assert.deepEqual(movePin(['a', 'b', 'c'], 'b', 1), ['a', 'c', 'b']);
    assert.deepEqual(movePin(['a', 'b', 'c'], 'a', -1), ['a', 'b', 'c']);
    assert.deepEqual(movePin(['a', 'b', 'c'], 'missing', 1), ['a', 'b', 'c']);

    let recent = [];
    for (const id of ['a', 'b', 'c', 'd', 'e', 'f', 'b']) {
      recent = opened(recent, id);
    }
    assert.deepEqual(recent, ['b', 'f', 'e', 'd', 'c']);

    const arranged = arrangeTiles(
      [
        { id: 'notes' },
        { id: 'files' },
        { id: 'voice' },
      ],
      ['voice', 'removed-screen', 'notes'],
    );
    assert.deepEqual(arranged.pinned, [{ id: 'voice' }, { id: 'notes' }]);
    assert.deepEqual(arranged.rest, [{ id: 'files' }]);
  });
});

describe('reach.ts', () => {
  it('maps 403, 401, gateway error JSON, and malformed bodies cleanly', () => {
    assert.equal(problemText(403, { error: 'secret detail' }, 'Failed'), FORBIDDEN);
    assert.equal(FORBIDDEN, 'This device may not do this.');
    assert.equal(UNREACHABLE, "Can't reach Harness.");
    assert.equal(problemText(401, { error: 'token expired' }, 'Failed'), SIGNED_OUT);
    assert.equal(problemText(500, { error: 'Database offline' }, 'Failed'), 'Database offline');
    assert.equal(problemText(500, { error: '' }, 'Failed'), 'Failed (500)');
    assert.equal(problemText(502, null, 'Could not load'), 'Could not load (502)');
    assert.equal(READ_MS, 8000);
  });

  it('extracts message only from GatewayProblem instances', () => {
    assert.equal(messageOf(new GatewayProblem(403, FORBIDDEN), 'fallback'), FORBIDDEN);
    assert.equal(messageOf(new Error('raw'), 'fallback'), 'fallback');
    assert.equal(messageOf('not an error', 'fallback'), 'fallback');
  });

  it('builds JSON RequestInit payloads with postJson', () => {
    assert.deepEqual(postJson({ hello: 'world' }), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{"hello":"world"}',
    });
    assert.equal(postJson({ ok: true }, 'PATCH').method, 'PATCH');
  });

  it('fetches relative /api/... paths and attaches timeout signal only to reads', async () => {
    const calls = [];
    stubGlobal('fetch', async (url, init) => {
      calls.push({ url, init });
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });

    const got = await getJson('/api/status', 'Failed');
    assert.deepEqual(got, { ok: true });
    assert.equal(calls[0].url, '/api/status');
    assert.ok(calls[0].init?.signal instanceof AbortSignal);

    const posted = await getJson('/api/status', 'Failed', postJson({ ping: 1 }));
    assert.deepEqual(posted, { ok: true });
    assert.equal(calls[1].url, '/api/status');
    assert.equal(calls[1].init?.method, 'POST');
    assert.equal(calls[1].init?.signal, undefined);
  });

  it('turns network failures, 403, gateway errors, and malformed JSON into GatewayProblem', async () => {
    stubGlobal('fetch', async () => {
      throw new TypeError('fetch failed');
    });
    await assert.rejects(
      getJson('/api/chats', 'Failed'),
      (err) => err instanceof GatewayProblem && err.status === 0 && err.message === UNREACHABLE,
    );

    stubGlobal('fetch', async () => new Response(JSON.stringify({ error: 'nope' }), { status: 403 }));
    await assert.rejects(
      getJson('/api/chats', 'Failed'),
      (err) => err instanceof GatewayProblem && err.status === 403 && err.message === FORBIDDEN,
    );

    stubGlobal('fetch', async () => new Response(JSON.stringify({ error: 'bad input' }), { status: 400 }));
    await assert.rejects(
      getJson('/api/chats', 'Failed'),
      (err) => err instanceof GatewayProblem && err.status === 400 && err.message === 'bad input',
    );

    stubGlobal('fetch', async () => new Response('not json', { status: 200 }));
    await assert.rejects(
      getJson('/api/chats', 'Could not read'),
      (err) => err instanceof GatewayProblem && err.status === 200 && err.message === 'Could not read (200)',
    );
  });

  function mockAbortableFetch(fallbackName = 'AbortError', missingMessage = 'missing combined signal') {
    let abortedBySignal = false;
    stubGlobal('fetch', (_url, init) => new Promise((_resolve, reject) => {
      const sig = init?.signal;
      if (!sig) {
        reject(new Error(missingMessage));
        return;
      }
      if (sig.aborted) {
        abortedBySignal = true;
        reject(sig.reason ?? new DOMException(fallbackName, fallbackName));
        return;
      }
      sig.addEventListener('abort', () => {
        abortedBySignal = true;
        reject(sig.reason ?? new DOMException(fallbackName, fallbackName));
      }, { once: true });
    }));
    return { aborted: () => abortedBySignal };
  }

  function mockHangingJsonFetch(fallbackName = 'AbortError') {
    let abortedBySignal = false;
    stubGlobal('fetch', async (_url, init) => {
      const sig = init?.signal;
      return {
        ok: true,
        status: 200,
        json: () => new Promise((_resolve, reject) => {
          if (!sig) {
            reject(new Error('missing combined signal'));
            return;
          }
          if (sig.aborted) {
            abortedBySignal = true;
            reject(sig.reason ?? new DOMException(fallbackName, fallbackName));
            return;
          }
          sig.addEventListener('abort', () => {
            abortedBySignal = true;
            reject(sig.reason ?? new DOMException(fallbackName, fallbackName));
          }, { once: true });
        }),
      };
    });
    return { aborted: () => abortedBySignal };
  }

  it('aborts in-flight read when caller signal aborts without misclassifying as timeout', async () => {
    const controller = new AbortController();
    const probe = mockAbortableFetch('AbortError');

    const pending = getJson('/api/library/search?q=a', 'Search failed', { signal: controller.signal }, 5000);
    controller.abort(new DOMException('Caller cancelled', 'AbortError'));

    await within(assert.rejects(
      pending,
      (err) => !(err instanceof GatewayProblem) && err?.name === 'AbortError',
    ));
    assert.equal(probe.aborted(), true);
  });

  it('preserves readMs timeout when caller signal does not abort', async () => {
    const controller = new AbortController();
    const probe = mockAbortableFetch('TimeoutError');

    await within(assert.rejects(
      getJson('/api/library/search?q=slow', 'Search failed', { signal: controller.signal }, 25),
      (err) => err instanceof GatewayProblem && err.status === 0 && err.message === UNREACHABLE,
    ));
    assert.equal(probe.aborted(), true);
    assert.equal(controller.signal.aborted, false);
  });

  it('combines caller signal and timeout via AbortController fallback when AbortSignal.any is unavailable', async () => {
    const origAnyDesc = Object.getOwnPropertyDescriptor(AbortSignal, 'any');
    Object.defineProperty(AbortSignal, 'any', { value: undefined, configurable: true, writable: true });
    try {
      // Timeout path still fires without aborting caller
      const slowCtrl = new AbortController();
      const slowProbe = mockAbortableFetch('AbortError', 'missing fallback combined signal');
      await within(assert.rejects(
        getJson('/api/library/search?q=slow', 'Search failed', { signal: slowCtrl.signal }, 25),
        (err) => err instanceof GatewayProblem && err.status === 0 && err.message === UNREACHABLE,
      ));
      assert.equal(slowProbe.aborted(), true);
      assert.equal(slowCtrl.signal.aborted, false);

      // Caller abort path rejects with abort error, not GatewayProblem
      const cancelCtrl = new AbortController();
      const cancelProbe = mockAbortableFetch('AbortError', 'missing fallback combined signal');
      const pending = getJson('/api/library/search?q=cancel', 'Search failed', { signal: cancelCtrl.signal }, 5000);
      cancelCtrl.abort(new DOMException('Caller cancelled', 'AbortError'));
      await within(assert.rejects(
        pending,
        (err) => !(err instanceof GatewayProblem) && err?.name === 'AbortError',
      ));
      assert.equal(cancelProbe.aborted(), true);
    } finally {
      if (origAnyDesc) {
        Object.defineProperty(AbortSignal, 'any', origAnyDesc);
      } else {
        delete AbortSignal.any;
      }
    }
  });

  it('handles caller abort and readMs timeout while reading res.json() body', async () => {
    // Caller abort while body hangs
    const cancelCtrl = new AbortController();
    mockHangingJsonFetch('AbortError');
    const pendingCancel = getJson('/api/library/search?q=body-cancel', 'Search failed', { signal: cancelCtrl.signal }, 5000);
    await Promise.resolve();
    cancelCtrl.abort(new DOMException('Body cancelled', 'AbortError'));
    await within(assert.rejects(
      pendingCancel,
      (err) => !(err instanceof GatewayProblem) && err?.name === 'AbortError',
    ));

    // Timeout while body hangs
    const slowCtrl = new AbortController();
    const probe = mockHangingJsonFetch('TimeoutError');
    await within(assert.rejects(
      getJson('/api/library/search?q=body-slow', 'Search failed', { signal: slowCtrl.signal }, 25),
      (err) => err instanceof GatewayProblem && err.status === 0 && err.message === UNREACHABLE,
    ));
    assert.equal(probe.aborted(), true);
    assert.equal(slowCtrl.signal.aborted, false);
  });

  it('cleans up abort listeners and handles pre-aborted caller signal in AbortController fallback', async () => {
    const origAnyDesc = Object.getOwnPropertyDescriptor(AbortSignal, 'any');
    Object.defineProperty(AbortSignal, 'any', { value: undefined, configurable: true, writable: true });
    try {
      // Listener cleanup on normal completion
      const okCtrl = new AbortController();
      let added = 0;
      let removed = 0;
      const origAdd = okCtrl.signal.addEventListener.bind(okCtrl.signal);
      const origRemove = okCtrl.signal.removeEventListener.bind(okCtrl.signal);
      okCtrl.signal.addEventListener = (...args) => {
        added += 1;
        return origAdd(...args);
      };
      okCtrl.signal.removeEventListener = (...args) => {
        removed += 1;
        return origRemove(...args);
      };
      stubGlobal('fetch', async () => new Response(JSON.stringify({ ok: true }), { status: 200 }));
      const data = await getJson('/api/status', 'Failed', { signal: okCtrl.signal }, 5000);
      assert.deepEqual(data, { ok: true });
      assert.equal(added, 1);
      assert.equal(removed, 1);

      // Pre-aborted caller signal under fallback
      const preCtrl = new AbortController();
      preCtrl.abort(new DOMException('Already aborted', 'AbortError'));
      const preProbe = mockAbortableFetch('AbortError', 'missing fallback combined signal');
      await within(assert.rejects(
        getJson('/api/library/search?q=pre', 'Search failed', { signal: preCtrl.signal }, 5000),
        (err) => !(err instanceof GatewayProblem) && err?.name === 'AbortError',
      ));
      assert.equal(preProbe.aborted(), true);

      // The listener on the limit is removed too.
      const limit = new AbortController();
      let limitAdded = 0;
      let limitRemoved = 0;
      const addToLimit = limit.signal.addEventListener.bind(limit.signal);
      const removeFromLimit = limit.signal.removeEventListener.bind(limit.signal);
      limit.signal.addEventListener = (...args) => {
        limitAdded += 1;
        return addToLimit(...args);
      };
      limit.signal.removeEventListener = (...args) => {
        limitRemoved += 1;
        return removeFromLimit(...args);
      };
      const realTimeout = AbortSignal.timeout;
      AbortSignal.timeout = () => limit.signal;
      try {
        stubGlobal('fetch', async () => new Response('{}', { status: 200 }));
        await getJson('/api/status', 'Failed', { signal: new AbortController().signal });
      } finally {
        AbortSignal.timeout = realTimeout;
      }
      assert.equal(limitAdded, 1);
      assert.equal(limitRemoved, 1);
    } finally {
      if (origAnyDesc) {
        Object.defineProperty(AbortSignal, 'any', origAnyDesc);
      } else {
        delete AbortSignal.any;
      }
    }
  });
});

// Fails after `ms` instead of waiting forever. Its timer also keeps Node 22
// running, which the timer of AbortSignal.timeout() does not.
async function within(promise, ms = 1000) {
  let timer;
  const late = new Promise((_resolve, reject) => {
    timer = setTimeout(() => reject(new Error(`still pending after ${ms} ms: nothing ended the wait`)), ms);
  });
  try {
    return await Promise.race([promise, late]);
  } finally {
    clearTimeout(timer);
  }
}

describe('changes that outlive their sheet (reach.ts)', () => {
  const held = () => {
    let settle;
    const promise = new Promise((resolve, reject) => {
      settle = { resolve, reject };
    });
    return { send: () => promise, ...settle };
  };
  const board = () => {
    const it = changeBoard();
    return { it, now: it.get };
  };
  const fail = async () => {
    throw new Error('no');
  };
  const words = { running: 'Still saving "Digest".', failed: 'Could not save "Digest"', action: 'save' };

  it('shows a failure in the sheet while that sheet is open, not on the page', async () => {
    const { it: b, now } = board();
    let said = '';
    const ok = await b.run('t1', words, async () => {
      throw new Error('broken');
    }, () => (text) => {
      said = text;
    });
    assert.equal(ok, false);
    assert.equal(said, 'Could not save "Digest".');
    assert.deepEqual(now(), { running: {}, failed: {} });
  });

  it('keeps a failure on the page, with the name, when the sheet was closed', async () => {
    const { it: b, now } = board();
    const change = held();
    let open = true;
    const done = b.run('t1', words, change.send, () => (open ? () => {} : null));
    open = false;
    b.leave('t1');
    assert.deepEqual(now().running.t1, { text: words.running, left: true });
    change.reject(new GatewayProblem(0, UNREACHABLE));
    await done;
    assert.deepEqual(now(), { running: {}, failed: { 't1#save': `Could not save "Digest". ${UNREACHABLE}` } });
  });

  it('does not send a second change of a thing while one is running', async () => {
    const { it: b, now } = board();
    const change = held();
    let sent = 0;
    const send = () => {
      sent += 1;
      return change.send();
    };
    const first = b.run('t1', words, send);
    b.leave('t1');
    assert.equal(await within(b.run('t1', words, send)), false);
    assert.equal(sent, 1);
    change.resolve();
    assert.equal(await first, true);
    assert.deepEqual(now(), { running: {}, failed: {} });
  });

  it('keeps earlier failures when another change starts, and drops one only when resolved', async () => {
    const { it: b, now } = board();
    const create = { ...words, failed: 'Could not create "A"', same: 'A' };
    await b.run('new', create, fail);
    await b.run('new', { ...words, failed: 'Could not create "B"', same: 'B' }, fail);
    await b.run('t1', words, fail);
    const pending = b.run('t2', words, held().send);
    void pending;
    assert.deepEqual(Object.values(now().failed), [
      'Could not create "A".',
      'Could not create "B".',
      'Could not save "Digest".',
    ]);
    await b.run('t1', words, async () => {});
    assert.equal(now().failed['t1#save'], undefined);
    b.dismiss(Object.keys(now().failed)[0]);
    assert.deepEqual(Object.values(now().failed), ['Could not create "B".']);
  });

  it('clears the failure of a new thing when the same one later succeeds', async () => {
    const { it: b, now } = board();
    const create = { running: 'r', failed: 'Could not create "A"', action: 'create', same: 'A' };
    await b.run('new', create, fail);
    await b.run('new', { ...create, failed: 'Could not create "B"', same: 'B' }, fail);
    assert.equal(failuresFor(now(), 'new').length, 2);
    await b.run('new', create, async () => {});
    assert.deepEqual(failuresFor(now(), 'new'), [['new#create#B', 'Could not create "B".']]);
    assert.deepEqual(failuresFor(now(), 't1'), []);
  });

  it('keeps the typed words of a failure nobody saw, until that save succeeds', async () => {
    const { it: b } = board();
    await b.run('t1', words, fail, () => () => {}, { title: 'seen' });
    assert.equal(b.draft('t1'), undefined);
    await b.run('t1', words, fail, () => null, { title: 'typed' });
    assert.deepEqual(b.draft('t1'), { title: 'typed' });
    // A pause of the same task does not take the words away.
    await b.run('t1', { ...words, action: 'pause' }, async () => {});
    assert.deepEqual(b.draft('t1'), { title: 'typed' });
    await b.run('t1', words, async () => {}, undefined, { title: 'typed' });
    assert.equal(b.draft('t1'), undefined);

    await b.run('new', { ...words, same: 'A' }, fail, undefined, 'first');
    await b.run('new', { ...words, same: 'B' }, fail, undefined, 'second');
    assert.equal(b.draft('new'), 'second');
    b.forget('new');
    assert.equal(b.draft('new'), 'first');
  });

  it('survives leaving the screen: no second send, and no sheet takes the failure', async () => {
    const { it: b, now } = board();
    const change = held();
    let taken = 0;
    const done = b.run('new', words, change.send, () => () => {
      taken += 1;
    });
    b.leaveScreen();
    assert.equal(statusText(now()), words.running);
    assert.equal(await within(b.run('new', words, change.send)), false);
    change.reject(new Error('no'));
    await done;
    assert.equal(taken, 0);
    assert.deepEqual(now().failed, { 'new#save': 'Could not save "Digest".' });
  });

  it('tells the watching screen about a success after its screen was left', async () => {
    const { it: b } = board();
    let reads = 0;
    const unwatch = b.watch(() => {
      reads += 1;
    });
    const closed = held();
    const first = b.run('t1', words, closed.send);
    b.leave('t1');
    closed.resolve();
    await first;
    assert.equal(reads, 0);
    const change = held();
    const second = b.run('t1', words, change.send);
    b.leaveScreen();
    change.resolve();
    await second;
    assert.equal(reads, 1);
    unwatch();
  });

  it('empties on a 401, and an older answer does not come back', async () => {
    const { it: b, now } = board();
    await b.run('t1', words, fail, undefined, 'typed');
    const change = held();
    const done = b.run('t2', words, change.send, undefined, 'more');
    b.leave('t2');
    // As authFetch does on the first 401.
    stubGlobal('fetch', async () => {
      signedOut();
      return new Response('{}', { status: 401 });
    });
    await assert.rejects(getJson('/api/scheduled', 'Failed'));
    // What is on its way stays busy, and is not sent a second time.
    assert.deepEqual(Object.keys(now().running), ['t2']);
    assert.deepEqual(now().failed, {});
    assert.equal(await b.run('t2', words, () => assert.fail('sent twice')), false);
    assert.equal(b.draft('t1'), undefined);
    change.reject(new Error('no'));
    await done;
    assert.deepEqual(now(), NO_CHANGES);
    assert.equal(b.draft('t2'), undefined);

    // The sheet that asked still hears that it failed.
    let said = '';
    await b.run('t1', words, () => getJson('/api/scheduled', 'Could not save "Digest"'), () => (text) => {
      said = text;
    });
    assert.equal(said, `Could not save "Digest". ${SIGNED_OUT}`);

    // With no sheet (a pause), the page says it.
    await b.run('t3', words, () => getJson('/api/scheduled', 'Could not pause "Digest"'));
    assert.deepEqual(now().failed, { 't3#save': `Could not save "Digest". ${SIGNED_OUT}` });
  });

  it('says a 401 also when the form or screen was left, and keeps its words', async () => {
    for (const leave of ['leave', 'leaveScreen']) {
      const { it: b, now } = board();
      const change = held();
      let taken = 0;
      // The sheet's ref still says it is open: the screen does not reset it.
      const done = b.run('t1', words, change.send, () => () => (taken += 1), 'typed');
      if (leave === 'leave') b.leave('t1');
      else b.leaveScreen();
      signedOut();
      change.reject(new GatewayProblem(401, SIGNED_OUT));
      await done;
      assert.equal(taken, 0, leave);
      assert.deepEqual(now().failed, { 't1#save': `Could not save "Digest". ${SIGNED_OUT}` }, leave);
      assert.equal(b.draft('t1'), 'typed', leave);
    }
  });

  it('keeps one action\'s failure and words when another action of the thing succeeds', async () => {
    const { it: b, now } = board();
    await b.run('t1', words, fail, () => null, 'unsaved');
    await b.run('t1', { ...words, action: 'pause', failed: 'Could not pause "Digest"' }, async () => {});
    assert.deepEqual(Object.keys(now().failed), ['t1#save']);
    assert.equal(b.draft('t1'), 'unsaved');
  });

  it('forgets kept words once the form made something, or the failure is dismissed', async () => {
    const { it: b } = board();
    const create = (same) => ({ ...words, action: 'create', same });
    await b.run('new', create('A'), fail, () => null, 'A');
    assert.equal(b.draft('new'), 'A');
    // The form showed them, the owner changed them and it worked.
    await b.run('new', create('A2'), async () => {}, undefined, 'A2');
    assert.equal(b.draft('new'), undefined);

    await b.run('new', create('B'), fail, () => null, 'B');
    b.dismiss('new#create#B');
    assert.equal(b.draft('new'), undefined);

    // Changed, sent and failed unseen: the newer words replace the shown ones.
    await b.run('new', create('C'), fail, () => null, 'C');
    b.draft('new');
    await b.run('new', create('C2'), fail, () => null, 'C2');
    assert.equal(b.draft('new'), 'C2');
    b.forget('new');
    assert.equal(b.draft('new'), undefined);
  });

  it('forgets a failed title once another is made from the form that still held it', async () => {
    const { it: b } = board();
    const create = (same) => ({ ...words, action: 'create', same });
    await b.run('new', create('Alpha'), fail, () => null, 'Alpha');
    assert.deepEqual(openKept(b, 'new', 'Alpha'), { words: 'Alpha', fromKept: true });
    await b.run('new', create('Beta'), async () => {}, undefined, 'Beta');
    assert.deepEqual(openKept(b, 'new', ''), { words: '', fromKept: false });
  });

  it('keeps what is typed over the kept title, and empties it on Dismiss', async () => {
    const { it: b } = board();
    await b.run('new', { ...words, action: 'create', same: 'Alpha' }, fail, () => null, 'Alpha');
    assert.deepEqual(openKept(b, 'new', 'Other'), { words: 'Other', fromKept: false });
    assert.deepEqual(openKept(b, 'new', ''), { words: 'Alpha', fromKept: true });
    b.dismiss('new#create#Alpha');
    assert.equal(afterDismiss('Alpha ', 'new#create#Alpha'), '');
    assert.equal(afterDismiss('Other', 'new#create#Alpha'), 'Other');
    assert.deepEqual(openKept(b, 'new', ''), { words: '', fromKept: false });
  });

  it('announces a failure until it has been on a left screen or a closed sheet', async () => {
    for (const leave of [(b) => b.leaveScreen(), (b) => b.leave('t1')]) {
      const { it: b } = board();
      await b.run('t1', words, fail);
      assert.equal(b.role('t1#save'), 'alert');
      leave(b);
      assert.equal(b.role('t1#save'), undefined);
      // The same words from a new attempt are announced again.
      await b.run('t1', words, fail);
      assert.equal(b.role('t1#save'), 'alert');
    }
  });

  it('says an answer lost after a sign-out could not be confirmed, in the open form', async () => {
    const lostWords = { ...words, action: 'create', unsure: 'Could not confirm' };
    for (const [open, after] of [[true, null], [false, null], [true, paired]]) {
      const { it: b, now } = board();
      const change = held();
      let said = '';
      const done = b.run('new', lostWords, change.send, () => (open ? (text) => (said = text) : null), 'typed');
      signedOut();
      after?.();
      change.reject(new GatewayProblem(500, 'x'));
      await done;
      // In the open form, on the page without one, nowhere after a new pairing.
      const where = after ? ['', []] : open ? ['Could not confirm.', []] : ['', ['Could not confirm.']];
      assert.deepEqual([said, Object.values(now().failed)], where);
      assert.equal(b.draft('new'), !open && !after ? 'typed' : undefined);
    }
  });

  it('announces a failure once when its sheet opens', async () => {
    for (const opens of [(b) => b.draft('t1'), (b) => b.seen('t1')]) {
      const { it: b } = board();
      await b.run('t1', words, fail);
      opens(b);
      assert.equal(b.role('t1#save'), undefined);
    }
  });

  it('counts a 500 to a create as a lost answer', async () => {
    const { it: b, now } = board();
    await b.run('new', { ...words, action: 'create', unsure: 'Could not confirm' }, async () => {
      throw new GatewayProblem(500, 'x');
    });
    assert.deepEqual(Object.values(now().failed), ['Could not confirm.']);
  });

  describe('after a lost answer to a create', () => {
    const lostSend = async () => {
      throw new GatewayProblem(0, UNREACHABLE);
    };
    // `lists`: what each reading of the list gives; `null` cannot be read.
    const made = (...lists) => {
      const read = async () => {
        const next = lists.length > 1 ? lists.shift() : lists[0];
        if (next === null) throw new Error('unreadable');
        return next;
      };
      return { ...words, action: 'create', same: 'A', check: listCheck('A', 'the list', 'A|x', read) };
    };
    const old = { id: '1', content: 'A|x' };
    const fresh = { id: '2', content: 'A|x' };

    it('says it was saved when a new item is in the list, and keeps nothing', async () => {
      const { it: b, now } = board();
      let closed = 0;
      let reads = 0;
      b.watch(() => (reads += 1));
      const create = { ...made([old], [old, fresh]), lost: () => (closed += 1) };
      assert.equal(await b.run('new', create, lostSend, () => () => assert.fail('no message'), 'A'), true);
      assert.deepEqual(now(), { running: {}, failed: {}, done: '“A” is in the list now, so it was saved.' });
      assert.equal(statusText(now()), now().done);
      assert.deepEqual([b.draft('new'), closed, reads], [undefined, 1, 1]);
    });

    it('says it is not there, and keeps the words, when only the older one is', async () => {
      const { it: b, now } = board();
      await b.run('new', made([old], [old]), lostSend, () => null, 'A');
      assert.deepEqual(Object.values(now().failed), ['“A” is not in the list. You can try again.']);
      assert.equal(b.draft('new'), 'A');
    });

    it('reads the list again before the next Save, and does not send what is there', async () => {
      const { it: b, now } = board();
      await b.run('new', made([old], null), lostSend, () => null, 'A');
      assert.deepEqual(Object.values(now().failed), [
        'Could not confirm that “A” was created. Check the list before you try again.',
      ]);
      let sent = 0;
      assert.equal(await b.run('new', made([old, fresh]), async () => (sent += 1), undefined, 'A'), true);
      assert.deepEqual([sent, now().failed, b.draft('new')], [0, {}, undefined]);
      // Made again on purpose: nothing holds it back now.
      await b.run('new', made([old, fresh]), async () => (sent += 1));
      assert.equal(sent, 1);
    });

    it('sends when the reread shows it is not there', async () => {
      const { it: b } = board();
      await b.run('new', made([old], null), lostSend, () => null, 'A');
      let sent = 0;
      await b.run('new', made([old]), async () => (sent += 1), undefined, 'A');
      assert.equal(sent, 1);
    });

    it('asks once when the list cannot be read, then sends', async () => {
      const { it: b } = board();
      await b.run('new', made(null), lostSend, () => null, 'A');
      let sent = 0;
      let said = '';
      const send = async () => (sent += 1);
      assert.equal(await b.run('new', made(null), send, () => (text) => (said = text), 'A'), false);
      assert.equal(sent, 0);
      assert.match(said, /^Save anyway\? The list could not be read/);
      await b.run('new', made(null), send, undefined, 'A');
      assert.equal(sent, 1);
    });

    it('does not take another content for what was sent', async () => {
      const { it: b, now } = board();
      await b.run('new', made([old], [old, { id: '2', content: 'A|y' }]), lostSend);
      assert.deepEqual(Object.values(now().failed), ['“A” is not in the list. You can try again.']);
    });

    it('says how many new items there are', async () => {
      const { it: b, now } = board();
      await b.run('new', made([old], [old, fresh, { id: '3', content: 'A|x' }]), lostSend);
      assert.equal(now().done, '2 new items named “A” are in the list now.');
    });

    it('says the name is there, or that it could not check, when the earlier list was not read', async () => {
      for (const [after, text] of [
        [[old], '“A” is already in the list.'],
        [[], '“A” is not in the list. You can try again.'],
        [null, 'Could not confirm that “A” was created. Check the list before you try again.'],
      ]) {
        const { it: b, now } = board();
        await b.run('new', made(null, after), lostSend);
        assert.deepEqual(Object.values(now().failed), [text]);
      }
    });

    it('asks, or sends, on the next Save when the earlier list was not read', async () => {
      for (const [next, sends] of [[null, 0], [[old], 0], [[], 1]]) {
        const { it: b } = board();
        await b.run('new', made(null), lostSend);
        let sent = 0;
        await b.run('new', made(next), async () => (sent += 1));
        assert.equal(sent, sends, JSON.stringify(next));
      }
    });

    it('forgets the doubt on a sign-out', async () => {
      const { it: b } = board();
      await b.run('new', made([old], null), lostSend);
      signedOut();
      let sent = 0;
      await b.run('new', made([old, fresh]), async () => (sent += 1));
      assert.equal(sent, 1);
    });

    it('sends nothing when a new pairing came during the first read, and waits 2 s for it', async () => {
      for (const [happens, sends] of [[paired, 0], [signedOut, 1]]) {
        const { it: b, now } = board();
        let limit;
        let sent = 0;
        const read = async (readMs) => {
          limit = readMs;
          happens();
          return [];
        };
        const create = { ...words, action: 'create', check: listCheck('A', 'the list', 'A|x', read) };
        await b.run('new', create, async () => (sent += 1));
        assert.deepEqual([sent, limit, now().running], [sends, FIRST_READ_MS, {}]);
      }
    });

    it('looks for a chat among the recent chats by title and content', async () => {
      const chat = (id, title) => ({ id, title, privacy_class: 'local_only', model_id: 'qwen3-4b-local' });
      let list = [chat('1', 'Alpha')];
      stubGlobal('fetch', async () => new Response(JSON.stringify(list), { status: 200 }));
      const { it: b, now } = board();
      const send = async () => {
        list = [chat('2', 'Alpha'), ...list];
        throw new GatewayProblem(503, 'x');
      };
      await b.run('new', { ...words, action: 'create', same: 'Alpha', check: chatCheck('Alpha', 'Alpha') }, send);
      assert.equal(now().done, '“Alpha” is in your recent chats now, so it was saved.');
    });
  });

  it('closes the form of a lost answer and keeps its words for the next one', async () => {
    const lostAnswers = [
      [new GatewayProblem(0, UNREACHABLE), `Could not confirm that "A" was created. ${UNREACHABLE}`],
      [new GatewayProblem(200, 'x'), 'Could not confirm that "A" was created.'],
      [new GatewayProblem(504, 'x'), 'Could not confirm that "A" was created.'],
      [new Error('unreadable'), 'Could not confirm that "A" was created.'],
    ];
    const unsure = { ...words, action: 'create', unsure: 'Could not confirm that "A" was created' };
    for (const [error, said] of lostAnswers) {
      const { it: b, now } = board();
      let closed = 0;
      let reads = 0;
      let inSheet = 0;
      b.watch(() => (reads += 1));
      await b.run(
        'new',
        { ...unsure, lost: () => (closed += 1) },
        async () => {
          throw error;
        },
        () => () => (inSheet += 1),
        'A',
      );
      assert.deepEqual(Object.values(now().failed), [said]);
      assert.deepEqual([closed, reads, inSheet, b.draft('new')], [1, 1, 0, 'A'], said);
    }
    // A plain refusal stays with the form.
    const { it: b, now } = board();
    let inSheet = '';
    await b.run('new', { ...unsure, lost: () => assert.fail('not lost') }, async () => {
      throw new GatewayProblem(409, 'Busy');
    }, () => (text) => (inSheet = text), 'A');
    assert.equal(inSheet, 'Could not save "Digest". Busy');
    assert.deepEqual(now().failed, {});
  });

  it('says only closed sheets in the status text', async () => {
    const { it: b, now } = board();
    void b.run('t1', { running: 'one', failed: 'f' }, held().send);
    void b.run('t2', { running: 'two', failed: 'f' }, held().send);
    assert.equal(statusText(now()), '');
    b.leave('t2');
    assert.equal(statusText(now()), 'two');
  });

  it('names the failed action once, and shortens long words', () => {
    assert.equal(namedProblem(new GatewayProblem(500, 'Could not pause "X" (500)'), 'Could not pause "X"'), 'Could not pause "X" (500)');
    assert.equal(namedProblem(new GatewayProblem(409, 'Busy'), 'Could not pause "X"'), 'Could not pause "X". Busy');
    assert.equal(shortName(` ${'a'.repeat(80)} `), `${'a'.repeat(60)}…`);
    assert.equal(stillRunning('saving', 'X'), 'Still saving "X". Check the list before trying again.');
  });

  it('keeps what was typed after the form was filled', () => {
    const filled = { id: '1', prompt: 'old' };
    const saved = { id: '1', prompt: 'saved' };
    assert.equal(followDraft({ id: '1', prompt: 'typed since' }, filled, saved).prompt, 'typed since');
    assert.equal(followDraft({ id: '1', prompt: 'old' }, filled, saved).prompt, 'saved');
    assert.equal(followDraft({ id: '1', prompt: '' }, null, saved).prompt, 'saved');
  });
});

describe('layout.ts', () => {
  const androidPhone = {
    shortSide: 390,
    coarse: true,
    tauri: false,
    userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8)',
    touchPoints: 5,
  };
  const desktopWin = {
    shortSide: 480,
    coarse: true,
    tauri: false,
    userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
    touchPoints: 10,
  };

  it('prioritizes saved choice over Tauri mobile and device heuristics', () => {
    assert.equal(chooseLayout('full', { ...androidPhone, tauri: true }), 'full');
    assert.equal(chooseLayout('mobile', desktopWin), 'mobile');
    assert.equal(chooseLayout('invalid', androidPhone), 'mobile');
  });

  it('picks mobile for Tauri mobile and Android/iOS touch phones with shortSide <= 600', () => {
    assert.equal(chooseLayout(null, { ...androidPhone, tauri: true, coarse: false, shortSide: 900 }), 'mobile');
    assert.equal(chooseLayout(null, androidPhone), 'mobile');
    assert.equal(chooseLayout(null, { ...androidPhone, shortSide: 600 }), 'mobile');
    assert.equal(chooseLayout(null, { ...androidPhone, shortSide: 601 }), 'full');
    assert.equal(chooseLayout(null, { ...androidPhone, coarse: false }), 'full');
    assert.equal(
      chooseLayout(null, {
        shortSide: 390,
        coarse: true,
        tauri: false,
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
        touchPoints: 5,
      }),
      'mobile',
    );
  });

  it('keeps full layout for Windows, macOS, and Linux even on small touch screens', () => {
    assert.equal(chooseLayout(null, desktopWin), 'full');
    assert.equal(
      chooseLayout(null, {
        ...desktopWin,
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
        touchPoints: 1,
      }),
      'full',
    );
    assert.equal(
      chooseLayout(null, {
        ...desktopWin,
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64)',
        tauri: true,
      }),
      'full',
    );
  });

  it('reads choice and device info safely with mocked browser globals', () => {
    stubGlobal('localStorage', {
      getItem: (k) => (k === LAYOUT_KEY ? 'mobile' : null),
    });
    assert.equal(readChoice(), 'mobile');

    stubGlobal('localStorage', {
      getItem: () => {
        throw new Error('denied');
      },
    });
    assert.equal(readChoice(), null);

    stubGlobal('window', {
      screen: { width: 844, height: 390 },
      matchMedia: (q) => ({ matches: q === '(pointer: coarse)' }),
      __TAURI_INTERNALS__: {},
    });
    stubGlobal('navigator', {
      userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0)',
      maxTouchPoints: 5,
    });
    assert.deepEqual(readDevice(), {
      shortSide: 390,
      coarse: true,
      tauri: true,
      userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0)',
      touchPoints: 5,
    });
  });

  it('saves layout and reloads, or dispatches NOT_SWITCHED when saving fails', () => {
    const saved = new Map();
    let reloads = 0;
    const events = [];

    stubGlobal('localStorage', {
      setItem: (k, v) => saved.set(k, v),
    });
    stubGlobal('window', {
      location: { reload: () => { reloads += 1; } },
      dispatchEvent: (e) => events.push(e.type),
    });

    assert.equal(switchLayout('mobile'), true);
    assert.equal(saved.get(LAYOUT_KEY), 'mobile');
    assert.equal(reloads, 1);
    assert.deepEqual(events, []);

    stubGlobal('localStorage', {
      setItem: () => {
        throw new Error('QuotaExceededError');
      },
    });
    assert.equal(switchLayout('full'), false);
    assert.equal(reloads, 1);
    assert.deepEqual(events, [NOT_SWITCHED]);
  });
});
