// The inbox panel and its phones, run against a stand-in gateway: a read that
// fails is said to have failed, never shown as none or 0.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { NeedsYouInboxPanel, PhonesSection } = await import('./NeedsYouInboxPanel.tsx');

const lost = () => Promise.reject(new TypeError('lost'));
const bad = [lost, () => answer(500, { error: 'no' }), () => ({ something: 'else' }), () => null];

const phone = { id: 'd1', kind: 'device', name: 'Pocket', scopes: ['read_approvals'], active: true, expires_at: 1900000000 };
const card = { id: 'c1', title: 'A made-up card', summary: 's', kind: 'approval', payload_hash: 'abcdef', expires_at: '' };
const inbox = (cards = []) => ({ counts: { needs_you: cards.length, working: 0, unread: 0 }, needs_you: cards, working: [], unread: [] });
const lanes = { lanes: [{ key: 'waiting', label: 'Waiting for you', count: 0, items: [] }] };

const stand = (more) =>
  gateway({
    'GET /api/principals': () => [phone],
    'GET /api/inbox': () => inbox(),
    'GET /api/inbox/lanes': () => lanes,
    'GET /api/inbox/stream': () => ({}),
    ...more,
  });

async function open(Screen, more) {
  stand(more);
  const screen = mount(Screen);
  await screen.settle();
  return screen;
}

