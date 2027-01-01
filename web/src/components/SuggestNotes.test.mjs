// "Suggest notes from a chat" (#35), against a stand-in gateway.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { SuggestNotes } = await import('./SuggestNotes.tsx');
const { forgetSuggestion, LOST, WHERE_SET } = await import('./suggestRun.ts');
const { CuratedMemoryPanel } = await import('./CuratedMemoryPanel.tsx');
const { cameFrom } = await import('../mobile/settings/memory/notes.ts');
const { signedOut } = await import('../mobile/shell/reach.ts');

const CHATS = [
  { id: 'aaaaaaaa1', title: 'Newest' },
  { id: 'bbbbbbbb2', title: 'Open one' },
];
const done = {
  proposed: 3, blocked: 0, left_out: 1, not_saved: 0, stopped: null,
  messages_read: 7, older_left_out: false, long_cut: false, cut_off: false, model: 'qwen3',
};
const POST = 'POST /api/memory/curated/suggest';

/** The component on the screen, with what it asked the gateway and how often it
 *  said the list should be read again. */
async function screen(routes = {}, activeSessionId = 'bbbbbbbb2', fresh = true) {
  if (fresh) forgetSuggestion();
  const asked = [];
  gateway({ 'GET /api/sessions': () => CHATS, [POST]: () => done, ...routes });
  const served = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    asked.push({ url, init });
    return served(/^\/api\/stops\//.test(url) ? '/api/stops/x' : url, init);
  };
  const seen = { rereads: 0 };
  const view = mount(SuggestNotes, { activeSessionId, onDone: () => seen.rereads++ });
  await view.settle();
  return {
    seen,
    asked,
    posts: () => asked.filter((a) => a.init?.method === 'POST'),
    tree: () => view.settle(),
    text: async () => words(await view.settle()),
    leave: view.unmount,
    async press(label, detail = 1) {
      button(await view.settle(), label).props.onClick({ detail });
      return words(await view.settle());
    },
  };
}

const select = (tree) => elements(tree).find((e) => e.type === 'select');

