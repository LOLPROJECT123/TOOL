import assert from 'node:assert/strict';
import fs from 'node:fs';
import { afterEach, describe, it } from 'node:test';
import { GatewayProblem, SIGNED_OUT, signedOut } from '../../mobile/shell/reach.ts';
import { ALL_CHATS, changeAll, changeChat, createStore, goOn, readStatus, writeSetting } from './api.ts';
import {
  chatChoice,
  everyChatText,
  cutNames,
  failureWords as words,
  headline,
  limitEndsPause,
  parseLimit,
  parseStatus,
  sourceText,
  turn,
  windowText,
  withLimit,
} from './logic.ts';

const answer = (over = {}, outlook = {}) => ({
  enabled: true,
  paused: false,
  limit_tokens: null,
  chat: { enabled: null, limit_tokens: null },
  global: { enabled: null, limit_tokens: null },
  outlook: {
    state: 'ok',
    message: 'Nothing needs tucking away yet.',
    window: { kind: 'estimated', value: 8192, source: 'engine reported', unit: 'tokens' },
    threshold: 6144,
    next_message_tokens: 10,
    ...outlook,
  },
  ...over,
});

const real = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = real;
});
const respond = (status, body) => new Response(body === undefined ? null : JSON.stringify(body), { status });

describe('reading a chat', () => {
  it('keeps the gateway words and says how sure the window is', () => {
    const s = parseStatus(answer());
    assert.equal(s.message, 'Nothing needs tucking away yet.');
    assert.equal(windowText(s.window), "The model's window is about 8,192 tokens (estimated, engine reported).");
    const exact = parseStatus(answer({}, { window: { kind: 'exact', value: 100, unit: 'tokens' } }));
    assert.equal(windowText(exact.window), "The model's window is 100 tokens (exact).");
    const none = parseStatus(answer({}, { window: { kind: 'unknown', unit: 'tokens' }, threshold: null }));
    assert.equal(windowText(none.window), "The model's window size is unknown.");
    assert.equal(none.threshold, null);
  });

  it('takes an unclear answer as an error, never as off or 0', () => {
    const bad = [
      null,
      {},
      answer({ enabled: 'true' }),
      answer({ paused: undefined }),
      answer({ chat: {} }),
      answer({ global: {} }),
      answer({ chat: { enabled: null, limit_tokens: 0 } }),
      answer({}, { state: 'new_state' }),
      answer({}, { message: '' }),
      answer({}, { window: { kind: 'estimated', unit: 'tokens' } }),
      answer({}, { window: { kind: 'exact', value: null, unit: 'tokens' } }),
      answer({}, { window: { kind: 'exact', value: 0, unit: 'tokens' } }),
      answer({}, { threshold: 'x' }),
    ];
    for (const b of bad) assert.throws(() => parseStatus(b), JSON.stringify(b));
  });

  it('names the model of the next message and fails on an unreadable answer', async () => {
    let asked;
    globalThis.fetch = async (url) => {
      asked = url;
      return respond(200, answer());
    };
    await readStatus('a/b', { provider: 'ollama', model_id: 'q 4' });
    assert.equal(asked, '/api/sessions/a%2Fb/autocompact?provider=ollama&model_id=q+4');
    globalThis.fetch = async () => respond(200, { enabled: true });
    await assert.rejects(readStatus('a'), { message: 'Could not read the compaction settings from Harness.' });
  });
});

