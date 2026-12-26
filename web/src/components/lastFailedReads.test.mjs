// The waiting messages, "Automatic", the library search and the agent tokens,
// run against a gateway whose reads fail: none may then read as none or as off.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

globalThis.window.setTimeout = (run) => setTimeout(run, 0);
globalThis.window.clearTimeout = (timer) => clearTimeout(timer);

const { useChatQueue } = await import('./ChatQueue.tsx');
const { autoChats, SETTING_UNREAD } = await import('./autoModel.ts');
const { Automatic } = await import('./ModelPicker.tsx');
const { default: LibraryScreen } = await import('../mobile/library/LibraryScreen.tsx');
const { AgentWorktreesPanel } = await import('./AgentWorktreesPanel.tsx');

const lost = () => Promise.reject(new TypeError('lost'));
const later = () => new Promise((done) => setTimeout(done, 20));
const reply = (status, body) => new Response(JSON.stringify(body), { status });

describe('the waiting messages', () => {
  const Queue = () => useChatQueue({ sessionId: 'a', watching: false, currentModel: 'm', onSent: () => {} }).panel || { type: 'div', props: {} };
  const item = { id: '1', state: 'queued', text: 'mine', provider: 'p', model_id: 'm', note: null, changed: null };

  it('that could not be read say so and offer another look', async () => {
    for (const first of [lost, () => answer(500, { error: 'The queue is shut.' })]) {
      gateway({
        'GET /api/chat-queue/a': (n) => (n === 0 ? first() : { items: [item], paused: null, running: false, waiting_for_you: false }),
      });
      const screen = mount(Queue);
      let tree = await screen.settle();
      assert.match(words(tree), /Could not reach the gateway|The queue is shut\./);
      assert.doesNotMatch(words(tree), /Nothing is waiting/);
      button(tree, 'Try again').props.onClick();
      tree = await screen.settle();
      assert.match(words(tree), /mine/);
      assert.doesNotMatch(words(tree), /Could not reach|shut/);
      screen.unmount();
    }
  });
});

const idle = (...items) => ({ items, paused: null, running: false, waiting_for_you: false });
const mine = { id: '1', state: 'queued', text: 'mine', provider: 'p', model_id: 'm', note: null, changed: null };

/** The hook in a probe whose chat a test can change. */
function chat() {
  const shown = { sid: 'a' };
  const Queue = () => {
    [, shown.render] = globalThis.standInReact.useState(0);
    return useChatQueue({ sessionId: shown.sid, watching: false, currentModel: 'm', onSent: () => {} }).panel || { type: 'div', props: {} };
  };
  const open = (screen) => async (sid) => {
    shown.sid = sid;
    shown.render((n) => n + 1);
    return screen.settle();
  };
  return { Queue, open };
}

