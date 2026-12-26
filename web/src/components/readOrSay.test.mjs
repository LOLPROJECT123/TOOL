// The shared way of reading for a panel, and what the phones do with it: a
// failure after a good read and the other way round, late answers, refusals.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { lists, readNote, useRead } = await import('./readOrSay.tsx');
const { PhonesSection } = await import('./NeedsYouInboxPanel.tsx');

const lost = () => Promise.reject(new TypeError('lost'));
const refused = () => answer(500, { error: 'The disk is full.' });

let read;
/** Renders the probe again, as a change of its address would. */
let show;
let done = [];
function Probe(props) {
  [, show] = globalThis.standInReact.useState(0);
  read = useRead(props.url, (b) => lists(b, 'rows'), (data) => done.push(data));
  return { type: 'div', props: { children: readNote([['the rows', read]], !!read.data) } };
}

async function probe(reply, b = () => ({ rows: ['b'] })) {
  gateway({ 'GET /a': reply, 'GET /b': b });
  done = [];
  const props = { url: '/a' };
  const screen = mount(Probe, props);
  await screen.settle();
  return {
    props,
    text: async () => words(await screen.settle()),
    tree: () => screen.settle(),
    leave: screen.unmount,
    async go(url) {
      props.url = url;
      show((n) => n + 1);
      await screen.settle();
    },
  };
}

/** The status region, with the words in it. */
const region = (tree) => elements(tree).find((e) => e.props.role === 'status');

describe('a read', () => {
  it('has its status region on the screen before there is anything to say', async () => {
    const slow = held();
    const p = await probe(() => slow.promise);
    const before = region(await p.tree());
    assert.ok(before);
    assert.equal(words(before), '');
    slow.give(refused());
    assert.match(words(region(await p.tree())), /The rows could not be read\. The disk is full\./);
  });

  it('that fails after a good one says so, and says the rows are older', async () => {
    const p = await probe((n) => (n === 0 ? { rows: ['old'] } : lost()));
    assert.equal(await p.text(), '');
    await read.again();
    assert.match(await p.text(), /could not be read\. What is shown is from the last time it was read\./);
    assert.deepEqual(read.data.rows, ['old']);
    assert.equal(read.problem, 'failed');
  });

  it('that succeeds after a failed one takes the failure away', async () => {
    const p = await probe((n) => (n === 0 ? lost() : { rows: ['new'] }));
    button(await p.tree(), 'Try again').props.onClick();
    assert.equal(await p.text(), '');
    assert.deepEqual(read.data.rows, ['new']);
    assert.equal(read.problem, null);
  });

  it('cannot be asked for twice, and a second failure is said anew', async () => {
    const slow = held();
    const p = await probe((n) => (n === 0 ? lost() : slow.promise));
    button(await p.tree(), 'Try again').props.onClick();
    const tree = await p.tree();
    const waiting = button(tree, 'Reading…');
    assert.equal(waiting.props['aria-disabled'], true);
    assert.equal(waiting.props.disabled, undefined);
    // Pressed again, it asks for nothing: the gateway is not called.
    const before = globalThis.fetch;
    let asked = 0;
    globalThis.fetch = (...a) => (asked++, before(...a));
    waiting.props.onClick();
    assert.equal(asked, 0);
    globalThis.fetch = before;
    assert.doesNotMatch(words(tree), /could not be read/);
    slow.give(refused());
    assert.match(await p.text(), /could not be read/);
    assert.equal(button(await p.tree(), 'Try again').props['aria-disabled'], false);
  });

  it('counts only the newest answer', async () => {
    for (const late of [{ rows: ['late'] }, answer(500, {})]) {
      const slow = held();
      const p = await probe((n) => (n === 0 ? slow.promise : { rows: ['newest'] }));
      await read.again();
      await p.tree();
      slow.give(late);
      assert.equal(await p.text(), '');
      assert.deepEqual(read.data.rows, ['newest']);
    }
  });

  it('of one address is not shown for another', async () => {
    const slow = held();
    const p = await probe((n) => (n === 0 ? { rows: ['a'] } : slow.promise));
    // A second read of the first address is still out when the address changes.
    p.props.url = '/b';
    void read.again();
    await p.tree();
    assert.deepEqual(read.data.rows, ['b']);
    slow.give({ rows: ['a, late'] });
    await p.tree();
    assert.deepEqual(read.data.rows, ['b']);
  });

  it('asked for by an action begun on another address reads the one shown now', async () => {
    // The new address has been read by then.
    const p = await probe(() => ({ rows: ['a'] }));
    const old = read.again;
    await p.go('/b');
    await old();
    await p.tree();
    assert.deepEqual(read.data.rows, ['b']);

    // And while the new address is still being read.
    const slow = held();
    const q = await probe(() => ({ rows: ['a'] }), () => slow.promise);
    const earlier = read.again;
    await q.go('/b');
    void earlier();
    await q.tree();
    slow.give({ rows: ['b'] });
    await q.tree();
    assert.deepEqual(read.data.rows, ['b']);
  });

  it('under way is dropped when there is no address any more or the page is left', async () => {
    for (const leave of [(p) => p.go(null), (p) => p.leave()]) {
      const slow = held();
      const p = await probe(() => slow.promise);
      await leave(p);
      slow.give({ rows: ['late'] });
      await p.tree();
      assert.deepEqual(done, []);
    }
  });

  it('that succeeds moves the focus to its section only if the button had it', async () => {
    for (const [had, moved] of [[true, 1], [false, 0]]) {
      let focused = 0;
      const heading = { focus: () => focused++ };
      const button_ = { isConnected: false, closest: () => ({ parentElement: { querySelector: () => heading } }) };
      const p = await probe((n) => (n === 0 ? lost() : { rows: ['a'] }));
      globalThis.document.body = {};
      globalThis.document.activeElement = had ? button_ : {};
      button(await p.tree(), 'Try again').props.onClick({ currentTarget: button_ });
      // The button is gone by now.
      globalThis.document.activeElement = globalThis.document.body;
      await p.tree();
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(focused, moved);
    }
  });

  it('is not shown where there is nothing to read', async () => {
    const p = await probe(() => ({ rows: ['a'] }));
    p.props.url = null;
    void read.again();
    await p.tree();
    assert.equal(read.data, null);
  });

  it('that is refused for who asks says so, offers no retry and keeps nothing', async () => {
    for (const [status, said] of [[401, /not signed in\. Sign in again\./], [403, /you are not allowed to see it\./]]) {
      const p = await probe((n) => (n === 0 ? { rows: ['old'] } : answer(status, { error: 'no' })));
      await read.again();
      const tree = await p.tree();
      assert.match(words(tree), said);
      assert.doesNotMatch(words(tree), /last time/);
      assert.ok(!elements(tree).some((e) => e.type === 'button'));
      assert.equal(read.data, null);
    }
  });
});