const counts = (tree) =>
  elements(tree)
    .filter((e) => e.type === 'button')
    .map((e) => words(e).trim())
    .filter((w) => /^(Needs You|Working|Unread) \(/.test(w));
const lanesShown = (tree) => elements(tree).some((e) => e.props.lanes);

describe('the list of phones', () => {
  it('is not called empty when it cannot be read, and can be read again', async () => {
    for (const [i, reply] of bad.entries()) {
      const screen = await open(PhonesSection, { 'GET /api/principals': (n) => (n === 0 ? reply() : [phone]) });
      let tree = await screen.settle();
      assert.match(words(tree), /The list of phones could not be read\./, String(i));
      assert.doesNotMatch(words(tree), /No phones added|Reading the list|from the last time/, String(i));
      button(tree, 'Try again').props.onClick();
      tree = await screen.settle();
      assert.match(words(tree), /Pocket/);
      assert.doesNotMatch(words(tree), /could not be read/);
      screen.unmount();
    }
  });

  it('is called empty only after a read that found none', async () => {
    let give;
    const slow = new Promise((resolve) => (give = resolve));
    const screen = await open(PhonesSection, { 'GET /api/principals': () => slow });
    assert.match(words(await screen.settle()), /Reading the list of phones/);
    assert.doesNotMatch(words(await screen.settle()), /No phones added/);
    give([]);
    assert.match(words(await screen.settle()), /No phones added\./);
    screen.unmount();
  });

  it('keeps what was read before and says that it is older', async () => {
    const screen = await open(PhonesSection, {
      'GET /api/principals': (n) => (n === 0 ? [phone] : lost()),
      'DELETE /api/principals/d1': () => ({}),
    });
    button(await screen.settle(), 'Remove').props.onClick();
    const text = words(await screen.settle());
    assert.match(text, /could not be read\. What is shown is from the last time it was read\./);
    assert.match(text, /Pocket/);
    screen.unmount();
  });
});

describe('the inbox', () => {
  it('shows no count of 0 and no empty bucket when it cannot be read', async () => {
    for (const [i, reply] of bad.entries()) {
      const screen = await open(NeedsYouInboxPanel, { 'GET /api/inbox': (n) => (n === 0 ? reply() : inbox()) });
      let tree = await screen.settle();
      assert.match(words(tree), /The inbox could not be read\./, String(i));
      assert.doesNotMatch(words(tree), /No items in this bucket/, String(i));
      assert.deepEqual(counts(tree), ['Needs You (unknown)', 'Working (unknown)', 'Unread (unknown)'], String(i));
      button(tree, 'Try again').props.onClick();
      tree = await screen.settle();
      assert.deepEqual(counts(tree), ['Needs You (0)', 'Working (0)', 'Unread (0)']);
      assert.match(words(tree), /No items in this bucket/);
      screen.unmount();
    }
  });

  it('after a failed refresh keeps the cards it had, but no old count or empty bucket', async () => {
    for (const cards of [[card], []]) {
      const screen = await open(NeedsYouInboxPanel, { 'GET /api/inbox': (n) => (n === 0 ? inbox(cards) : lost()) });
      button(await screen.settle(), 'Refresh').props.onClick();
      const tree = await screen.settle();
      assert.deepEqual(counts(tree), ['Needs You (unknown)', 'Working (unknown)', 'Unread (unknown)']);
      assert.doesNotMatch(words(tree), /No items in this bucket/);
      assert.equal(/A made-up card/.test(words(tree)), cards.length > 0);
      assert.equal(/from the last time/.test(words(tree)), cards.length > 0);
      screen.unmount();
    }
  });

  it('shows no count from before once the stream says the counts are not known', async () => {
    stand({ 'GET /api/inbox': () => inbox([card]) });
    const rest = globalThis.fetch;
    let stream;
    const live = new ReadableStream({ start: (c) => (stream = c) });
    globalThis.fetch = (input, init) =>
      input === '/api/inbox/stream' ? Promise.resolve(new Response(live)) : rest(input, init);
    const send = (text) => stream.enqueue(new TextEncoder().encode(text));
    const screen = mount(NeedsYouInboxPanel);
    // The first read is answered before the stream's first frame.
    await screen.settle();
    send('event: counts\ndata: {"needs_you":3,"working":2,"unread":1}\n\n');
    let tree = await screen.settle();
    assert.deepEqual(counts(tree), ['Needs You (3)', 'Working (2)', 'Unread (1)']);
    send('event: counts-unknown\ndata: {}\n\n');
    tree = await screen.settle();
    assert.deepEqual(counts(tree), ['Needs You (unknown)', 'Working (unknown)', 'Unread (unknown)']);
    assert.ok(!lanesShown(tree));
    button(tree, 'Working (unknown)').props.onClick();
    tree = await screen.settle();
    assert.doesNotMatch(words(tree), /No items in this bucket/);
    send('event: counts\ndata: {"needs_you":1,"working":0,"unread":0}\n\n');
    tree = await screen.settle();
    assert.deepEqual(counts(tree), ['Needs You (1)', 'Working (0)', 'Unread (0)']);
    assert.ok(lanesShown(tree));
    stream.close();
    screen.unmount();
  });

  it('names the agent that asked, and says nothing about one it was not told of', async () => {
    for (const [name, shown] of [['coder', true], [null, false], [undefined, false]]) {
      const question = { ...card, kind: 'question', asked_by_name: name };
      const screen = await open(NeedsYouInboxPanel, { 'GET /api/inbox': () => inbox([question]) });
      const text = words(await screen.settle());
      assert.match(text, /A made-up card/);
      assert.equal(/Asked by agent coder/.test(text), shown, String(name));
      assert.equal(/Asked by/.test(text), shown, String(name));
      screen.unmount();
    }
  });

  it('says when the overview of chats cannot be read, and takes the old one off', async () => {
    for (const [i, reply] of bad.entries()) {
      const screen = await open(NeedsYouInboxPanel, { 'GET /api/inbox/lanes': (n) => (n === 0 ? lanes : reply()) });
      let tree = await screen.settle();
      assert.ok(lanesShown(tree));
      button(tree, 'Refresh').props.onClick();
      tree = await screen.settle();
      assert.match(words(tree), /The overview of chats could not be read\./, String(i));
      assert.ok(!lanesShown(tree), String(i));
      // The inbox itself was read.
      assert.doesNotMatch(words(tree), /The inbox could not/);
      assert.equal(counts(tree)[0], 'Needs You (0)');
      screen.unmount();
    }
  });
});