describe('waiting messages and what was read before', () => {
  it('a look begun on a chat that was left says nothing about the one shown', async () => {
    for (const [older, ofB, ofA] of [
      // A's good answer must not clear B's failure, nor its failure mark B.
      [idle(), () => answer(500, { error: 'B is shut.' }), idle(mine)],
      [idle(mine), () => idle({ ...mine, text: 'of b' }), answer(500, { error: 'A is shut.' })],
    ]) {
      const slow = held();
      gateway({ 'GET /api/chat-queue/a': (n) => (n === 0 ? answer(500, { error: 'First.' }) : slow.promise), 'GET /api/chat-queue/b': ofB });
      const { Queue, open } = chat();
      const screen = mount(Queue);
      button(await screen.settle(), 'Try again').props.onClick();
      await screen.settle();
      await open(screen)('b');
      slow.give(ofA);
      const text = words(await screen.settle());
      if (older.items.length) assert.doesNotMatch(text, /A is shut/);
      else assert.match(text, /B is shut\./);
      screen.unmount();
    }
  });

  const removeAll = (tree) => button(tree, 'Remove all');
  /** A list that was read and whose next look, asked for by an edit, fails. */
  const failing = async (next) => {
    let put = 0;
    let changed = false;
    gateway({
      'GET /api/chat-queue/a': () => (changed ? next() : idle(mine)),
      'POST /api/chat-queue/a/items/1/now': () => idle(mine),
      'PUT /api/chat-queue/a/items/1': () => (put++, idle(mine)),
    });
    const screen = mount(chat().Queue);
    await screen.settle();
    return { screen, puts: () => put, change: () => (changed = true) };
  };

  it('that could not be read again are called older and are not all removed', async () => {
    const slow = held();
    gateway({ 'GET /api/chat-queue/a': (n) => (n === 0 ? idle(mine) : slow.promise) });
    const screen = mount(chat().Queue);
    let tree = await screen.settle();
    assert.equal(removeAll(tree).props.disabled, false);
    slow.give(answer(500, { error: 'Shut.' }));
    await later();
    tree = await screen.settle();
    assert.match(words(tree), /What is shown is from the last time it was read\./);
    assert.equal(removeAll(tree).props.disabled, true);
    screen.unmount();
  });

  it('are taken off after a sign-in or permission refusal; only a sign-in is looked at again', async () => {
    for (const [status, said] of [[401, /not signed in\. Sign in again\./], [403, /not allowed to see them\./]]) {
      gateway({ 'GET /api/chat-queue/a': (n) => (n === 0 ? idle(mine) : answer(status, {})) });
      const screen = mount(chat().Queue);
      await screen.settle();
      await later();
      await screen.settle();
      await later();
      const tree = await screen.settle();
      assert.match(words(tree), said);
      assert.doesNotMatch(words(tree), /mine/);
      assert.equal(elements(tree).some((e) => e.type === 'button' && words(e).trim() === 'Try again'), status === 401);
      screen.unmount();
    }
  });

  /** An edit of "mine" with `typed` in the box; nothing polls. `get` answers the
   *  reads after the first. */
  const editing = async (typed, get, put = () => idle(mine)) => {
    const sent = [];
    gateway({
      'GET /api/chat-queue/a': (n) => (n === 0 ? idle(mine) : get(n)),
      'PUT /api/chat-queue/a/items/1': (n, options) => (sent.push(n), put(n, options)),
    });
    const screen = mount(chat().Queue);
    button(await screen.settle(), 'Edit').props.onClick();
    const box = async () => elements(await screen.settle()).find((e) => e.type === 'textarea');
    const type = async (text) => (await box()).props.onChange({ target: { value: text } });
    await type(typed);
    const press = async (name) => button(await screen.settle(), name).props.onClick();
    return { screen, sent, box, type, press };
  };
  const still = async (run) => {
    const timeout = globalThis.window.setTimeout;
    globalThis.window.setTimeout = () => 0;
    try {
      await run();
    } finally {
      globalThis.window.setTimeout = timeout;
    }
  };

  it('a save that was cancelled during its read does nothing', async () => {
    await still(async () => {
      for (const stored of [mine, { ...mine, text: 'theirs' }]) {
        const slow = held();
        const { screen, sent, box, press } = await editing('typed', () => slow.promise);
        await press('Save');
        await press('Cancel');
        slow.give(idle(stored));
        assert.equal(await box(), undefined);
        assert.equal(sent.length, 0);
        assert.doesNotMatch(words(await screen.settle()), /changed elsewhere|saved/);
        screen.unmount();
      }
    });
  });

  it('what is typed during a save is kept or saved', async () => {
    await still(async () => {
      // Typed during the read, over a text changed elsewhere: kept.
      const slow = held();
      const first = await editing('typed', () => slow.promise);
      await first.press('Save');
      await first.type('typed more');
      slow.give(idle({ ...mine, text: 'theirs' }));
      assert.equal((await first.box()).props.value, 'typed more');
      first.screen.unmount();

      // Typed during the write: the box stays open with it.
      const write = held();
      const second = await editing('typed', () => idle(mine), () => write.promise);
      await second.press('Save');
      await second.screen.settle();
      await second.type('typed more');
      write.give(idle({ ...mine, text: 'typed' }));
      assert.equal((await second.box()).props.value, 'typed more');
      second.screen.unmount();
    });
  });

  it('a second press does not save twice or call the text changed elsewhere', async () => {
    await still(async () => {
      const slow = held();
      const { screen, sent, press } = await editing('typed', () => slow.promise);
      await press('Save');
      await press('Save');
      slow.give(idle(mine));
      await screen.settle();
      assert.equal(sent.length, 1);
      screen.unmount();
    });
  });

  it('after a save whose answer was lost, saving again finds it saved', async () => {
    await still(async () => {
      let text = 'mine';
      // The write reaches the gateway; its answer does not come back.
      const { screen, sent, box, press } = await editing(' typed ', () => idle({ ...mine, text }), () => ((text = 'typed'), lost()));
      await press('Save');
      assert.match(words(await screen.settle()), /Could not reach/);
      await press('Save');
      assert.equal(await box(), undefined);
      assert.doesNotMatch(words(await screen.settle()), /changed elsewhere|Could not reach/);
      assert.equal(sent.length, 1);
      screen.unmount();
    });
  });

  it('a look from an earlier visit to the same chat is dropped', async () => {
    const slow = held();
    gateway({
      'GET /api/chat-queue/a': (n) => (n === 0 ? answer(500, { error: 'First.' }) : n === 1 ? slow.promise : idle(mine)),
      'GET /api/chat-queue/b': () => idle(),
    });
    const { Queue, open } = chat();
    const screen = mount(Queue);
    button(await screen.settle(), 'Try again').props.onClick();
    await screen.settle();
    await open(screen)('b');
    await open(screen)('a');
    slow.give(answer(500, { error: 'Old.' }));
    const text = words(await screen.settle());
    assert.doesNotMatch(text, /Old\./);
    assert.match(text, /mine/);
    screen.unmount();
  });

  it('are not edited over a text that was changed elsewhere', async () => {
    for (const [next, said, saved] of [
      [() => idle({ ...mine, text: 'theirs' }), /changed elsewhere to “theirs”\. Nothing was saved/, 1],
      [() => answer(500, {}), /could not be read, so nothing was saved/, 0],
      [() => idle({ ...mine, id: '2' }), /no longer waiting/, 0],
    ]) {
      // Nothing polls here, so the change is seen only by the read that Save makes.
      const timeout = globalThis.window.setTimeout;
      globalThis.window.setTimeout = () => 0;
      const { screen, puts, change } = await failing(next);
      button(await screen.settle(), 'Edit').props.onClick();
      let tree = await screen.settle();
      change();
      button(tree, 'Save').props.onClick();
      tree = await screen.settle();
      assert.match(words(tree), said);
      assert.equal(puts(), 0);
      // Saved again, knowing what it replaces.
      if (saved) {
        button(tree, 'Save').props.onClick();
        await screen.settle();
      }
      assert.equal(puts(), saved);
      screen.unmount();
      globalThis.window.setTimeout = timeout;
    }
  });
});

