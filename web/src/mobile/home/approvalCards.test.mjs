import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { DECIDE_MS, UNKNOWN_OUTCOME, buildDecidePayload, expiryText, outcome, parsePhoneApprovals, sendDecision, sending } from './approvalCards.ts';
import { button, elements, find, gateway, held, mount, words, answer } from '../shell/testing/screenStand.mjs';

Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: () => {} });
const { ApprovalCardsSheet } = await import('./ApprovalCardsSheet.tsx');
const { NeedsYou } = await import('./NeedsYou.tsx');
const { signedOut } = await import('../shell/reach.ts');

const outcomes = () => outcome.get().map((o) => o.text).join(' | ');
/** Nothing of an earlier test is left behind: a sign-out empties it all. */
const fresh = () => signedOut();

function validCard(overrides = {}) {
  return {
    id: 'apr_1',
    summary: 'ls -la',
    risk: 'medium',
    expires_at: '2026-12-27T08:00:00Z',
    payload_hash: 'sha256:abc123',
    session: { id: 'sess_1', title: 'Build check' },
    workspace: 'workspace',
    requested_by: 'owner',
    can_approve_here: true,
    note: null,
    ...overrides,
  };
}

describe('parsePhoneApprovals', () => {
  it('parses valid approval cards with optional fields present or null/omitted', () => {
    const withAll = validCard({ binding_note: 'Bound to HEAD only; uncommitted changes are not pinned.' });
    const minimal = validCard({
      id: 'apr_2',
      session: { id: 'agents_inbox', title: null },
      workspace: null,
      requested_by: null,
      can_approve_here: false,
      note: 'Approve on this computer.',
    });
    const parsed = parsePhoneApprovals({ approvals: [withAll, minimal] });
    assert.deepEqual(parsed, [withAll, minimal]);
  });

  it('returns empty array for valid empty list', () => {
    assert.deepEqual(parsePhoneApprovals({ approvals: [] }), []);
  });

  it('returns null for malformed root or missing approvals array', () => {
    for (const bad of [null, undefined, [], 'ok', 42, {}, { approvals: null }, { approvals: {} }, { approvals: '[]' }]) {
      assert.equal(parsePhoneApprovals(bad), null, `expected null for ${JSON.stringify(bad)}`);
    }
  });

  it('returns null when any card is missing required fields', () => {
    const cases = [
      null,
      [],
      'card',
      validCard({ id: '' }),
      validCard({ id: '   ' }),
      validCard({ id: 123 }),
      validCard({ summary: null }),
      validCard({ risk: '' }),
      validCard({ expires_at: '' }),
      validCard({ payload_hash: undefined }),
      validCard({ payload_hash: '' }),
      validCard({ payload_hash: '   ' }),
      validCard({ session: null }),
      validCard({ session: { id: '', title: 'x' } }),
      validCard({ session: { id: 's1', title: 42 } }),
      validCard({ can_approve_here: undefined }),
      validCard({ can_approve_here: 'true' }),
      validCard({ workspace: 123 }),
      validCard({ requested_by: {} }),
      validCard({ note: 99 }),
      validCard({ binding_note: false }),
    ];
    for (const badCard of cases) {
      assert.equal(
        parsePhoneApprovals({ approvals: [validCard(), badCard] }),
        null,
        `expected null for bad card ${JSON.stringify(badCard)}`,
      );
    }
  });
});