describe('saving', () => {
  it('always sends both fields, so one does not clear the other', () => {
    const own = { enabled: false, limit_tokens: 500 };
    assert.deepEqual(turn(own, true), { enabled: true, limit_tokens: 500 });
    assert.deepEqual(turn(own, null), { enabled: null, limit_tokens: 500 });
    assert.deepEqual(withLimit(own, null), { enabled: false, limit_tokens: null });
    assert.deepEqual(withLimit({ enabled: null, limit_tokens: null }, 9), { enabled: null, limit_tokens: 9 });
  });

  it('reads a limit or refuses it, and empty means none', () => {
    assert.equal(parseLimit('  '), null);
    assert.equal(parseLimit('5000'), 5000);
    for (const t of ['0', '-1', '1.5', '10000001', 'abc', '1e3']) assert.equal(parseLimit(t), undefined);
  });

  it('takes an empty answer as saved and says why a refusal happened', async () => {
    const sent = [];
    globalThis.fetch = async (url, init) => {
      sent.push([url, init.method, JSON.parse(init.body)]);
      return respond(204);
    };
    await writeSetting('s', { enabled: true, limit_tokens: null });
    await writeSetting(ALL_CHATS, { enabled: false, limit_tokens: 7 });
    assert.deepEqual(sent, [
      ['/api/sessions/s/autocompact', 'PUT', { enabled: true, limit_tokens: null }],
      ['/api/autocompact', 'PUT', { enabled: false, limit_tokens: 7 }],
    ]);
    globalThis.fetch = async () => respond(400, { error: 'limit_tokens must be between 1 and 10000000.' });
    await assert.rejects(writeSetting('s', {}), { message: 'limit_tokens must be between 1 and 10000000.' });
  });

  it('runs one save per chat and keeps the chats apart', async () => {
    let release;
    const store = createStore();
    const seen = [];
    const open = (sid) =>
      store.view(sid, { failed: (t) => seen.push([sid, t]), again: () => void seen.push([sid, 'again']) });
    const leaveA = open('a');
    let sent = 0;
    const change = () => new Promise((_, reject) => ((release = reject), (sent += 1)));
    const first = store.save('a', words('turnOff', '"A"'), change);
    assert.equal(await store.save('a', words('turnOn', '"A"'), change), false);
    assert.equal(sent, 1);
    // The panel of chat A closes and chat B's opens while A is being saved.
    leaveA();
    open('b');
    assert.ok(store.snapshot().running.a);
    assert.equal(store.snapshot().running.b, undefined);
    release(new Error('No.'));
    assert.equal(await first, false);
    assert.deepEqual(seen, []);
    assert.equal(store.snapshot().failed['a#choice'], 'Could not turn off shortening for "A". No.');
    store.dismiss('a#choice');
    assert.deepEqual(store.snapshot().failed, {});
  });

  it('leaves a failure for the page once its panel was closed, also when reopened', async () => {
    let release;
    const store = createStore();
    const seen = [];
    const leave = store.view('a', { failed: () => seen.push('old'), again: () => {} });
    const saving = store.save('a', words('turnOn', '"A"'), () => new Promise((_, reject) => (release = reject)));
    leave();
    store.view('a', { failed: (t) => seen.push(t), again: () => void seen.push('again') });
    release(new Error('No.'));
    await saving;
    assert.deepEqual(seen, ['again']);
    assert.deepEqual(Object.keys(store.snapshot().failed), ['a#choice']);
  });

  it('keeps a failure per action, until that action works or it is dismissed', async () => {
    const store = createStore();
    const no = async () => Promise.reject(new Error('No.'));
    await store.save('a', words('turnOff', '"A"'), no);
    await store.save('a', words('limit', '"A"'), no);
    assert.deepEqual(Object.keys(store.snapshot().failed), ['a#choice', 'a#limit']);
    await store.save('a', words('turnOn', '"A"'), async () => {});
    assert.deepEqual(Object.keys(store.snapshot().failed), ['a#limit']);
    store.dismiss('a#limit');
    assert.deepEqual(store.snapshot().failed, {});
  });

  it('keeps a failure that is a 401 over the sign-out it brought', async () => {
    const store = createStore();
    await store.save('a', words('limit', '"A"'), async () => {
      signedOut();
      throw new GatewayProblem(401, SIGNED_OUT);
    });
    assert.equal(store.snapshot().failed['a#limit'], 'Could not save the shortening limit for "A". Not signed in.');
    // Also when it is the second save of "Go on" that is refused.
    let puts = 0;
    globalThis.fetch = async (url, init) => {
      if (init?.method !== 'PUT') return respond(200, answer({ paused: true, chat: { enabled: null, limit_tokens: null } }));
      if ((puts += 1) === 1) return respond(204);
      signedOut();
      return respond(401, {});
    };
    await store.save('a', words('goOn', '"A"'), () => goOn('a', '"A"'));
    assert.match(store.snapshot().failed['a#goOn'], /^Shortening goes on for "A".* Not signed in\.$/);
  });

  it('forgets typed limits and failures on sign-out', async () => {
    const store = createStore();
    store.drafts.set('a', '5');
    await store.save('a', words('limit', '"A"'), async () => Promise.reject(new Error('No.')));
    signedOut();
    assert.deepEqual([store.drafts.size, store.snapshot().failed], [0, {}]);
  });

  it('shows the outcome of the setting for all chats in whichever panel is open', async () => {
    const releases = [];
    const change = () => new Promise((_, reject) => releases.push(reject));
    const store = createStore();
    const seen = [];
    const open = (sid) => store.view(sid, { failed: (t) => seen.push(t), again: () => void seen.push(`again ${sid}`) });
    const leaveA = open('a');
    const saving = store.save(ALL_CHATS, words('turnOff', 'all chats'), change);
    leaveA();
    const leaveB = open('b');
    releases.shift()(new Error('No.'));
    await saving;
    assert.deepEqual(seen, ['again b']);
    assert.equal(store.snapshot().failed['#choice'], 'Could not turn off shortening for all chats. No.');
    // A panel that stayed open is told.
    const told = store.save(ALL_CHATS, words('turnOff', 'all chats'), change);
    releases.shift()(new Error('No.'));
    await told;
    assert.deepEqual(seen.slice(1), ['again b', 'Could not turn off shortening for all chats. No.']);
    // With no panel open it stays for the page.
    leaveB();
    const later = store.save(ALL_CHATS, words('turnOn', 'all chats'), change);
    releases.shift()(new Error('No.'));
    await later;
    assert.equal(store.snapshot().failed['#choice'], 'Could not turn on shortening for all chats. No.');
  });

  it('stays busy until the chat has been read again, after success and failure', async () => {
    for (const change of [async () => {}, async () => Promise.reject(new Error('No.'))]) {
      const store = createStore();
      let arrived;
      store.view('a', { failed: () => {}, again: () => new Promise((r) => (arrived = r)) });
      const saving = store.save('a', words('turnOff', '"A"'), change);
      await new Promise((r) => setTimeout(r, 0));
      assert.ok(store.snapshot().running.a);
      assert.equal(await store.save('a', words('limit', '"A"'), async () => assert.fail('sent')), false);
      arrived();
      await saving;
      assert.equal(store.snapshot().running.a, undefined);
    }
  });

  it('takes a save without a proven refusal as lost, and a failed read before it as not sent', async () => {
    for (const [status, begins] of [[500, 'Could not confirm that'], [502, 'Could not confirm that'], [429, 'Could not confirm that'], [409, 'Could not turn off'], [403, 'Could not turn off']]) {
      const store = createStore();
      globalThis.fetch = async (url, init) =>
        init?.method === 'PUT' ? respond(status, {}) : respond(200, { enabled: null, limit_tokens: null });
      await store.save(ALL_CHATS, words('turnOff', 'all chats'), () => changeAll((row) => turn(row, false)));
      assert.ok(store.snapshot().failed['#choice'].startsWith(begins), String(status));
    }
    const store = createStore();
    globalThis.fetch = async () => {
      throw new TypeError('gone');
    };
    await store.save(ALL_CHATS, words('turnOff', 'all chats'), () => changeAll((row) => turn(row, false)));
    assert.match(store.snapshot().failed['#choice'], /^Could not turn off /);
  });

  it('says a lost answer is not confirmed, and a refusal that it did not happen', async () => {
    const store = createStore();
    let put = () => Promise.reject(new TypeError('gone'));
    globalThis.fetch = (url, init) => (init?.method === 'PUT' ? put() : Promise.resolve(respond(200, { enabled: null, limit_tokens: null })));
    const save = () => store.save(ALL_CHATS, words('turnOff', 'all chats'), () => changeAll((row) => turn(row, false)));
    await save();
    assert.equal(store.snapshot().failed['#choice'], "Could not confirm that shortening was turned off for all chats. Can't reach Harness.");
    put = async () => respond(409, { error: 'No.' });
    await save();
    assert.equal(store.snapshot().failed['#choice'], 'Could not turn off shortening for all chats. No.');
  });
});