describe('the agent lists', () => {
  const row = { id: 'agent:x', kind: 'agent', active: true, expires_at: 2_000_000_000 };
  const open = async (principals, worktrees = () => ({ worktrees: [], device_claims: [] })) => {
    gateway({ 'GET /api/principals?with_counts=true': principals, 'GET /api/worktrees/agents': worktrees, 'GET /api/sessions': () => [] });
    const screen = mount(AgentWorktreesPanel);
    await screen.settle();
    return screen;
  };
  const again = async (screen) => {
    button(await screen.settle(), 'Refresh').props.onClick();
    return words(await screen.settle());
  };

  it('are taken off after a refusal', async () => {
    for (const status of [401, 403]) {
      const screen = await open((n) => (n === 0 ? { principals: [row], ended_not_shown: 0 } : answer(status, {})));
      assert.match(words(await screen.settle()), /Revoke/);
      assert.doesNotMatch(await again(screen), /Revoke/);
      screen.unmount();
    }
  });

  it('chat titles read before are taken off after a refusal', async () => {
    for (const status of [401, 403, 500]) {
      gateway({
        'GET /api/principals?with_counts=true': () => ({ principals: [], ended_not_shown: 0 }),
        'GET /api/worktrees/agents': () => ({ worktrees: [], device_claims: [] }),
        'GET /api/sessions': (n) => (n === 0 ? [{ id: 'abcdefgh', title: 'Old chat' }] : answer(status, {})),
      });
      const screen = mount(AgentWorktreesPanel);
      assert.match(words(await screen.settle()), /Old chat/);
      const text = await again(screen);
      assert.equal(/Old chat/.test(text), status === 500, `${status}`);
      screen.unmount();
    }
  });

  it('a malformed answer is a failed read', async () => {
    for (const [principals, worktrees] of [
      [() => ({}), undefined],
      [() => ({ principals: [], ended_not_shown: 0 }), () => ({ worktrees: [] })],
    ]) {
      const screen = await open(principals, worktrees);
      const text = words(await screen.settle());
      assert.match(text, /could not be reloaded/);
      assert.doesNotMatch(text, /No active agent tokens yet/);
      screen.unmount();
    }
  });

  it('a late answer of an earlier read is dropped', async () => {
    const slow = held();
    const screen = await open((n) => (n === 0 ? slow.promise : { principals: [row], ended_not_shown: 0 }));
    await again(screen);
    slow.give({ principals: [], ended_not_shown: 0 });
    assert.match(words(await screen.settle()), /Revoke/);
  });
});