describe('buildDecidePayload', () => {
  it('builds approve payload when can_approve_here is true and trims code', () => {
    const card = validCard({ can_approve_here: true, payload_hash: 'hash-1' });
    assert.deepEqual(buildDecidePayload(card, '  123456  ', 'approved'), {
      ok: true,
      payload: { payload_hash: 'hash-1', code: '123456', decision: 'approved' },
    });
  });

  it('builds deny payload even when can_approve_here is false', () => {
    const card = validCard({
      can_approve_here: false,
      note: 'Approve on this computer.',
      payload_hash: 'hash-2',
    });
    assert.deepEqual(buildDecidePayload(card, ' 654321\n', 'denied'), {
      ok: true,
      payload: { payload_hash: 'hash-2', code: '654321', decision: 'denied' },
    });
  });

  it('refuses approve when can_approve_here is false, using card.note or fallback', () => {
    const withNote = validCard({ can_approve_here: false, note: 'Exact text not shown on phone.' });
    assert.deepEqual(buildDecidePayload(withNote, '123456', 'approved'), {
      ok: false,
      error: 'Exact text not shown on phone.',
    });

    const withoutNote = validCard({ can_approve_here: false, note: null });
    assert.deepEqual(buildDecidePayload(withoutNote, '123456', 'approved'), {
      ok: false,
      error: 'Approve this request on the computer.',
    });
  });

  it('refuses blank or whitespace-only codes for both approve and deny', () => {
    const card = validCard();
    for (const blank of ['', '   ', '\t\n']) {
      const a = buildDecidePayload(card, blank, 'approved');
      assert.equal(a.ok, false);
      const d = buildDecidePayload(card, blank, 'denied');
      assert.equal(d.ok, false);
    }
  });

  it('refuses invalid decision strings', () => {
    const card = validCard();
    for (const bad of ['approve', 'deny', '', 'maybe']) {
      const res = buildDecidePayload(card, '123456', bad);
      assert.equal(res.ok, false);
    }
  });
});

const json = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });
const PAYLOAD = { payload_hash: 'h', code: 'c', decision: 'approved' };
const WRONG = 'Wrong or already-used code. Nothing was decided.';

describe('sendDecision', () => {
  it('says a decision is not known unless the gateway said how it went', async () => {
    const lost = async () => {
      throw new TypeError('lost');
    };
    const answers = [lost, async () => json(500, 'Internal Server Error'), async () => json(500, { error: 'The disk is full.' }), async () => json(200, 'garbled'), async () => json(200, {}), async () => json(502, {})];
    for (const fetch of answers) {
      const got = await sendDecision('a', PAYLOAD, fetch);
      assert.equal(got.kind, 'unknown');
      assert.ok(got.message.includes(UNKNOWN_OUTCOME));
      assert.doesNotMatch(got.message, /Nothing was decided/);
    }
    assert.match((await sendDecision('a', PAYLOAD, async () => json(500, { error: 'The disk is full.' }))).message, /The disk is full\./);
  });

  it('keeps what the gateway said, and knows a recorded decision', async () => {
    assert.deepEqual(await sendDecision('a', PAYLOAD, async () => json(400, { error: WRONG, decided: false })), { kind: 'refused', message: WRONG });
    assert.deepEqual(await sendDecision('a', PAYLOAD, async () => json(401, { error: 'Sign in again.' })), { kind: 'refused', message: 'Sign in again.' });
    assert.deepEqual(await sendDecision('a/b', PAYLOAD, async (url, init) => {
      assert.equal(url, '/api/phone/approvals/a%2Fb/decide');
      assert.deepEqual(JSON.parse(init.body), PAYLOAD);
      return json(200, { ok: true });
    }), { kind: 'done' });
  });
});

const LIST = 'GET /api/phone/approvals';
const DECIDE = 'POST /api/phone/approvals/apr_1/decide';
const nothing = () => {};

/** The open sheet with the code typed in. */
async function sheet(routes, onDecided = nothing) {
  fresh();
  gateway({ [LIST]: () => ({ approvals: [validCard()] }), ...routes });
  const view = mount(ApprovalCardsSheet, { onClose: nothing, onDecided });
  await view.settle();
  find(view.tree, (e) => e.type === 'input').props.onChange({ target: { value: 'code-1' } });
  await view.settle();
  return view;
}