const phone = { id: 'd1', kind: 'device', name: 'Pocket', scopes: ['read_approvals'], active: true, expires_at: 1900000000 };

async function phones(principals, remove = () => ({})) {
  gateway({ 'GET /api/principals': principals, 'DELETE /api/principals/d1': remove });
  const screen = mount(PhonesSection);
  await screen.settle();
  return screen;
}

describe('the phones', () => {
  it('are taken off when they may no longer be listed', async () => {
    const screen = await phones((n) => (n === 0 ? [phone] : answer(401, {})));
    button(await screen.settle(), 'Remove').props.onClick();
    const text = words(await screen.settle());
    assert.match(text, /not signed in/);
    assert.doesNotMatch(text, /can list|No phones added/);
  });

  it('after a removal that was lost, it is not called a failure', async () => {
    const screen = await phones(() => [phone], lost);
    button(await screen.settle(), 'Remove').props.onClick();
    assert.match(words(await screen.settle()), /Could not confirm that Pocket was removed\./);
  });

  it('say what a lost answer to adding one leaves open', async () => {
    for (const reply of [lost, () => ({})]) {
      gateway({ 'GET /api/principals': () => [], 'POST /api/principals/devices': reply });
      const screen = mount(PhonesSection);
      const name = (await screen.settle()) && elements(screen.tree).find((e) => e.props.placeholder === 'Phone name');
      name.props.onChange({ target: { value: 'Pocket' } });
      button(await screen.settle(), 'Add phone').props.onClick();
      const text = words(await screen.settle());
      assert.match(text, /Could not confirm that Pocket was added\. It may be in the list with a code nobody saw: if so, remove it there\./);
      assert.doesNotMatch(text, /Phone added/);
    }
  });

  it('are not replaced by a late answer', async () => {
    const slow = held();
    const screen = await phones((n) => (n === 0 ? [phone] : n === 1 ? slow.promise : [{ ...phone, name: 'Newer' }]));
    button(await screen.settle(), 'Remove').props.onClick();
    await screen.settle();
    button(await screen.settle(), 'Remove').props.onClick();
    await screen.settle();
    slow.give([{ ...phone, name: 'Late' }]);
    const text = words(await screen.settle());
    assert.match(text, /Newer/);
    assert.doesNotMatch(text, /Late/);
  });
});