describe('suggesting notes from a chat', () => {
  it('starts nothing by itself, and says first what will happen', async () => {
    const s = await screen();
    assert.equal(s.posts().length, 0);
    const text = await s.text();
    assert.match(text, /A model on this computer reads the newest part of the chosen chat/);
    assert.match(text, /Nothing is used until you approve it\./);
    const tree = await s.tree();
    assert.equal(select(tree).props.value, 'bbbbbbbb2');
    assert.match(words(select(tree)), /^Open one \(open\)Newest$/);
  });

  it('reads the picked chat and says what came of it', async () => {
    const s = await screen();
    select(await s.tree()).props.onChange({ target: { value: 'aaaaaaaa1' } });
    const text = await s.press('Suggest notes');
    assert.deepEqual(JSON.parse(s.posts()[0].init.body), { session_id: 'aaaaaaaa1' });
    assert.ok(s.posts()[0].init.headers['x-run-id']);
    assert.match(text, /3 notes proposed\. Nothing is used until you approve it\. 1 left out \([^)]*\)\. 7 messages read by qwen3 on this computer\./);
    assert.equal(s.seen.rereads, 1);
  });

  it('says how many suggestions would change or remove a note', async () => {
    const s = await screen({ [POST]: () => ({ ...done, changes: 2 }) });
    assert.match(await s.press('Suggest notes'), /3 notes proposed\..*2 of these would change or remove a note in use\./);
  });

  it('shows a waiting removal beside the note, and offers none once the note changed', async () => {
    forgetSuggestion();
    const note = (id, unchanged) => ({
      id, title: '', content: 'Lives in Oslo.', tier: 'personal', state: 'review', proposed_by: 'suggested:owner',
      source_session_id: 'abcdef1234567890', rationale: '', created_at: 1, expires_at: null, decided_by: null,
      block_reason: null, supersedes: 'old', origin_local_only: false, origin_privacy: 'api_ok', conflicts_with: [],
      removes: true, target: { title: '', content: 'Lives in Oslo.', tier: 'personal', unchanged },
    });
    const notes = { notes: [note('fits', true), note('stale', false)], now: 100 };
    gateway({ 'GET /api/sessions': () => CHATS, 'GET /api/memory/curated': () => notes });
    const view = mount(CuratedMemoryPanel, { activeSessionId: null });
    const tree = await view.settle();
    assert.match(words(tree), /removes an approved note.*Now.*Lives in Oslo\..*If approved.*Removed/);
    assert.match(words(tree), /has changed or is no longer in use/);
    const approvals = elements(tree).filter((e) => e.type === 'button' && words(e) === 'Approve removal');
    assert.equal(approvals.length, 1);
    // The note's own reach, not the row's.
    assert.match(words(tree), /removes it from that chat/);
    assert.doesNotMatch(words(tree), /used in that chat only/);
    view.unmount();
  });

  it('says a rejected removal keeps the note, and a lost answer could not be confirmed', async () => {
    forgetSuggestion();
    const removal = {
      id: 'r', title: '', content: 'Lives in Oslo.', tier: 'personal', state: 'review', proposed_by: 'suggested:owner',
      source_session_id: 'abcdef1234567890', rationale: '', created_at: 1, expires_at: null, decided_by: null,
      block_reason: null, supersedes: 'old', origin_local_only: true, origin_privacy: 'local_only', conflicts_with: [],
      removes: true, target: { title: '', content: 'Lives in Oslo.', tier: 'accepted', unchanged: true },
    };
    let lost = false;
    gateway({
      'GET /api/sessions': () => CHATS,
      'GET /api/memory/curated': () => ({ notes: [removal], now: 100 }),
      'POST /api/memory/curated/r/decide': () => (lost ? Promise.reject(new TypeError('gone')) : { id: 'r', state: 'rejected' }),
    });
    const view = mount(CuratedMemoryPanel, { activeSessionId: null });
    const press = async () => {
      button(await view.settle(), 'Reject').props.onClick();
      return words(await view.settle());
    };
    assert.match(words(await view.settle()), /removes it from all chats/);
    assert.doesNotMatch(words(await view.settle()), /stays in that chat/);
    assert.match(await press(), /Rejected\. The note stays in use\./);
    lost = true;
    assert.match(await press(), /Could not confirm that this was done\./);
    view.unmount();
  });

  it('says plainly that nothing was proposed', async () => {
    const s = await screen({ [POST]: () => ({ ...done, proposed: 0, left_out: 0, messages_read: 1 }) });
    assert.match(await s.press('Suggest notes'), /No new notes were proposed\. 0 left out\. 1 message read/);
  });

  it('says what was blocked, not saved, not read or cut off', async () => {
    const full = {
      ...done, proposed: 1, blocked: 2, left_out: 0, not_saved: 2, stopped: 'The list is full.',
      older_left_out: true, long_cut: true, cut_off: true,
    };
    const s = await screen({ [POST]: () => full });
    const text = await s.press('Suggest notes');
    for (const part of [
      '1 note proposed.',
      '2 read like instructions to the AI: stored as blocked, and can only be rejected.',
      '2 not saved. The list is full.',
      'Only the newest part of the chat was read.',
      'Long messages were cut.',
      'cut off at the length limit.',
    ]) assert.ok(text.includes(part), `${part}: ${text}`);

    const plain = await (await screen()).press('Suggest notes');
    assert.doesNotMatch(plain, /blocked|not saved|newest part of the chat was read\.|were cut|cut off/);
  });

  it('gives the words of a refusal, and one way to the model setting', async () => {
    const none = 'No local model is set: pick one in Settings > Utility models. Nothing was saved.';
    const s = await screen({ [POST]: () => answer(409, { error: none }) });
    const text = await s.press('Suggest notes');
    assert.ok(text.includes(`No local model is set: pick one ${WHERE_SET}. Nothing was saved.`), text);
    assert.ok(!text.includes('Settings >'), text);

    const other = await screen({ [POST]: () => answer(422, { error: 'Not in the asked form. Nothing was saved.' }) });
    const said = await other.press('Suggest notes');
    assert.ok(said.includes('Not in the asked form.'));
    assert.ok(!said.includes(WHERE_SET));
  });

  it('does not take a lost or unreadable answer for an outcome, and reads the list again', async () => {
    for (const reply of [() => Promise.reject(new TypeError('lost')), () => answer(502, {}), () => ({ ok: true })]) {
      const s = await screen({ [POST]: reply });
      const text = await s.press('Suggest notes');
      assert.ok(text.includes(LOST), text);
      assert.ok(!/proposed\./.test(text), text);
      assert.equal(s.seen.rereads, 1);
    }
  });

  it('can be stopped, and shows nothing that comes after', async () => {
    const slow = held();
    const s = await screen({ [POST]: () => slow.promise, 'POST /api/stops/x': () => ({ state: 'stopped' }) });
    assert.match(await s.press('Suggest notes'), /Reading “Open one”…/);
    const id = s.posts()[0].init.headers['x-run-id'];
    await s.press('Stop', 2);
    assert.equal(s.posts().length, 1, 'the second click of a double click stops nothing');
    const text = await s.press('Stop');
    assert.equal(s.posts()[1].url, `/api/stops/${id}`);
    assert.match(text, /Stopped\./);
    assert.equal(s.seen.rereads, 1);
    slow.give(done);
    assert.ok(!/notes proposed/.test(await s.text()));
    assert.equal(s.seen.rereads, 1);
  });

  it('says so when a stop cannot be confirmed, and keeps the Stop', async () => {
    const slow = held();
    const s = await screen({ [POST]: () => slow.promise, 'POST /api/stops/x': () => answer(500, {}) });
    await s.press('Suggest notes');
    assert.match(await s.press('Stop'), /Could not confirm the stop\./);
    button(await s.tree(), 'Stop');
    slow.give(done);
    assert.match(await s.text(), /3 notes proposed/);
  });

  it('leaving the page is not stopping', async () => {
    const slow = held();
    const s = await screen({ [POST]: () => slow.promise });
    await s.press('Suggest notes');
    s.leave();
    assert.equal(s.posts().length, 1);
    assert.equal(s.posts()[0].init.signal, undefined);
    slow.give(done);
  });

  it('offers no chat when the chats could not be read', async () => {
    const s = await screen({ 'GET /api/sessions': () => answer(500, {}) });
    assert.equal(button(await s.tree(), 'Suggest notes').props.disabled, true);
    assert.ok(!/no saved chats/.test(await s.text()));
  });

  it('does not take an answer without its yes and no fields for an outcome', async () => {
    for (const missing of ['older_left_out', 'long_cut', 'cut_off']) {
      const { [missing]: _, ...rest } = done;
      const text = await (await screen({ [POST]: () => rest })).press('Suggest notes');
      assert.ok(text.includes(LOST), `${missing}: ${text}`);
    }
  });

  it('says it was stopped when something else stopped it', async () => {
    const s = await screen({ [POST]: () => answer(409, { stopped: true }) });
    assert.match(await s.press('Suggest notes'), /“Open one”: Stopped\./);
    assert.equal(s.seen.rereads, 1);
    assert.equal(s.posts().length, 1);
  });

  it('names the chat of a result, says why notes were left out, and drops it when another is picked', async () => {
    const s = await screen();
    const text = await s.press('Suggest notes');
    assert.match(text, /“Open one”: 3 notes proposed\./);
    assert.match(text, /1 left out \(repeats, too long, more than five, something like a secret, unreadable characters, a change that could not be matched to one note or was turned down before, or new text from a chat with a stricter privacy setting than the note\)\./);
    select(await s.tree()).props.onChange({ target: { value: 'aaaaaaaa1' } });
    assert.doesNotMatch(await s.text(), /proposed\./);
  });

  it('says before it is pressed that leaving does not stop it', async () => {
    assert.match(
      await (await screen()).text(),
      /Opening another page of TOOL does not stop it; closing or reloading this window does\.\s+New notes appear in the waiting list\./,
    );
  });

  it('forgets the chat and the result at a sign-out', async () => {
    const first = await screen();
    select(await first.tree()).props.onChange({ target: { value: 'aaaaaaaa1' } });
    await first.press('Suggest notes');
    signedOut();
    assert.doesNotMatch(await first.text(), /proposed\./);
    first.leave();
    const again = await screen({}, 'bbbbbbbb2', false);
    assert.doesNotMatch(await again.text(), /“|proposed\./);
    assert.equal(select(await again.tree()).props.value, 'bbbbbbbb2');
  });

  it('drops an answer that comes after a sign-out', async () => {
    const slow = held();
    const s = await screen({ [POST]: () => slow.promise });
    await s.press('Suggest notes');
    signedOut();
    button(await s.tree(), 'Suggest notes');
    slow.give(done);
    assert.doesNotMatch(await s.text(), /“|proposed\./);
    assert.equal(s.seen.rereads, 0);
  });

  it('opens on the open chat once no result is shown', async () => {
    const first = await screen();
    select(await first.tree()).props.onChange({ target: { value: 'aaaaaaaa1' } });
    await first.press('Suggest notes');
    select(await first.tree()).props.onChange({ target: { value: 'bbbbbbbb2' } });
    first.leave();
    const again = await screen({}, 'bbbbbbbb2', false);
    assert.equal(select(await again.tree()).props.value, 'bbbbbbbb2');
  });

  it('keeps a run, its Stop and its result for the panel opened again', async () => {
    const slow = held();
    const stops = { 'POST /api/stops/x': () => ({ state: 'stopped' }) };
    const first = await screen({ [POST]: () => slow.promise });
    select(await first.tree()).props.onChange({ target: { value: 'aaaaaaaa1' } });
    await first.press('Suggest notes');
    first.leave();

    const again = await screen({ [POST]: () => slow.promise, ...stops }, 'bbbbbbbb2', false);
    assert.match(await again.text(), /Reading “Newest”…/);
    assert.equal(select(await again.tree()).props.value, 'aaaaaaaa1');
    button(await again.tree(), 'Stop');
    slow.give(done);
    assert.match(await again.text(), /“Newest”: 3 notes proposed\./);
    assert.equal(again.seen.rereads, 1);
    again.leave();

    const later = await screen({}, 'bbbbbbbb2', false);
    assert.match(await later.text(), /“Newest”: 3 notes proposed\./);
    assert.equal(later.seen.rereads, 0);
  });

  it('can be stopped from the panel opened again', async () => {
    const slow = held();
    const first = await screen({ [POST]: () => slow.promise });
    await first.press('Suggest notes');
    first.leave();
    const again = await screen({ 'POST /api/stops/x': () => ({ state: 'stopped' }) }, 'bbbbbbbb2', false);
    assert.match(await again.press('Stop'), /Stopped\./);
    assert.equal(again.seen.rereads, 1);
    slow.give(done);
  });

  it('names who wrote a suggested note, on both layouts', async () => {
    const note = {
      id: 'n1', title: '', content: 'Prefers tabs.', tier: 'personal', state: 'candidate',
      proposed_by: 'suggested:owner:12345678', source_session_id: 'bbbbbbbb2', rationale: '',
      created_at: 1, expires_at: null, block_reason: null, supersedes: null,
      origin_privacy: 'api_ok', origin_local_only: false, conflicts_with: [],
    };
    gateway({ 'GET /api/memory/curated': () => ({ notes: [note] }) });
    const view = mount(CuratedMemoryPanel, { activeSessionId: null });
    assert.match(words(await view.settle()), /From a local model you asked in chat bbbbbbbb/);
    assert.equal(cameFrom(note), 'From a local model you asked, in chat bbbbbbbb');
  });

  it('is in the memory panel, which reads its list again when told', async () => {
    let reads = 0;
    gateway({ 'GET /api/memory/curated': () => (reads++, { notes: [] }) });
    const view = mount(CuratedMemoryPanel, { activeSessionId: 'bbbbbbbb2' });
    const part = elements(await view.settle()).find((e) => e.type === SuggestNotes);
    assert.equal(part.props.activeSessionId, 'bbbbbbbb2');
    part.props.onDone();
    await view.settle();
    assert.equal(reads, 2);
  });
});