/** A gateway with one chat's row, so that what was saved can be read. */
function gateway(chat, over = {}) {
  const g = { chat, all: { enabled: null, limit_tokens: null }, paused: false, puts: [], refuse: () => false, ...over };
  globalThis.fetch = async (url, init) => {
    const whole = url === '/api/autocompact';
    if (init?.method !== 'PUT') {
      if (whole) return respond(200, g.all);
      return respond(200, answer({ chat: g.chat, global: g.all, paused: g.paused, enabled: g.chat.enabled ?? g.all.enabled ?? true }));
    }
    const row = JSON.parse(init.body);
    if (g.refuse(g.puts.length)) return respond(500, { error: 'No.' });
    g.puts.push(row);
    if (whole) g.all = row;
    else {
      g.chat = row;
      if (row.enabled === true) g.paused = false;
    }
    return respond(204);
  };
  return g;
}

describe('a change made from what is saved now', () => {
  const stale = { paused: false, own: { enabled: null, limit_tokens: null } };

  it('does not turn on again what was turned off, or drop the limit', async () => {
    // Saved since the panel was drawn: off, with a limit.
    const g = gateway({ enabled: false, limit_tokens: 700 });
    await changeChat('a', stale, (row) => withLimit(row, 900));
    await changeChat('a', stale, (row) => turn(row, true));
    assert.deepEqual(g.puts, [
      { enabled: false, limit_tokens: 900 },
      { enabled: true, limit_tokens: 900 },
    ]);
    g.all = { enabled: false, limit_tokens: 50 };
    await changeAll((row) => turn(row, true));
    assert.deepEqual(g.all, { enabled: true, limit_tokens: 50 });
  });

  it('sends nothing when a pause appeared that the panel did not show', async () => {
    // With and without a choice of the chat's own.
    for (const enabled of [true, null]) {
      const g = gateway({ enabled, limit_tokens: null }, { paused: true });
      await assert.rejects(changeChat('a', stale, (row) => withLimit(row, 5)), /put back in the meantime, so nothing was changed/);
      assert.deepEqual(g.puts, []);
      await changeChat('a', { paused: true, own: g.chat }, (row) => turn(row, false));
      assert.equal(g.puts.length, 1);
    }
  });

  it('goes on and leaves a chat as in all chats without a choice of its own', async () => {
    const g = gateway({ enabled: null, limit_tokens: 700 }, { paused: true });
    await goOn('a', '"A"');
    assert.deepEqual(g.puts, [
      { enabled: true, limit_tokens: 700 },
      { enabled: null, limit_tokens: 700 },
    ]);
    assert.equal(g.paused, false);
    const own = gateway({ enabled: true, limit_tokens: null }, { paused: true });
    await goOn('a', '"A"');
    assert.deepEqual(own.puts, [{ enabled: true, limit_tokens: null }]);
  });

  it('does not go on where there is no pause or it was turned off', async () => {
    const none = gateway({ enabled: null, limit_tokens: null });
    await goOn('a', '"A"');
    const off = gateway({ enabled: false, limit_tokens: null }, { paused: true });
    await assert.rejects(goOn('a', '"A"'), /turned off in the meantime/);
    assert.deepEqual([none.puts, off.puts], [[], []]);
  });

  it('says when the chat could not be put back to "As in all chats"', async () => {
    gateway({ enabled: null, limit_tokens: null }, { paused: true, refuse: (n) => n === 1 });
    const store = createStore();
    await store.save('a', words('goOn', '"A"'), () => goOn('a', '"A"'));
    assert.match(store.snapshot().failed['a#goOn'], /^Shortening goes on for "A", but that chat may now have its own choice "On".* No\.$/);
  });
});

