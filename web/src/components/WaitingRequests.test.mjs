// The waiting requests against a stand-in gateway.

import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { WaitingRequests } = await import('./WaitingRequests.tsx');
const { shownParts, LISTED } = await import('./waitingText.ts');

const lost = () => Promise.reject(new TypeError('lost'));
const later = (s = 300) => new Date(Date.now() + s * 1000).toISOString();
const row = (more) => ({
  id: 'a1',
  session_id: 's1',
  action_summary: 'shell_exec (WorkspaceWrite): rm -rf build',
  risk_level: 'high',
  code: 'ABCD1234',
  status: 'pending',
  expires_at: later(),
  requested_by: 'agent:coder',
  ...more,
});
const two = () => [row(), row({ id: 'a2', code: 'ZZZZ9999', action_summary: 'shell_exec (WorkspaceWrite): make' })];
const card = (id, more) => ({ id, payload_hash: `hash-${id}`, workspace: 'work', session: { title: 'Tidy up' }, ...more });
const cards = () => ({ approvals: [card('a1'), card('a2')] });
const ended = (status, id = 'a1') => ({ ok: true, approval: { id, status } });

const mounted = [];
afterEach(() => mounted.splice(0).forEach((s) => s.unmount()));

async function open(rows, more = {}, props = {}) {
  const sent = [];
  gateway({
    'GET /api/approvals': typeof rows === 'function' ? rows : () => rows,
    'GET /api/phone/approvals': cards,
    ...more,
  });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (init?.method) sent.push([init.method, input, JSON.parse(init.body)]);
    return real(input, init);
  };
  const screen = mount(WaitingRequests, { every: 60_000, settle: 0, ...props });
  mounted.push(screen);
  await until(screen, (tree) => !words(tree).includes('Reading the waiting requests…'));
  return Object.assign(screen, { sent });
}

const press = async (screen, label, event) => {
  button(await screen.settle(), label).props.onClick(event);
  return screen.settle();
};
const has = (tree, label) => elements(tree).some((e) => e.type === 'button' && words(e).trim() === label);
const items = (tree) => elements(tree).filter((e) => e.type === 'li');
const DECIDE = 'POST /api/inbox/cards/a1/decide';
const wait = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * Draws the screen until `there` holds for it, and returns it. For what has to
 * happen: a busy machine takes longer, and only 5 seconds is too long.
 */
async function until(screen, there) {
  for (const end = Date.now() + 5000; ; await wait(5)) {
    const tree = await screen.settle();
    if (there(tree)) return tree;
    assert.ok(Date.now() < end, `not seen in 5 s. On the screen: ${words(tree)}`);
  }
}
const says = (screen, pattern) => until(screen, (tree) => pattern.test(words(tree)));

/** The clock the page times presses by. It stands until the test moves it on. */
function pressClock(t) {
  let now = performance.now();
  t.mock.method(performance, 'now', () => now);
  return (ms) => (now += ms);
}

/** Lets `ms` pass, drawing the screen as it goes. For what must not happen. */
async function pass(screen, ms) {
  for (const end = Date.now() + ms; Date.now() < end; ) {
    await wait(5);
    await screen.settle();
  }
}

/** Requests to `url` are never answered: they end only when given up. */
function neverAnswer(url) {
  const stand = globalThis.fetch;
  globalThis.fetch = (input, init) =>
    input === url
      ? new Promise((_, fail) => init?.signal?.addEventListener('abort', () => fail(init.signal.reason)))
      : stand(input, init);
}