describe('the approvals sheet', () => {
  it('says that a lost decision is not known, and reads the list again', async () => {
    let reads = 0;
    const view = await sheet({
      [LIST]: () => (reads++, { approvals: [validCard()] }),
      [DECIDE]: () => answer(500, {}),
    });
    button(view.tree, 'Approve').props.onClick();
    await view.settle();
    assert.match(words(view.tree), new RegExp(UNKNOWN_OUTCOME));
    assert.doesNotMatch(words(view.tree), /Nothing was decided/);
    assert.equal(reads, 2);
    assert.equal(find(view.tree, (e) => e.type === 'input').props.value, '');
    view.unmount();
  });

  it('keeps the outcome of a decision still on its way when the sheet is closed', async () => {
    for (const [status, body, said] of [[200, { ok: true }, /Approval recorded\./], [500, {}, new RegExp(UNKNOWN_OUTCOME)], [400, { error: WRONG, decided: false }, /Wrong or already-used code/]]) {
      const slow = held();
      let told = 0;
      const view = await sheet({ [DECIDE]: () => slow.promise }, () => told++);
      button(view.tree, 'Approve').props.onClick();
      await view.settle();
      view.unmount();
      slow.give(answer(status, body));
      await view.settle();
      assert.match(outcomes(), said);
      assert.match(outcomes(), /ls -la/);
      assert.doesNotMatch(outcomes(), /code-1/);
      assert.equal(told, 1);
    }
  });

  /** A gateway for the sheet that counts decisions and list reads. */
  const counted = (decide) => {
    const got = { posts: 0, reads: 0 };
    got.routes = {
      [LIST]: () => (got.reads++, { approvals: [validCard()] }),
      [DECIDE]: (n) => (got.posts++, decide(n)),
    };
    return got;
  };

  it('sends one decision for two presses', async () => {
    const slow = held();
    const g = counted(() => slow.promise);
    const view = await sheet(g.routes);
    const approve = button(view.tree, 'Approve');
    approve.props.onClick();
    approve.props.onClick();
    await view.settle();
    assert.equal(g.posts, 1);
    slow.give({ ok: true });
    await view.settle();
    assert.equal(g.posts, 1);
    view.unmount();
  });

  it('shows a reopened sheet what is still being sent, and takes no second press', async () => {
    const slow = held();
    const g = counted(() => slow.promise);
    const first = await sheet(g.routes);
    button(first.tree, 'Approve').props.onClick();
    await first.settle();
    first.unmount();

    const again = mount(ApprovalCardsSheet, { onClose: nothing, onDecided: nothing });
    await again.settle();
    assert.equal(button(again.tree, 'Sending…').props.disabled, true);
    const input = find(again.tree, (e) => e.type === 'input');
    assert.equal(input.props.disabled, true);
    input.props.onChange({ target: { value: 'code-2' } });
    await again.settle();
    button(again.tree, 'Deny').props.onClick();
    await again.settle();
    assert.equal(g.posts, 1);

    const before = g.reads;
    slow.give(answer(500, {}));
    await again.settle();
    assert.equal(g.reads, before + 1);
    assert.match(words(again.tree), new RegExp(UNKNOWN_OUTCOME));
    button(again.tree, 'Approve');
    again.unmount();
  });

  it('says a request that no longer waits says nothing about an earlier press', async () => {
    const gone = 'No pending approval has this id. Reload the list. Nothing was decided.';
    const g = counted((n) => (n === 0 ? answer(500, {}) : answer(404, { error: gone, decided: false })));
    let told = 0;
    const view = await sheet(g.routes, () => told++);
    button(view.tree, 'Approve').props.onClick();
    await view.settle();
    find(view.tree, (e) => e.type === 'input').props.onChange({ target: { value: 'code-1' } });
    await view.settle();
    button(view.tree, 'Approve').props.onClick();
    await view.settle();
    assert.match(words(view.tree), /no longer waits: it was decided, used or has expired\. This says nothing about an earlier press\./);
    assert.doesNotMatch(words(view.tree), /Nothing was decided/);
    assert.equal(g.reads, 3);
    assert.equal(told, 2);
    view.unmount();
  });

  it('stops a decision that gets no answer after a minute and frees the cards', async (t) => {
    const g = counted(() => new Promise(() => {}));
    const view = await sheet(g.routes);
    const through = globalThis.fetch;
    let stop;
    globalThis.fetch = (url, init) => {
      if (init?.method === 'POST') stop = init.signal;
      return through(url, init);
    };
    t.mock.timers.enable({ apis: ['setTimeout'] });
    button(view.tree, 'Approve').props.onClick();
    await view.settle();
    t.mock.timers.tick(DECIDE_MS - 1);
    await view.settle();
    button(view.tree, 'Sending…');
    assert.equal(stop.aborted, false);

    const before = g.reads;
    t.mock.timers.tick(1);
    await view.settle();
    assert.equal(DECIDE_MS, 60000);
    assert.equal(stop.aborted, true);
    assert.match(words(view.tree), new RegExp(UNKNOWN_OUTCOME));
    assert.equal(g.reads, before + 1);
    assert.equal(sending.get(), null);
    assert.equal(find(view.tree, (e) => e.type === 'input').props.disabled, false);
    view.unmount();
  });

  it('does not let an older decision free a newer one', async () => {
    const first = held();
    const second = held();
    const g = counted((n) => (n === 0 ? first.promise : second.promise));
    const old = await sheet(g.routes);
    button(old.tree, 'Approve').props.onClick();
    await old.settle();
    old.unmount();
    signedOut();

    const view = mount(ApprovalCardsSheet, { onClose: nothing, onDecided: nothing });
    await view.settle();
    find(view.tree, (e) => e.type === 'input').props.onChange({ target: { value: 'code-2' } });
    await view.settle();
    button(view.tree, 'Approve').props.onClick();
    await view.settle();
    first.give({ ok: true });
    await view.settle();
    assert.equal(sending.get(), 'apr_1');
    button(view.tree, 'Sending…');
    second.give({ ok: true });
    await view.settle();
    assert.equal(sending.get(), null);
    view.unmount();
  });

  it('drops an answer from before a sign-out, with the sheet open or closed', async () => {
    for (const close of [false, true]) {
      for (const [status, body] of [[200, { ok: true }], [500, {}], [400, { error: WRONG, decided: false }]]) {
        const slow = held();
        let told = 0;
        const view = await sheet({ [DECIDE]: () => slow.promise }, () => told++);
        button(view.tree, 'Approve').props.onClick();
        await view.settle();
        if (close) view.unmount();
        signedOut();
        slow.give(answer(status, body));
        await view.settle();
        assert.equal(outcomes(), '');
        assert.equal(told, 0);
        if (!close) {
          assert.doesNotMatch(words(view.tree), /recorded|already-used|not known|Sending/);
          view.unmount();
        }
      }
    }
  });

  it('shows when a request expires in words, and where its code is read', async () => {
    const view = await sheet({});
    assert.doesNotMatch(words(view.tree), /2026-12-27T08/);
    assert.ok(words(view.tree).includes(`Expires: ${expiryText('2026-12-27T08:00:00Z')}`));
    assert.doesNotMatch(expiryText('2026-12-27T08:00:00Z'), /T08/);
    assert.equal(expiryText('soon'), 'soon');
    assert.match(words(view.tree), /only the owner can read it.*GET \/api\/approvals.*no screen of TOOL shows it/i);
    assert.match(words(view.tree), /owner's token \(see README\)/);
    assert.match(words(view.tree), /only the newest 50 requests/);
    view.unmount();
  });
});

describe('what needs you', () => {
  const show = async (approvals) => {
    gateway({
      'GET /api/inbox/lanes': () => ({ lanes: [{ key: 'waiting', count: 1 }, { key: 'working', count: 0 }] }),
      [LIST]: () => approvals,
    });
    const view = mount(NeedsYou, { active: true, reachable: true });
    await view.settle();
    return view;
  };
  const review = (view) => elements(view.tree).some((e) => e.type === 'button' && words(e) === 'Review approvals');

  it('offers the review only when approvals wait, or when that cannot be read', async () => {
    fresh();
    assert.equal(review(await show({ approvals: [] })), false);
    assert.equal(review(await show({ approvals: [validCard()] })), true);
    assert.equal(review(await show(answer(500, {}))), true);
  });

  it('says every outcome left behind until each is put away', async () => {
    fresh();
    outcome.say('Approving “ls”: Approval recorded.');
    outcome.say('Denying “rm”: Denial recorded.');
    const view = await show({ approvals: [] });
    assert.match(words(view.tree), /Approval recorded\./);
    assert.match(words(view.tree), /Denial recorded\./);
    elements(view.tree).find((e) => e.type === 'button' && words(e) === 'OK').props.onClick();
    await view.settle();
    assert.doesNotMatch(words(view.tree), /Approval recorded/);
    assert.match(words(view.tree), /Denial recorded\./);
    view.unmount();
  });
});

