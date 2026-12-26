// The card shows what the picker answered and nothing else.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { RouteCard, UNREACHED, UNREADABLE, CHATS_UNREAD, SLOW } = await import('./RouteCard.tsx');

const CHATS = [
  { id: 's1', title: 'Ledger work', privacy_class: 'local_only' },
  { id: 's2', title: 'Notes', privacy_class: 'api_ok' },
  { id: 's3', title: 'Old', privacy_class: 'fleet' },
];
const RESOLVE = 'POST /api/model-picker/resolve';

const picked = (model, extra = {}) => ({
  provider: 'ollama',
  model_id: model,
  name: model,
  status: 'chosen',
  reasons: ['Runs on this computer, with no provider charge.'],
  runners_up: [{ model: { provider: 'llamacpp', model_id: 'other.gguf' }, why_not: 'It is not running.' }],
  effort: 'high',
  privacy_class: 'local_only',
  ...extra,
});

/** A gateway that records every request the card makes. */
function stand(resolve) {
  const sent = [];
  gateway({ 'GET /api/sessions': () => CHATS, [RESOLVE]: resolve });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    sent.push({ url: input, method: init?.method ?? 'GET', body: init?.body ? JSON.parse(init.body) : null });
    return real(input, init);
  };
  return sent;
}

const box = (view) => find(view.tree, (e) => e.props['aria-label'] === 'Message to explain');
const chats = (view) => find(view.tree, (e) => e.props['aria-label'] === 'Chat');
const ask = (view) => find(view.tree, (e) => e.type === 'button' && ['Explain choice', 'Asking…'].includes(words(e).trim()));
const off = (view) => ask(view).props['aria-disabled'];
const level = (view) => find(view.tree, (e) => e.props['aria-label'] === 'Privacy level').props.value;

async function filled(prompt = 'Plan the ledger') {
  const view = mount(RouteCard);
  await view.settle();
  chats(view).props.onChange({ target: { value: 's1' } });
  await view.settle();
  box(view).props.onChange({ target: { value: prompt } });
  await view.settle();
  return view;
}

const press = async (view) => {
  ask(view).props.onClick();
  await view.settle();
};