describe('what is shown of a request', () => {
  it('is who asks, the whole text, chat, folder, risk and the time left', async () => {
    const long = `shell_exec (WorkspaceWrite): echo ${'x'.repeat(5000)} END`;
    const screen = await open([row({ action_summary: long })]);
    const lines = elements(screen.tree).filter((e) => e.type === 'p').map((e) => words(e));
    assert.ok(lines.some((l) => /^Asked by agent:coder · time left: (5:00|4:\d\d)$/.test(l)), lines.join('|'));
    for (const line of ['Chat: Tidy up', 'Folder: work', 'Risk: high']) assert.ok(lines.includes(line), lines.join('|'));
    assert.ok(words(screen.tree).includes(long));
    assert.doesNotMatch(words(screen.tree), /ABCD1234/);
  });

  it('is written left to right whatever it holds, with what would not show marked', async () => {
    const screen = await open([row({ action_summary: 'echo \u202Eabc' })]);
    const pre = elements(screen.tree).find((e) => e.type === 'pre');
    assert.equal(pre.props.style.direction, 'ltr');
    assert.equal(pre.props.style.unicodeBidi, 'bidi-override');
    assert.equal(words(pre), 'echo ⟨U+202E⟩abc');
    const parts = shownParts('a\nb\tc\u200Bd\u00A0e  ');
    assert.deepEqual(parts.filter((p) => p.mark).map((p) => p.text), ['↵', '⇥', '⟨U+200B⟩', '⟨U+00A0⟩', '␠␠']);
    assert.ok(shownParts('plain ⟨U+200B⟩ ↵').every((p) => !p.mark));
  });

  it('says when not all of it is stored', async () => {
    const screen = await open([row({ action_summary: 'file_write (WorkspaceWrite): a.txt [12 bytes]' })]);
    assert.match(words(screen.tree), /Not all of it is stored/);
  });

  it('offers no approval of the owner’s own command, which takes the code', async () => {
    const own = await open([row({ requested_by: 'owner' })]);
    assert.ok(!has(own.tree, 'Approve…'));
    assert.ok(has(own.tree, 'Show code') && has(own.tree, 'Deny…'));
    assert.match(words(own.tree), /enter it in the terminal next to your command\. If you didn't send this, deny it\./);
    const agents = await open([row()]);
    assert.ok(has(agents.tree, 'Approve…'));
    assert.doesNotMatch(words(agents.tree), /in the terminal/);
  });

  it('for another page’s request offers approval and says where to go on', async () => {
    for (const session_id of ['pr-feedback', 'egress-manifest']) {
      const screen = await open([row({ session_id, requested_by: 'owner', action_summary: 'PR feedback: x' })], {
        [DECIDE]: () => ended('approved'),
      });
      assert.doesNotMatch(words(screen.tree), /in the terminal/);
      await press(screen, 'Approve…');
      const tree = await press(screen, 'Yes, approve it');
      assert.match(words(tree), /Approved\. It is not carried out yet: continue where you asked for it\./);
      assert.doesNotMatch(words(tree), /send it again/);
    }
  });

  it('offers no approval of a change proposal, and calls it that', async () => {
    const screen = await open([row({ risk_level: 'openspec', requested_by: 'owner' })]);
    assert.ok(!has(screen.tree, 'Approve…'));
    assert.ok(has(screen.tree, 'Deny…'));
    assert.match(words(screen.tree), /Kind: change proposal/);
    assert.match(words(screen.tree), /Change proposals/);
    assert.doesNotMatch(words(screen.tree), /openspec|in the terminal/);
  });
});

describe('a code', () => {
  it('is shown for one request at a time, when asked for, and hidden again', async () => {
    const screen = await open(two());
    assert.doesNotMatch(words(screen.tree), /ABCD1234|ZZZZ9999/);
    let tree = await press(screen, 'Show code');
    assert.match(words(tree), /ABCD1234/);
    assert.doesNotMatch(words(tree), /ZZZZ9999/);
    tree = await press(screen, 'Hide code');
    assert.doesNotMatch(words(tree), /ABCD1234/);
  });

  it('stays with its request when the list comes in another order', async () => {
    let turned = false;
    const screen = await open(() => (turned ? two().reverse() : two()), {}, { every: 30 });
    await press(screen, 'Show code');
    turned = true;
    const tree = await until(screen, (t) => /make/.test(words(items(t)[0])));
    const [first, second] = items(tree);
    assert.match(words(first), /make/);
    assert.doesNotMatch(words(first), /ABCD1234|ZZZZ9999/);
    assert.match(words(second), /rm -rf build.*ABCD1234/s);
  });

  it('is copied when asked for, and “Copied.” stands beside its own request only', async () => {
    const copied = [];
    let works = true;
    Object.defineProperty(globalThis.navigator, 'clipboard', {
      configurable: true,
      value: { writeText: async (t) => (works ? void copied.push(t) : Promise.reject(new Error('no'))) },
    });
    const screen = await open(two());
    await press(screen, 'Show code');
    assert.match(words(await press(screen, 'Copy')), /Copied\./);
    assert.deepEqual(copied, ['ABCD1234']);
    button(items(await screen.settle())[1], 'Show code').props.onClick();
    assert.doesNotMatch(words(await screen.settle()), /Copied\./);
    works = false;
    assert.match(words(await press(screen, 'Copy')), /Could not copy it/);
  });

  it('is hidden when the page is left', async () => {
    let left;
    const was = globalThis.document.addEventListener;
    globalThis.document.addEventListener = (name, f) => name === 'visibilitychange' && (left = f);
    try {
      const screen = await open([row()]);
      await press(screen, 'Show code');
      globalThis.document.visibilityState = 'hidden';
      left();
      assert.doesNotMatch(words(await screen.settle()), /ABCD1234/);
    } finally {
      globalThis.document.addEventListener = was;
      globalThis.document.visibilityState = 'visible';
    }
  });

  it('goes with its request when the time is over, and is never stored', async (t) => {
    const kept = [];
    const was = globalThis.localStorage.setItem;
    globalThis.localStorage.setItem = (...a) => kept.push(a);
    try {
      const screen = await open([row()]);
      assert.match(words(await press(screen, 'Show code')), /ABCD1234/);
      // The request's time is over when the test says so.
      const now = Date.now;
      t.mock.method(Date, 'now', () => now() + 301_000);
      const tree = await says(screen, /Nothing is waiting\./);
      assert.doesNotMatch(words(tree), /ABCD1234|rm -rf/);
      assert.deepEqual(kept, []);
    } finally {
      globalThis.localStorage.setItem = was;
    }
  });
});

describe('a decision', () => {
  it('takes a second press that names the request, and is sent once', async () => {
    const answerLater = held();
    let decided = false;
    const screen = await open(() => (decided ? [] : [row()]), { [DECIDE]: () => ((decided = true), answerLater.promise) });
    assert.ok(elements(screen.tree).every((e) => !e.props.autoFocus && !e.props.onKeyDown));
    let tree = await press(screen, 'Approve…');
    assert.deepEqual(screen.sent, []);
    assert.match(words(tree), /Approve the request from agent:coder, risk high: shell_exec \(WorkspaceWrite\): rm -rf build/);
    assert.equal(button(tree, 'Go back').props.autoFocus, true);
    assert.ok(!button(tree, 'Yes, approve it').props.autoFocus);
    const yes = button(tree, 'Yes, approve it').props.onClick;
    yes();
    yes();
    assert.match(words(await screen.settle()), /Sending…/);
    answerLater.give(ended('approved'));
    tree = await screen.settle();
    assert.deepEqual(screen.sent, [
      ['POST', '/api/inbox/cards/a1/decide', { payload_hash: 'hash-a1', code: 'ABCD1234', decision: 'approved' }],
    ]);
    assert.match(words(tree), /rm -rf build: Approved\. Nothing runs from this page: the agent has to send it again\./);
    assert.doesNotMatch(words(tree), /no longer waits|Sending/);
  });

  it('is not answered by a double click, nor by a press just after the question opens', async (t) => {
    const moveOn = pressClock(t);
    const screen = await open([row()], {}, { settle: 60 });
    let tree = await press(screen, 'Approve…');
    // The opening button stays, so the question can't take its place.
    assert.equal(button(tree, 'Approve…').props.disabled, true);
    const all = elements(tree).filter((e) => e.type === 'button').map((e) => words(e).trim());
    assert.ok(all.indexOf('Approve…') < all.indexOf('Yes, approve it'));
    await press(screen, 'Yes, approve it', { detail: 1 });
    moveOn(80);
    await press(screen, 'Yes, approve it', { detail: 2 });
    assert.deepEqual(screen.sent, []);
    await press(screen, 'Yes, approve it', { detail: 1 });
    assert.equal(screen.sent.length, 1);
  });

  it('waits again after the list changed under an open question', async (t) => {
    const moveOn = pressClock(t);
    let more = false;
    const screen = await open(() => (more ? two() : [row()]), {}, { every: 30, settle: 200 });
    await press(screen, 'Approve…');
    moveOn(260);
    more = true;
    await until(screen, (tree) => items(tree).length === 2);
    await press(screen, 'Yes, approve it', { detail: 1 });
    assert.deepEqual(screen.sent, []);
    moveOn(260);
    await press(screen, 'Yes, approve it', { detail: 1 });
    assert.equal(screen.sent.length, 1);
  });

  it('stops saying “Sending…” as soon as the result is there', async () => {
    const next = held();
    let decided = false;
    const screen = await open(() => (decided ? next.promise : [row()]), { [DECIDE]: () => ((decided = true), ended('denied')) });
    await press(screen, 'Deny…');
    const text = words(await press(screen, 'Yes, deny it'));
    assert.match(text, /rm -rf build: Denied\./);
    assert.doesNotMatch(text, /Sending/);
    next.give([]);
  });

  it('announces only the newest result, and the results can be cleared', async () => {
    let gone = false;
    const screen = await open(() => (gone ? [] : two()), {}, { every: 30 });
    gone = true;
    let tree = await says(screen, /make: no longer waits/);
    const live = elements(tree).filter((e) => e.props.role === 'status').map((e) => words(e));
    assert.equal(live.filter((t) => /no longer waits/.test(t)).length, 1);
    assert.equal(live.filter((t) => /rm -rf build/.test(t)).length, 0);
    assert.match(words(tree), /rm -rf build: no longer waits.*/);
    tree = await press(screen, 'Clear');
    assert.doesNotMatch(words(tree), /no longer waits/);
    assert.ok(!has(tree, 'Clear'));
  });

  it('is called done only when the answer is about this request and this press', async () => {
    for (const reply of [
      () => ended('approved', 'a2'),
      () => ended('denied'),
      () => ({ ok: true }),
      lost,
      () => answer(500, {}),
    ]) {
      const screen = await open([row()], { [DECIDE]: reply });
      await press(screen, 'Approve…');
      const text = words(await press(screen, 'Yes, approve it'));
      assert.match(text, /rm -rf build: Could not confirm that it was approved\./);
      assert.doesNotMatch(text, /build: Approved|build: Denied/);
    }
  });

  it('that gets no answer in time is not confirmed', async () => {
    const screen = await open([row()], {}, { limit: 40 });
    neverAnswer('/api/inbox/cards/a1/decide');
    await press(screen, 'Deny…');
    await press(screen, 'Yes, deny it');
    await says(screen, /Could not confirm that it was denied\./);
  });

  it('that is refused says why in this page’s words', async () => {
    for (const [error, said] of [
      ['Card keyed payload hash mismatch; submission refused.', /not the request that was listed/],
      ['Pending approval card not found.', /no longer waits/],
      ['Inbox card has expired.', /has expired\. Nothing was decided/],
      ['Approval redemption is temporarily locked out (retry after 60s).', /locked for some minutes/],
      ['Approval code is bound to a different session/action.', /belongs to another request/],
      ['Invalid, expired, or already-used approval code.', /code was not accepted/],
    ]) {
      const screen = await open([row()], { [DECIDE]: () => answer(400, { error }) });
      await press(screen, 'Approve…');
      assert.match(words(await press(screen, 'Yes, approve it')), said);
    }
  });

  it('keeps every earlier result, each with its request', async () => {
    let gone = false;
    const screen = await open(() => (gone ? [] : two()), { [DECIDE]: lost }, { every: 30 });
    await press(screen, 'Deny…');
    button(items(await screen.settle())[0], 'Yes, deny it').props.onClick();
    // The list is read after the answer; only then can another request be decided.
    await until(screen, (tree) => !button(items(tree)[0], 'Deny…').props.disabled);
    gone = true;
    const text = words(await says(screen, /make: no longer waits here/));
    assert.match(text, /rm -rf build: Could not confirm/);
    assert.match(text, /rm -rf build: no longer waits here/);
    assert.match(text, /make: no longer waits here/);
  });

  it('is not offered for a request that changed while it was being confirmed', async () => {
    let changed = false;
    const screen = await open(() => [row(changed ? { action_summary: 'shell_exec (WorkspaceWrite): other' } : {})], {}, { every: 40 });
    await press(screen, 'Approve…');
    await until(screen, (tree) => has(tree, 'Yes, approve it'));
    changed = true;
    const tree = await says(screen, /This request has changed\. Nothing was decided\./);
    assert.ok(!has(tree, 'Yes, approve it'));
  });
});

describe('the keyboard', () => {
  /** Draws the element with `label` (or of `type`) again and says whether it took the focus. */
  const takes = (tree, pick) => {
    let taken = false;
    pick(tree).props.ref({ focus: () => (taken = true) });
    return taken;
  };
  const heading = (tree) => elements(tree).find((e) => e.type === 'h4');

  it('returns to the button that matches what was pressed', async () => {
    const screen = await open([row()]);
    let tree = await press(screen, 'Show code');
    assert.ok(takes(tree, (t) => button(t, 'Hide code')));
    tree = await press(screen, 'Hide code');
    assert.ok(takes(tree, (t) => button(t, 'Show code')));
    for (const label of ['Approve…', 'Deny…']) {
      await press(screen, label);
      tree = await press(screen, 'Go back');
      assert.ok(takes(tree, (t) => button(t, label)), label);
    }
  });

  it('goes to the heading after a decision', async () => {
    const screen = await open([row()], { [DECIDE]: () => ended('denied') });
    await press(screen, 'Deny…');
    const tree = await press(screen, 'Yes, deny it');
    assert.ok(takes(tree, heading));
  });
});

describe('the list', () => {
  it('says that a listed request is gone, and which', async () => {
    let denied = false;
    const screen = await open(() => [row(denied ? { status: 'denied' } : {})], {}, { every: 40 });
    denied = true;
    await says(screen, /rm -rf build: no longer waits here/);
  });

  it('is never called empty when it cannot be read', async () => {
    for (const reply of [
      lost,
      () => answer(500, {}),
      () => ({}),
      () => [{ id: 'a1' }],
      () => [row({ risk_level: 1 })],
      () => [row({ code: 5 })],
    ]) {
      const screen = await open(reply);
      assert.match(words(screen.tree), /Could not read the waiting requests\. Some may be waiting\./);
      assert.doesNotMatch(words(screen.tree), /Nothing is waiting/);
    }
  });

  it('says it may be old when a later read fails', async () => {
    for (const first of [[row()], []]) {
      let failing = false;
      const screen = await open(() => (failing ? answer(500, {}) : first), {}, { every: 40 });
      failing = true;
      const text = words(await says(screen, /This list may be old/));
      assert.doesNotMatch(text, /Nothing is waiting/);
    }
  });

  it('says it may be old while a read is slow, and starts no other', async () => {
    const slow = held();
    let holding = false;
    let held_reads = 0;
    const screen = await open(() => (holding ? (held_reads++, slow.promise) : [row()]), {}, { every: 20, slowAfter: 30, limit: 60_000 });
    holding = true;
    await until(screen, (tree) => held_reads > 0 && /Reading is slow\. This list may be old\./.test(words(tree)));
    await pass(screen, 150);
    assert.equal(held_reads, 1);
    slow.give([row()]);
    await until(screen, (tree) => !/may be old/.test(words(tree)));
  });

  it('counts a read over its time as failed', async () => {
    const screen = await open([row()], {}, { every: 30, limit: 30 });
    neverAnswer('/api/approvals');
    await says(screen, /Could not read the requests\. This list may be old/);
  });

  it('says when the page may not read the codes', async () => {
    for (const status of [401, 403]) {
      const screen = await open(() => answer(status, {}));
      assert.match(words(screen.tree), /isn't allowed to read the approval codes/);
      assert.doesNotMatch(words(screen.tree), /Nothing is waiting/);
    }
  });

  it('offers no decision before the second list is read', async () => {
    const screen = await open([row()], { 'GET /api/phone/approvals': lost });
    assert.ok(has(screen.tree, 'Show code'));
    assert.ok(!has(screen.tree, 'Approve…') && !has(screen.tree, 'Deny…'));
  });

  it('speaks of older requests only when the newest are all it can list', async () => {
    const old = { 'GET /api/phone/approvals': () => ({ approvals: [card('old')] }) };
    const few = await open([row({ status: 'denied' })], old);
    assert.doesNotMatch(words(few.tree), /older than/);
    const fifty = Array.from({ length: LISTED }, (_, i) => row({ id: `d${i}`, status: 'denied' }));
    const older = await open(fifty, old);
    assert.match(words(older.tree), /Only the newest 50 requests/);
    assert.match(words(older.tree), /1 more request waits that is older/);
    assert.doesNotMatch(words(older.tree), /Nothing is waiting/);
    const unknown = await open(fifty, { 'GET /api/phone/approvals': lost });
    assert.match(words(unknown.tree), /Whether older ones still wait could not be read/);
    assert.doesNotMatch(words(unknown.tree), /Nothing is waiting/);
  });
});
