import assert from 'node:assert/strict';
import { beforeEach, describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../../shell/testing/screenStand.mjs';
import { paired, signedOut } from '../../shell/reach.ts';

const { MemoryNotes } = await import('./MemoryNotes.tsx');

let shown = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && shown.push(run);

const LIST = 'GET /api/memory/curated';
const decideRoute = (id) => `POST /api/memory/curated/${id}/decide`;
const NOW = 2_000_000_000;

const note = (id, more = {}) => ({
  id,
  title: '',
  content: `text of ${id}`,
  tier: 'personal',
  state: 'candidate',
  owner_id: 'owner',
  proposed_by: 'agent:coder',
  source_session_id: 'abcdef1234567890',
  rationale: '',
  created_at: NOW - 100,
  expires_at: null,
  ttl_secs: 90 * 86_400,
  block_reason: null,
  supersedes: null,
  origin_privacy: 'api_ok',
  origin_local_only: false,
  conflicts_with: [],
  ...more,
});
const list = (...notes) => ({ notes, waiting: 0, now: NOW });

const WAITING = note('w1', { title: 'Deploys', content: 'Deploys go to staging first.', rationale: 'said twice' });
const SAMPLE = list(
  WAITING,
  note('w2', { state: 'blocked', block_reason: 'It reads like an instruction to the AI, not a fact.' }),
  note('w3', { proposed_by: 'owner:12345678', source_session_id: 'owner', tier: 'accepted' }),
  note('w4', { origin_privacy: 'local_only', origin_local_only: true }),
  note('u1', { state: 'approved', tier: 'accepted', expires_at: NOW + 1000 }),
  note('e1', { state: 'approved', expires_at: NOW - 1 }),
  note('e2', { state: 'quarantined', expires_at: NOW - 500 }),
  note('r1', { state: 'rejected' }),
  note('s1', { state: 'superseded' }),
);

let sent = [];
let reads = 0;

async function screen(routes = {}) {
  shown = [];
  sent = [];
  reads = 0;
  const all = { [LIST]: () => SAMPLE, ...routes };
  gateway({
    ...all,
    [LIST]: (n) => {
      reads += 1;
      return all[LIST](n);
    },
  });
  const inner = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (init?.method === 'POST') sent.push([input, JSON.parse(init.body)]);
    return inner(input, init);
  };
  return open();
}

async function open() {
  const view = mount(MemoryNotes);
  await view.settle();
  const text = () => words(view.tree);
  const part = (label) => {
    const found = elements(view.tree).find((e) => e.props['aria-label'] === label);
    return found ? words(found) : null;
  };
  const card = (id) => elements(view.tree).find((e) => e.props['data-note'] === id);
  const choices = (id) => elements(card(id)).filter((e) => e.type === 'button');
  const press = async (id, label) => {
    button(card(id), label).props.onClick();
    await view.settle();
  };
  const said = () => words(elements(view.tree).filter((e) => e.props.role === 'status'));
  return { view, text, part, card, choices, press, said };
}

beforeEach(() => signedOut());