describe('the card that explains a choice', () => {
  it('shows the model, the reasons, what was left out and why', async () => {
    const sent = stand(() => picked('tiny:1b'));
    const view = await filled();
    await press(view);
    const text = words(view.tree);
    assert.match(text, /Picked: tiny:1b \(ollama\)/);
    assert.match(text, /Runs on this computer, with no provider charge\./);
    assert.match(text, /other\.gguf \(llamacpp\): It is not running\./);
    assert.match(text, /Effort used: High\. Privacy level used: Local Only\./);
    // No price, speed-up or tier the answer did not hold.
    assert.doesNotMatch(text, /\$|speedup|Tier|qwen3/i);
    // It asks the picker and reads the chats: no message is sent, and the pick is not to be saved.
    assert.deepEqual(sent.map((s) => `${s.method} ${s.url}`), ['GET /api/sessions', RESOLVE]);
    assert.deepEqual(sent[1].body, { session_id: 's1', privacy_class: 'local_only', prompt: 'Plan the ledger', explain: true });
    assert.match(text, /Nothing is sent or saved\./);
    assert.match(text, /Turn on Automatic for a chat in the model list beside the message box\./);
  });

  it("starts at the chosen chat's own privacy level", async () => {
    const sent = stand(() => picked('tiny:1b'));
    const view = mount(RouteCard);
    await view.settle();
    for (const [id, want] of [['s2', 'api_ok'], ['s3', 'fleet'], ['s1', 'local_only'], ['', 'local_only']]) {
      chats(view).props.onChange({ target: { value: id } });
      await view.settle();
      assert.equal(level(view), want, id);
    }
    chats(view).props.onChange({ target: { value: 's2' } });
    box(view).props.onChange({ target: { value: 'hello' } });
    await view.settle();
    await press(view);
    assert.equal(sent.at(-1).body.privacy_class, 'api_ok');
  });

  it('asks on Enter in the message field', async () => {
    const sent = stand(() => picked('tiny:1b'));
    const view = await filled();
    box(view).props.onKeyDown({ key: 'a' });
    await view.settle();
    assert.equal(sent.length, 1);
    box(view).props.onKeyDown({ key: 'Enter' });
    await view.settle();
    assert.match(words(view.tree), /Picked: tiny:1b/);
  });

  it('keeps the button focusable while asking, and asks only once', async () => {
    const first = held();
    const sent = stand(() => first.promise);
    const view = await filled();
    await press(view);
    assert.equal(off(view), true);
    assert.equal(ask(view).props.disabled, undefined);
    await press(view);
    assert.equal(sent.filter((s) => s.method === 'POST').length, 1);
    first.give(picked('tiny:1b'));
    await view.settle();
    assert.equal(off(view), false);
  });

  it('says TOOL was slow when the time runs out', async () => {
    stand(() => picked('tiny:1b'));
    const view = await filled();
    const real = globalThis.fetch;
    const clock = globalThis.window.setTimeout;
    let ring;
    globalThis.window.setTimeout = (fn) => (ring = fn);
    globalThis.fetch = (input, init) =>
      new Promise((resolve, reject) => init.signal.addEventListener('abort', () => reject(new Error('aborted'))));
    try {
      await press(view);
      ring();
      await view.settle();
      assert.ok(words(view.tree).includes(SLOW));
      assert.ok(!words(view.tree).includes(UNREACHED));
      assert.equal(box(view).props.value, 'Plan the ledger');
    } finally {
      globalThis.window.setTimeout = clock;
      globalThis.fetch = real;
    }
  });

  it('waits for a chat and a message', async () => {
    stand(() => picked('tiny:1b'));
    const view = mount(RouteCard);
    assert.match(words(view.tree), /Reading your chats…/);
    await view.settle();
    assert.doesNotMatch(words(view.tree), /Reading your chats/);
    assert.equal(off(view), true);
    box(view).props.onChange({ target: { value: 'hello' } });
    await view.settle();
    assert.equal(off(view), true);
    chats(view).props.onChange({ target: { value: 's1' } });
    await view.settle();
    assert.equal(off(view), false);
  });

  it("says the gateway's reason and keeps what was typed", async () => {
    const why = 'This chat is not set to Automatic. It uses the model you chose.';
    stand(() => answer(409, { error: why }));
    const view = await filled();
    await press(view);
    assert.ok(words(view.tree).includes(why));
    assert.equal(box(view).props.value, 'Plan the ledger');
    assert.equal(chats(view).props.value, 's1');
    assert.doesNotMatch(words(view.tree), /Picked/);
  });

  it('says so when the gateway cannot be reached', async () => {
    stand(() => Promise.reject(new Error('offline')));
    const view = await filled();
    await press(view);
    assert.ok(words(view.tree).includes(UNREACHED));
    assert.equal(box(view).props.value, 'Plan the ledger');
    assert.equal(off(view), false);
  });

  it('shows nothing of an answer it cannot read', async () => {
    stand(() => picked('tiny:1b', { reasons: undefined }));
    const view = await filled();
    await press(view);
    assert.ok(words(view.tree).includes(UNREADABLE));
    assert.doesNotMatch(words(view.tree), /Picked/);
  });

  it('never lets a late answer replace a newer one', async () => {
    const first = held();
    stand((n) => (n === 0 ? first.promise : picked('newer:2b')));
    const view = await filled();
    await press(view);
    box(view).props.onChange({ target: { value: 'Plan the ledger again' } });
    await view.settle();
    await press(view);
    assert.match(words(view.tree), /newer:2b/);
    first.give(picked('older:1b'));
    await view.settle();
    assert.match(words(view.tree), /newer:2b/);
    assert.doesNotMatch(words(view.tree), /older:1b/);
  });

  it('drops the answer once the question changes', async () => {
    stand(() => picked('tiny:1b'));
    const view = await filled();
    await press(view);
    chats(view).props.onChange({ target: { value: 's2' } });
    await view.settle();
    assert.doesNotMatch(words(view.tree), /tiny:1b/);
  });

  it('says so when the chats cannot be read, and reads them again when asked', async () => {
    gateway({ 'GET /api/sessions': (n) => (n === 0 ? answer(500, {}) : CHATS) });
    const view = mount(RouteCard);
    await view.settle();
    assert.ok(words(view.tree).includes(CHATS_UNREAD));
    button(view.tree, 'Try again').props.onClick();
    await view.settle();
    assert.ok(!words(view.tree).includes(CHATS_UNREAD));
    assert.equal(elements(chats(view)).filter((e) => e.type === 'option').length, 4);
  });
});