describe('words', () => {
  it('says paused, off and on, and whose choice it is', () => {
    assert.equal(headline({ enabled: true, paused: true }), 'Paused for this chat.');
    assert.equal(headline({ enabled: false, paused: false }), 'Off for this chat.');
    assert.equal(headline({ enabled: true, paused: false }), 'On for this chat.');
    const row = (enabled) => ({ enabled, limit_tokens: null });
    assert.match(sourceText({ own: row(false), all: row(true) }), /this chat's own choice/);
    assert.match(sourceText({ own: row(null), all: row(false) }), /setting for all chats/);
    assert.match(sourceText({ own: row(null), all: row(null) }), /usual setting: on/);
    assert.equal(sourceText({ own: row(true), all: row(null), paused: true }), 'Because you put messages back.');
    assert.deepEqual([row(null), row(true), row(false)].map(chatChoice), ['all', 'on', 'off']);
  });

  it('says when another limit or the pause is involved', () => {
    assert.equal(everyChatText({ all: { limit_tokens: null } }), null);
    assert.match(everyChatText({ all: { limit_tokens: 5 } }), /5 tokens for all chats/);
    assert.equal(limitEndsPause({ paused: true, own: { enabled: true } }), true);
    assert.equal(limitEndsPause({ paused: true, own: { enabled: null } }), false);
  });

  it('keeps the panel honest and the other chat out', () => {
    const panel = fs.readFileSync(new URL('./AutoCompactPanel.tsx', import.meta.url), 'utf8');
    assert.match(panel, /on the computer running Harness, without a model, and can be put back, the newest\s+round first\. Nothing is deleted\. Pinned messages stay whole/);
    assert.match(panel, /keeps what is already tucked away/);
    assert.match(panel, /'As in all chats'/);
    // Busy buttons keep the focus, and only a saved limit leaves the field.
    assert.doesNotMatch(panel, /\sdisabled=\{/);
    assert.match(panel, /aria-disabled=\{busy\}/);
    assert.match(panel, /if \(await saveChat\('limit'/);
    assert.match(panel, /useState<string \| null>\(\(\) => store\.drafts\.get\(sid\) \?\? null\)/);
    assert.match(panel, /Saving a limit also ends the pause\.[^]*?Save limit/);
    const home = fs.readFileSync(new URL('../../mobile/home/HomeScreen.tsx', import.meta.url), 'utf8');
    assert.match(home, /compactFor !== null && compactFor === chatId/);
    assert.match(home, /key=\{compactFor\}/);
    assert.match(home, /<AutoCompactNotices \/>/);
    // Dismiss takes the key the failure is listed under (chat#action).
    assert.match(panel, /store\.dismiss\(key\);/);
    assert.match(panel, /<Failures of=\{Object\.entries\(failed\)\} \/>/);
    assert.match(panel, /<Failures of=\{\[\.\.\.failuresFor\(changes, sid\), \.\.\.failuresFor\(changes, ALL_CHATS\)\]\} \/>/);
  });

  it('keeps touch targets at 44 px', () => {
    const css = fs.readFileSync(new URL('./autocompact.css', import.meta.url), 'utf8');
    for (const rule of ['.ac-button {', '.ac-form input {']) {
      const block = css.slice(css.indexOf(rule), css.indexOf('}', css.indexOf(rule)));
      assert.match(block, /min-height: 44px/);
    }
    // The notice on the page gives way, so the message box stays whole.
    assert.match(css, /\.m-main:has\(> \.ac-notice\) > \.m-lockline \{ flex-shrink: 100; \}/);
    assert.match(css, /p\.ac-problem\.ac-notice \{[^}]*flex: 0 100 auto;[^}]*max-height: 20dvh;[^}]*overflow-y: auto;/);
    // Dismiss beside the words, in sight while they scroll; one whole line shown.
    assert.match(css, /\.ac-dismiss \{[^}]*position: sticky;\s+top: 0;\s+flex: none;\s+width: 44px;\s+height: 44px;/);
    assert.match(css, /\.ac-notice > \.ac-words \{ flex: 1; min-width: 0; \}/);
    const panel = fs.readFileSync(new URL('./AutoCompactPanel.tsx', import.meta.url), 'utf8');
    assert.match(panel, /className="ac-dismiss"\s+aria-label="Dismiss"/);
    assert.match(panel, /focusAfter\(e\.currentTarget\);\s+store\.dismiss\(key\);/);
    assert.match(css, /p\.ac-problem\.ac-notice \{[^}]*line-height: 1\.5;\s+min-height: max\(44px, 1\.5em\);/);
  });

  it('cuts a long chat name for the eye and reads it out whole', () => {
    const said = 'Could not turn off shortening for "A chat with a rather long name". No.';
    assert.equal(cutNames(said), 'Could not turn off shortening for "A chat with a rathe…". No.');
    assert.equal(cutNames('choose "As in all chats" again'), 'choose "As in all chats" again');
    assert.equal(cutNames('for "Exactly twenty chars"'), 'for "Exactly twenty chars"');
    const panel = fs.readFileSync(new URL('./AutoCompactPanel.tsx', import.meta.url), 'utf8');
    assert.match(panel, /<span aria-hidden="true">\{cutNames\(text\)\}<\/span>\s+<span className="ac-full">\{text\}<\/span>/);
    assert.match(panel, /const name = `"\$\{chatName\}"`;/);
  });
});