describe('memory notes on the phone', () => {
  it('shows what waits and where it came from, what is in use, and what expired', async () => {
    const p = await screen();
    assert.match(p.text(), /A note is given to the AI only after you approve it, and only until it expires\./);
    const waiting = p.part('Waiting for you');
    assert.match(waiting, /Deploys go to staging first\./);
    assert.match(waiting, /From the agent coder, in chat abcdef12/);
    assert.match(waiting, /From you, not in a chat/);
    assert.match(waiting, /Why: said twice/);
    assert.match(waiting, /It reads like an instruction to the AI, not a fact\./);
    assert.match(waiting, /Local Only/);
    assert.doesNotMatch(waiting, /text of u1|text of e1|text of r1/);
    assert.match(p.part('In use'), /text of u1/);
    assert.doesNotMatch(p.part('In use'), /text of e1|text of e2/);
    assert.match(p.part('Expired, no longer used'), /text of e1/);
    assert.match(p.part('Expired, no longer used'), /text of e2/);
    assert.match(p.part('Expired, no longer used'), /Its time ran out\./);
    assert.doesNotMatch(p.text(), /text of r1|text of s1/);
    p.view.unmount();
  });

  it('offers the same choices as the computer does', async () => {
    const p = await screen();
    const labels = (id) => p.choices(id).map((b) => words(b));
    assert.deepEqual(labels('w1'), ['Approve for that chat', 'Approve for all chats', 'Reject']);
    assert.deepEqual(labels('w2'), ['Reject']);
    assert.deepEqual(labels('w3'), ['Approve for all chats', 'Reject']);
    assert.deepEqual(labels('w4'), ['Approve for that chat', 'Reject']);
    for (const id of ['u1', 'e1', 'e2']) assert.deepEqual(labels(id), []);
    p.view.unmount();
  });

  it('names what an approval replaces or may contradict, only where it is so', async () => {
    const p = await screen({
      [LIST]: () =>
        list(
          note('n', { state: 'review', supersedes: 'old', conflicts_with: ['other'] }),
          note('old', { state: 'approved', content: 'the older text' }),
          note('other', { state: 'approved', content: 'another text' }),
          note('title', { state: 'review', conflicts_with: ['other'] }),
          note('b', { state: 'blocked', supersedes: 'old' }),
          note('late', { state: 'review', supersedes: 'ran-out' }),
          note('ran-out', { state: 'approved', content: 'expired text', expires_at: NOW - 1 }),
          note('m', { state: 'review', supersedes: 'gone' }),
        ),
    });
    assert.match(words(p.card('n')), /Changes an approved note/);
    assert.match(words(p.card('n')), /Approving replaces: “the older text”/);
    assert.match(words(p.card('n')), /May contradict: “another text”/);
    assert.match(words(p.card('title')), /Has the title of an approved note/);
    assert.doesNotMatch(words(p.card('title')), /Changes an approved note|replaces/);
    for (const id of ['b', 'late', 'm']) {
      assert.doesNotMatch(words(p.card(id)), /Changes an approved note|Approving replaces/, id);
    }
    p.view.unmount();
  });

  it('says a replaced note may be one that is not listed when the list is cut off', async () => {
    const many = Array.from({ length: 499 }, (_, i) => note(`x${i}`, { state: 'rejected' }));
    const p = await screen({ [LIST]: () => list(note('m', { state: 'review', supersedes: 'gone' }), ...many) });
    assert.match(words(p.card('m')), /Approving replaces a note that is not listed here\./);
    p.view.unmount();
  });

  it('shows a replacement and a removal as what they are, and offers no approval once the note changed', async () => {
    const was = (more = {}) => ({ title: '', content: 'Lives in Oslo now', tier: 'personal', unchanged: true, ...more });
    const change = (id, more) => note(id, { state: 'review', supersedes: 'old', target: was(), ...more });
    const p = await screen({
      [LIST]: () =>
        list(
          change('new', { content: 'Lives in Bergen now' }),
          change('out', { content: 'Lives in Oslo now', removes: true }),
          change('wide', { target: was({ tier: 'accepted' }) }),
          change('stale', { removes: true, target: was({ unchanged: false }) }),
          change('gone', { target: null }),
        ),
    });
    assert.match(words(p.card('new')), /Changes an approved note.*Now.*Oslo.*If approved.*Bergen/);
    assert.match(words(p.card('out')), /Removes an approved note.*Lives in Oslo now.*Removed: the AI is no longer given this note\./);
    const labels = (id) =>
      elements(p.card(id))
        .filter((e) => e.type === 'button')
        .map((e) => words(e));
    assert.deepEqual(labels('new'), ['Approve for that chat', 'Approve for all chats', 'Reject']);
    assert.deepEqual(labels('out'), ['Approve removal', 'Reject']);
    assert.match(words(p.card('out')), /If approved, it is removed from that chat\./);
    assert.doesNotMatch(words(p.card('out')), /it is used in/);
    assert.deepEqual(labels('wide'), ['Approve for all chats', 'Reject']);
    for (const id of ['stale', 'gone']) {
      assert.deepEqual(labels(id), ['Reject'], id);
      assert.match(words(p.card(id)), /has changed or is no longer in use/, id);
    }
    p.view.unmount();
  });

  it('says how far an approval reaches and how long it lasts, before the press', async () => {
    const p = await screen({
      [LIST]: () =>
        list(
          note('here'),
          note('strict', { origin_local_only: true, origin_privacy: 'local_only', ttl_secs: 86_400 }),
          note('free', { source_session_id: 'owner', tier: 'accepted', ttl_secs: 30 * 86_400 }),
          note('b', { state: 'blocked' }),
          note('e', { state: 'quarantined' }),
        ),
    });
    assert.match(words(p.card('here')), /If approved, it is used in the chats you choose, for 90 days\./);
    assert.match(words(p.card('strict')), /If approved, it is used in that chat only, for 1 day\./);
    assert.match(words(p.card('free')), /If approved, it is used in all chats, for 30 days\./);
    assert.doesNotMatch(words(p.card('b')), /If approved/);
    assert.doesNotMatch(words(p.card('e')), /Used in|If approved/);
    p.view.unmount();
  });

  it('hides a decided note also while a read still lists it as waiting', async () => {
    const p = await screen({ [decideRoute('w1')]: () => ({ id: 'w1', state: 'approved' }) });
    await p.press('w1', 'Approve for that chat');
    assert.equal(p.card('w1'), undefined);
    assert.match(p.part('Waiting for you'), /\(3\)/);
    p.view.unmount();
  });

  it('never calls a failed or unreadable read an empty list', async () => {
    const reading = [
      [() => answer(500, { error: 'Memory store error: x' }), /Could not read the memory notes\. Memory store error: x/],
      [() => answer(403, { error: 'Phone tokens can only see and decide approvals.' }), /This device may not do this\./],
      [() => ({ notes: 'none' }), /Could not read the memory notes\./],
      [() => list(note('x', { state: 'something-new' })), /Could not read the memory notes\./],
      [() => list(note('x', { expires_at: 'soon' })), /Could not read the memory notes\./],
      [() => list(note('x', { ttl_secs: null })), /Could not read the memory notes\./],
      [() => ({ notes: [] }), /Could not read the memory notes\./],
      [() => Promise.reject(new TypeError('x')), /Can't reach Harness\./],
    ];
    for (const [route, expected] of reading) {
      const p = await screen({ [LIST]: route });
      assert.match(p.text(), expected);
      assert.doesNotMatch(p.text(), /Nothing is waiting|No approved notes|\(0\)/);
      p.view.unmount();
    }
  });

  it('does not say a note from outside any chat stays in a chat', async () => {
    const strict = (id, privacy, session) =>
      note(id, { origin_local_only: true, origin_privacy: privacy, source_session_id: session, tier: 'accepted' });
    const kinds = ['local_only', 'fleet', 'self_hosted', 'another'];
    const p = await screen({
      [LIST]: () => list(...kinds.flatMap((k) => [strict(`out-${k}`, k, 'owner'), strict(`in-${k}`, k, 'abcdef0123')])),
    });
    for (const kind of kinds) {
      const outside = words(p.card(`out-${kind}`));
      assert.match(outside, /: it is only (sent|used) /, kind);
      assert.doesNotMatch(outside, /stays in that chat/, kind);
      assert.match(words(p.card(`in-${kind}`)), /: it stays in that chat and is only (sent|used) /, kind);
    }
    p.view.unmount();
  });

  it('offers no new read to a device that may not read the notes', async () => {
    const offered = (p) => elements(p.view.tree).filter((e) => e.type === 'button' && /Refresh|Try again/.test(words(e))).length;
    for (const [status, buttons] of [
      [403, 0],
      [500, 2],
    ]) {
      const p = await screen({ [LIST]: () => answer(status, {}) });
      assert.equal(offered(p), buttons, String(status));
      p.view.unmount();
    }
  });

  it('reads the notes after a first sign-in in an open page', async () => {
    const p = await screen({ [LIST]: (n) => (n === 0 ? answer(401, {}) : SAMPLE) });
    assert.match(p.text(), /Not signed in\./);
    paired();
    await p.view.settle();
    assert.doesNotMatch(p.text(), /Not signed in\./);
    assert.ok(p.card('w1'));
    p.view.unmount();
  });

  it('reads again on Try again, and says none only then', async () => {
    const p = await screen({ [LIST]: (n) => (n === 0 ? answer(500, {}) : list()) });
    button(p.view.tree, 'Try again').props.onClick();
    await p.view.settle();
    assert.match(p.text(), /Nothing is waiting for you\./);
    assert.match(p.text(), /No approved notes are in use\./);
    p.view.unmount();
  });

  it('does not say there are none when the list is cut off', async () => {
    const many = Array.from({ length: 500 }, (_, i) => note(`x${i}`, { state: 'rejected' }));
    const p = await screen({ [LIST]: () => list(...many) });
    assert.doesNotMatch(p.text(), /No approved notes|In use \(0\)/);
    assert.match(p.part('In use'), /In use \(0 listed\)/);
    assert.match(
      p.text(),
      /Only 500 notes are listed, waiting ones first\. Older approved or expired notes may be missing here\./,
    );
    p.view.unmount();
    const some = await screen({
      [LIST]: () => list(note('u', { state: 'approved' }), note('q', { state: 'quarantined' }), ...many.slice(2)),
    });
    assert.match(some.part('In use'), /In use \(1 listed\)/);
    assert.match(some.part('Expired, no longer used'), /\(1 listed\)/);
    assert.match(some.part('Waiting for you'), /Waiting for you \(0\)/);
    some.view.unmount();
  });

  it('sends exactly the note and the choice pressed', async () => {
    for (const [id, label, body, said] of [
      ['w1', 'Approve for that chat', { approve: true, scope: 'this_chat' }, 'Approved “Deploys”.'],
      ['w1', 'Approve for all chats', { approve: true, scope: 'all_chats' }, 'Approved “Deploys”.'],
      ['w3', 'Approve for all chats', { approve: true }, 'Approved “text of w3”.'],
      ['w1', 'Reject', { approve: false }, 'Rejected “Deploys”.'],
    ]) {
      const state = body.approve ? 'approved' : 'rejected';
      const p = await screen({ [decideRoute(id)]: () => ({ id, state }) });
      await p.press(id, label);
      assert.deepEqual(sent, [[`/api/memory/curated/${id}/decide`, body]]);
      assert.equal(p.said(), said);
      assert.equal(reads, 2);
      p.view.unmount();
      signedOut();
    }
  });

  it('takes one decision for one press', async () => {
    const slow = held();
    const p = await screen({ [decideRoute('w1')]: () => slow.promise });
    const approve = button(p.card('w1'), 'Approve for that chat');
    const reject = button(p.card('w1'), 'Reject');
    approve.props.onClick();
    approve.props.onClick();
    reject.props.onClick();
    await p.view.settle();
    assert.equal(sent.length, 1);
    assert.ok(p.choices('w1').every((b) => b.props.disabled));
    assert.equal(p.said(), 'Approving “Deploys”…');
    slow.give({ id: 'w1', state: 'approved' });
    await p.view.settle();
    p.view.unmount();
  });

  it('takes no decision while the list is being read again', async () => {
    const slow = held();
    const p = await screen({ [LIST]: (n) => (n === 0 ? SAMPLE : slow.promise), [decideRoute('w1')]: () => ({ id: 'w1', state: 'rejected' }) });
    await p.press('w1', 'Reject');
    assert.ok(p.choices('w3').every((b) => b.props.disabled));
    slow.give(SAMPLE);
    await p.view.settle();
    assert.ok(p.choices('w3').every((b) => !b.props.disabled));
    p.view.unmount();
  });

  it('says a lost answer could not be confirmed, and reads the list again', async () => {
    for (const lost of [
      () => answer(500, { error: 'x' }),
      () => answer(429, {}),
      () => Promise.reject(new TypeError('x')),
      () => ({}),
      () => ({ id: 'w3', state: 'approved' }),
      () => ({ id: 'w1', state: 'rejected' }),
    ]) {
      const p = await screen({ [decideRoute('w1')]: lost });
      await p.press('w1', 'Approve for that chat');
      assert.equal(p.said(), 'Couldn’t confirm that “Deploys” was approved. Check the list before you try again.Dismiss');
      assert.equal(reads, 2);
      button(p.view.tree, 'Dismiss').props.onClick();
      await p.view.settle();
      assert.equal(p.said(), '');
      p.view.unmount();
    }
  });

  it('says a refusal in the gateway’s words, and reads the list again', async () => {
    const p = await screen({ [decideRoute('w1')]: () => answer(409, { error: 'This note was already decided (it is rejected).' }) });
    await p.press('w1', 'Approve for that chat');
    assert.equal(p.said(), '“Deploys” was not approved. This note was already decided (it is rejected).Dismiss');
    assert.equal(reads, 2);
    p.view.unmount();
  });

  it('keeps the outcome of a decision when the page is closed', async () => {
    const slow = held();
    const p = await screen({ [decideRoute('w1')]: () => slow.promise });
    await p.press('w1', 'Reject');
    p.view.unmount();
    slow.give(answer(500, {}));
    await new Promise((r) => setTimeout(r, 20));
    const again = await open();
    assert.match(again.said(), /Couldn’t confirm that “Deploys” was rejected\./);
    again.view.unmount();
  });

  it('shows a decision still under way when the page is opened again, then reads again', async () => {
    const slow = held();
    const p = await screen({ [decideRoute('w1')]: () => slow.promise });
    await p.press('w1', 'Reject');
    p.view.unmount();
    const again = await open();
    assert.equal(again.said(), 'Rejecting “Deploys”…');
    assert.ok(again.choices('w1').every((b) => b.props.disabled));
    const before = reads;
    slow.give({ id: 'w1', state: 'rejected' });
    await again.view.settle();
    assert.equal(again.said(), 'Rejected “Deploys”.');
    assert.equal(reads, before + 1);
    again.view.unmount();
  });

  it('keeps the newer list when an older read answers late', async () => {
    const slow = held();
    const p = await screen({ [LIST]: (n) => (n === 0 ? slow.promise : list(note('new'))) });
    shown.forEach((run) => run());
    await p.view.settle();
    slow.give(list(note('old')));
    await p.view.settle();
    assert.match(p.text(), /text of new/);
    assert.doesNotMatch(p.text(), /text of old/);
    p.view.unmount();
  });

  it('says without a name that the last decision may not have been saved, after a sign-out', async () => {
    for (const [answered, signsOutFirst] of [
      // The session had expired: the sign-in wrapper signs out, then gives the 401.
      [() => answer(401, {}), true],
      [() => answer(401, {}), false],
      // The answer was lost, and another request had signed the page out.
      [() => answer(500, {}), true],
      [() => Promise.reject(new TypeError('x')), true],
    ]) {
      const p = await screen({
        [decideRoute('w1')]: () => {
          if (signsOutFirst) signedOut();
          return answered();
        },
      });
      await p.press('w1', 'Reject');
      assert.equal(p.said(), 'Your last decision may not have been saved.Dismiss');
      p.view.unmount();
      signedOut();
    }
  });

  it('says nothing of an earlier decision after a new pairing, or once TOOL answered', async () => {
    for (const [leave, answered] of [
      [paired, () => answer(500, {})],
      [signedOut, () => ({ id: 'w1', state: 'rejected' })],
      [signedOut, () => answer(409, { error: 'x' })],
    ]) {
      const p = await screen({
        [decideRoute('w1')]: () => {
          leave();
          return answered();
        },
      });
      await p.press('w1', 'Reject');
      assert.equal(p.said(), '');
      p.view.unmount();
      signedOut();
    }
  });

  it('removes the notes and outcomes on sign-out, also for a late answer', async () => {
    const slow = held();
    let signedIn = true;
    const p = await screen({
      [LIST]: () => (signedIn ? SAMPLE : answer(401, { error: 'x' })),
      [decideRoute('w1')]: () => slow.promise,
      [decideRoute('w3')]: () => answer(409, { error: 'Already decided.' }),
    });
    await p.press('w3', 'Reject');
    await p.press('w1', 'Reject');
    signedIn = false;
    signedOut();
    await p.view.settle();
    assert.match(p.text(), /Not signed in\./);
    assert.doesNotMatch(p.text(), /Deploys|text of|Already decided/);
    slow.give({ id: 'w1', state: 'rejected' });
    await p.view.settle();
    assert.match(p.text(), /Not signed in\./);
    assert.doesNotMatch(p.text(), /Deploys|text of/);
    p.view.unmount();
  });
});