describe('"Automatic" for a chat', () => {
  const stored = { mode: 'auto', effort: 'high', last_model: null };

  it('is not known after a failed read, until a read or a choice succeeds', async () => {
    let answers = [reply(500, {}), reply(200, stored)];
    const autos = autoChats(async () => answers.shift(), () => {});
    await autos.load('a');
    assert.equal(typeof autos.shown('a').unread, 'function');
    assert.equal(autos.shown('b').unread, undefined);
    autos.shown('a').unread();
    await later();
    assert.equal(autos.shown('a').unread, undefined);
    assert.equal(autos.shown('a').mode, 'auto');

    answers = [reply(500, {}), reply(200, stored)];
    await autos.load('a');
    const chosen = autos.choose('a', { mode: 'auto' });
    assert.equal(autos.shown('a').unread, undefined, 'a choice on its way says what is wanted');
    await chosen;
    assert.equal(autos.shown('a').unread, undefined);
    assert.equal(autos.shown('a').problem, null);
    assert.ok(SETTING_UNREAD);
  });

  const box = (tree) => elements(tree).find((e) => e.props.type === 'checkbox');

  it('is not known during the first read either, and can be read again after a lost save', async () => {
    const autos = autoChats(() => new Promise(() => {}), () => {});
    void autos.load('a');
    assert.equal(autos.shown('a').unknown, true);
    assert.equal(autos.shown('a').unread, undefined);
    assert.equal(autos.shown(null).unknown, undefined);

    const screen = mount(Automatic, { auto: { mode: 'fixed', effort: 'auto', problem: null, pinned: false, choose: () => {}, unknown: true }, pinned: false });
    const tree = await screen.settle();
    assert.equal(box(tree).props.disabled, true);
    assert.match(words(tree), /not known whether it is on/);

    // The save fails and nothing was ever read.
    const failing = autoChats(async () => reply(500, {}), () => {});
    await failing.choose('a', { mode: 'auto' });
    assert.equal(typeof failing.shown('a').unread, 'function');
  });

  it('is not shown as off while it is not known', async () => {
    let read = 0;
    const auto = { mode: 'fixed', effort: 'auto', problem: SETTING_UNREAD, pinned: false, choose: () => {}, unknown: true, unread: () => read++ };
    const screen = mount(Automatic, { auto, pinned: false });
    const tree = await screen.settle();
    assert.equal(box(tree).props.disabled, true);
    assert.match(words(tree), /not known whether it is on/);
    button(tree, 'Try again').props.onClick();
    assert.equal(read, 1);
    const good = mount(Automatic, { auto: { ...auto, problem: null, unknown: undefined, unread: undefined }, pinned: false });
    assert.equal(box(await good.settle()).props.disabled, false);
    assert.doesNotMatch(words(await good.settle()), /not known/);
  });
});

describe('a library search', () => {
  const searched = async (errors) => {
    globalThis.fetch = async (url) =>
      String(url).startsWith('/api/library/storage') ? reply(500, {}) : reply(200, { results: [], errors, truncated: false });
    const screen = mount(LibraryScreen);
    await screen.settle();
    await later();
    const text = words(await screen.settle());
    screen.unmount();
    return text;
  };

  it('says nothing about matches before the first search has answered', async () => {
    globalThis.fetch = () => new Promise(() => {});
    // The search waits a moment before it starts: here it never does.
    const timeout = globalThis.window.setTimeout;
    globalThis.window.setTimeout = () => 0;
    const screen = mount(LibraryScreen);
    assert.doesNotMatch(words(await screen.settle()), /No matching items/);
    screen.unmount();
    globalThis.window.setTimeout = timeout;
  });

  it('that could not search everything does not say that there is no match', async () => {
    assert.match(await searched([]), /No matching items found\./);
    const text = await searched(['The chats could not be searched.']);
    assert.match(text, /Nothing found in what could be searched\./);
    assert.doesNotMatch(text, /No matching items/);
  });
});

describe('the agent copies and devices', () => {
  it('are not counted as 0 when they were not read', async () => {
    for (const [principals, counts] of [
      [() => ({ principals: [], ended_not_shown: 0 }), ['(0)', '(0)']],
      [lost, ['(not known)', '(not known)']],
      [() => new Promise(() => {}), ['(…)', '(…)']],
    ]) {
      gateway({
        'GET /api/principals?with_counts=true': principals,
        'GET /api/worktrees/agents': () => ({ worktrees: [], device_claims: [] }),
        'GET /api/sessions': () => [],
      });
      const screen = mount(AgentWorktreesPanel);
      await screen.settle();
      const headings = elements(await screen.settle())
        .filter((e) => (e.type === 'h3' || e.type === 'h4') && /copies|Devices/.test(words(e)))
        .map((e) => words(e).replace(/\s+/g, ''));
      assert.deepEqual(headings, [`Agentcopiesoftheworkspace${counts[0]}`, `Devicesinuse${counts[1]}`].map((h) => h.replace(' ', '')));
      screen.unmount();
    }
  });
});
