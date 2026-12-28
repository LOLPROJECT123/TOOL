// How many requests wait for the owner: one reader for the Home strip, the More
// tab and the Projects tile.

import assert from 'node:assert/strict';
import { afterEach, describe, it, mock } from 'node:test';
import { answer, elements, find, gateway, held, mount, words } from './testing/screenStand.mjs';

const listeners = { visibilitychange: new Set(), focus: new Set() };
globalThis.document.addEventListener = (type, f) => listeners[type]?.add(f);
globalThis.document.removeEventListener = (type, f) => listeners[type]?.delete(f);
globalThis.window.addEventListener = (type, f) => listeners[type]?.add(f);
globalThis.window.removeEventListener = (type, f) => listeners[type]?.delete(f);
globalThis.window.setInterval = (...a) => setInterval(...a);
globalThis.window.clearInterval = (t) => clearInterval(t);

const { EVERY_MS, badgeOf, useWaitingBadge, waiting } = await import('./waiting.ts');
const { paired, signedOut } = await import('./reach.ts');
const { TabBar } = await import('./TabBar.tsx');
const { MoreScreen } = await import('./MoreScreen.tsx');
const { NeedsYou } = await import('../home/NeedsYou.tsx');

const LANES = 'GET /api/inbox/lanes';
const UNKNOWN = 'Could not check what needs you';
const lanes = (count, working = 0) => ({ lanes: [{ key: 'waiting', count }, { key: 'working', count: working }] });

const views = [];
const show = (Screen, props) => {
  const view = mount(Screen, props);
  views.push(view);
  return view;
};

/** The reader alone, as the shell uses it. */
const Probe = (props) => ({ type: 'p', props: { badge: useWaitingBadge(props.reachable ?? true, !!props.signedOut) } });

/** A gateway that counts how often the lanes were asked. */
const counted = (give) => {
  const asked = { n: 0 };
  gateway({
    [LANES]: (n) => {
      asked.n = n + 1;
      return give(n);
    },
    'GET /api/phone/approvals': () => ({ approvals: [] }),
  });
  return asked;
};

const badge = async (give, props) => {
  const asked = counted(give);
  const view = show(Probe, props);
  await view.settle();
  return { view, asked, now: () => view.tree.props.badge };
};

afterEach(() => {
  views.splice(0).forEach((v) => v.unmount());
  globalThis.document.visibilityState = 'visible';
  mock.timers.reset();
});

const comeBack = () => {
  globalThis.document.visibilityState = 'visible';
  for (const f of [...listeners.visibilitychange, ...listeners.focus]) f();
};

describe('the number that waits', () => {
  it('is the waiting lane, said in words as well', async () => {
    const { now } = await badge(() => lanes(3, 7));
    assert.deepEqual(now(), { text: '3', said: '3 waiting on you' });
  });

  it('is not shown for none, and stops at 99+', async () => {
    assert.equal((await badge(() => lanes(0))).now(), null);
    views.splice(0).forEach((v) => v.unmount());
    assert.equal((await badge(() => lanes(99))).now().text, '99');
    views.splice(0).forEach((v) => v.unmount());
    assert.deepEqual((await badge(() => lanes(100))).now(), { text: '99+', said: '100 waiting on you' });
  });

  it('is a question mark when it cannot be read, never 0 or nothing', async () => {
    for (const given of [answer(500, {}), { lanes: [] }, {}, lanes(-1)]) {
      const { now } = await badge(() => given);
      assert.deepEqual(now(), { text: '?', said: UNKNOWN }, JSON.stringify(given));
      views.splice(0).forEach((v) => v.unmount());
    }
  });

  it('is not shown before the first answer', async () => {
    const slow = held();
    const { now, view } = await badge(() => slow.promise);
    assert.equal(now(), null);
    slow.give(lanes(2));
    await view.settle();
    assert.equal(now().text, '2');
  });

  it('is not shown while the sign-in notice is up', async () => {
    assert.equal((await badge(() => lanes(3), { signedOut: true })).now(), null);
  });

  it('is not known while Harness cannot be reached', () => {
    assert.equal(badgeOf({ waiting: 3, working: 0 }, false).text, '?');
    assert.equal(badgeOf({ waiting: 0, working: 0 }, false).text, '?');
    assert.equal(badgeOf(null, false), null);
  });
});

describe('asking', () => {
  it('asks once for the badge and the Home strip, and both show the same', async () => {
    const asked = counted(() => lanes(4, 1));
    const probe = show(Probe);
    await probe.settle();
    const home = show(NeedsYou, { active: true, reachable: true });
    await home.settle();
    assert.equal(probe.tree.props.badge.text, '4');
    assert.match(words(home.tree), /4 waiting for you · 1 working/);
    assert.equal(asked.n, 2, 'one for the shell, one as Home is shown');
  });

  it('asks once when both start together', async () => {
    const slow = held();
    const asked = counted(() => slow.promise);
    show(NeedsYou, { active: true, reachable: true });
    show(Probe);
    slow.give(lanes(1));
    await views[0].settle();
    assert.equal(asked.n, 1);
  });

  it('asks again only after the usual time, and only while the page is seen', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const { asked, view } = await badge((n) => lanes(n + 1));
    mock.timers.tick(EVERY_MS - 1);
    await view.settle();
    assert.equal(asked.n, 1);
    mock.timers.tick(1);
    await view.settle();
    assert.equal(asked.n, 2);
    globalThis.document.visibilityState = 'hidden';
    mock.timers.tick(EVERY_MS * 3);
    await view.settle();
    assert.equal(asked.n, 2);
    comeBack();
    await view.settle();
    assert.equal(asked.n, 3);
    comeBack();
    await view.settle();
    assert.equal(asked.n, 3, 'not again just for coming to the front');
  });

  it('reads once, afresh, when Harness can be reached again, though an older read hangs', async () => {
    const slow = held();
    const asked = counted((n) => (n === 0 ? slow.promise : lanes(n + 1)));
    const props = { reachable: true, active: true };
    const probe = show(Probe, props);
    const home = show(NeedsYou, props);
    await home.settle();
    assert.equal(asked.n, 1, 'the first showing asks once');
    for (const reachable of [false, true]) {
      props.reachable = reachable;
      probe.rerender();
      home.rerender();
    }
    await probe.settle();
    assert.equal(asked.n, 2);
    assert.equal(probe.tree.props.badge.text, '2');
  });

  it('asks nothing while Harness cannot be reached', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const { asked, view } = await badge(() => lanes(1), { reachable: false });
    const before = asked.n;
    mock.timers.tick(EVERY_MS * 3);
    comeBack();
    waiting.askAgain();
    await view.settle();
    assert.equal(asked.n, before);
  });

  it('counts the time to the next read from the last one', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const { asked, view } = await badge(() => lanes(1));
    mock.timers.tick(EVERY_MS - 5000);
    waiting.askAgain();
    await view.settle();
    mock.timers.tick(5000);
    await view.settle();
    assert.equal(asked.n, 2);
    mock.timers.tick(EVERY_MS - 5000);
    await view.settle();
    assert.equal(asked.n, 3);
  });

  it('keeps a decision made while the page is hidden for when it is back', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const slow = held();
    const { asked, view, now } = await badge((n) => (n === 0 ? slow.promise : lanes(1)));
    globalThis.document.visibilityState = 'hidden';
    waiting.askAgain();
    slow.give(lanes(9));
    await view.settle();
    assert.equal(now(), null, 'the answer from before the decision is dropped');
    assert.equal(asked.n, 1);
    comeBack();
    await view.settle();
    assert.equal(asked.n, 2);
    assert.equal(now().text, '1');
  });

  it('reads again after a decision, and drops the answer that was on its way', async () => {
    const slow = held();
    const asked = { n: 0 };
    gateway({
      [LANES]: (n) => {
        asked.n = n + 1;
        return n === 1 ? slow.promise : lanes(n === 0 ? 2 : 1);
      },
      // Not readable, so the way to the review is offered.
      'GET /api/phone/approvals': () => answer(500, {}),
    });
    const home = show(NeedsYou, { active: true, reachable: true });
    await home.settle();
    find(home.tree, (e) => e.type === 'button' && words(e) === 'Review approvals');
    assert.equal(asked.n, 1);
    waiting.askAgain();
    const decided = () => {
      find(home.tree, (e) => e.type === 'button' && words(e) === 'Review approvals').props.onClick();
      return home.settle().then(() => find(home.tree, (e) => e.props.onDecided).props.onDecided);
    };
    (await decided())();
    await home.settle();
    assert.equal(asked.n, 3);
    slow.give(lanes(2));
    await home.settle();
    assert.equal(waiting.get().waiting, 1);
  });

  /** The Home strip, with the waiting count and each approvals answer chosen. */
  const strip = async (count, approvals, props = { active: true, reachable: true }) => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const calls = { n: 0 };
    gateway({
      [LANES]: (n) => lanes(count(n)),
      'GET /api/phone/approvals': (n) => {
        calls.n = n + 1;
        return approvals(n);
      },
    });
    const home = show(NeedsYou, props);
    await home.settle();
    const next = async () => {
      mock.timers.tick(EVERY_MS);
      await home.settle();
    };
    const offered = () => /Review approvals/.test(words(home.tree));
    return { calls, next, offered, settle: home.settle };
  };
  const none = { approvals: [] };
  const unread = answer(500, {});

  it('reads the approvals again with each new count, keeping the answer meanwhile', async () => {
    const slow = held();
    const { calls, next, offered } = await strip(() => 1, (n) => (n === 0 ? unread : slow.promise));
    assert.equal(offered(), true);
    await next();
    assert.equal(calls.n, 2);
    assert.equal(offered(), true, 'the button stays while the same count is read again');
    slow.give(none);
  });

  it('drops an approvals answer that a newer count has overtaken', async () => {
    const slow = held();
    const { next, offered, settle } = await strip(() => 1, (n) => (n === 0 ? slow.promise : none));
    await next();
    slow.give(unread);
    await settle();
    assert.equal(offered(), false);
  });

  it('reads no approvals while Home is not shown', async () => {
    const { calls, next } = await strip(() => 1, () => none, { active: false, reachable: true });
    await next();
    assert.equal(calls.n, 0);
  });

  it('offers no review from before the count was 0, or for another count', async () => {
    const slow = held();
    const counts = [1, 0, 1];
    const { next, offered } = await strip((n) => counts[n] ?? 2, (n) => (n === 0 ? unread : slow.promise));
    assert.equal(offered(), true);
    await next();
    await next();
    assert.equal(offered(), false, 'after 0');
    slow.give(unread);
  });

  it('offers no review for a new count until its approvals are read', async () => {
    const slow = held();
    const { next, offered } = await strip((n) => n + 1, (n) => (n === 0 ? unread : slow.promise));
    await next();
    assert.equal(offered(), false);
    slow.give(unread);
  });

  it('offers no review before it knows whether approvals wait', async () => {
    const slow = held();
    gateway({ [LANES]: () => lanes(1), 'GET /api/phone/approvals': () => slow.promise });
    const home = show(NeedsYou, { active: true, reachable: true });
    await home.settle();
    assert.doesNotMatch(words(home.tree), /Review approvals/);
    slow.give({ approvals: [] });
    await home.settle();
    assert.doesNotMatch(words(home.tree), /Review approvals/);
  });

  it('stops asking when nothing shows it', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const { asked, view } = await badge(() => lanes(1));
    view.unmount();
    mock.timers.tick(EVERY_MS * 3);
    await view.settle();
    assert.equal(asked.n, 1);
    assert.equal(waiting.get(), null);
    assert.equal(listeners.focus.size + listeners.visibilitychange.size, 0);
  });

  it('shows no badge and asks no more on a device that may not read it', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    for (const status of [403, 401]) {
      const { now, asked, view } = await badge(() => answer(status, {}));
      assert.equal(now(), null);
      mock.timers.tick(EVERY_MS * 3);
      comeBack();
      waiting.ask();
      await view.settle();
      assert.equal(asked.n, 1, String(status));
      views.splice(0).forEach((v) => v.unmount());
    }
  });
});

describe('a new owner', () => {
  it('takes the number away at sign-out, and a late answer does not bring it back', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const slow = held();
    const { now, view, asked } = await badge((n) => (n === 0 ? lanes(5) : slow.promise));
    mock.timers.tick(EVERY_MS);
    signedOut();
    await view.settle();
    assert.equal(now(), null);
    slow.give(lanes(5));
    mock.timers.tick(EVERY_MS * 3);
    await view.settle();
    assert.equal(now(), null);
    assert.equal(asked.n, 2, 'nothing more is asked while signed out');
  });

  it('asks nothing when a signed-out page comes to the front, until sign-in', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const { now, view, asked } = await badge(() => lanes(5));
    signedOut();
    mock.timers.tick(EVERY_MS * 3);
    comeBack();
    waiting.ask();
    waiting.askAgain();
    await view.settle();
    assert.equal(asked.n, 1);
    assert.equal(now(), null);
    waiting.signedIn();
    await view.settle();
    assert.equal(asked.n, 2);
    assert.equal(now().text, '5');
  });

  it('asks a refusing gateway once more after a new sign-in', async () => {
    const { asked, view } = await badge(() => answer(403, {}));
    waiting.signedIn();
    await view.settle();
    assert.equal(asked.n, 2);
  });

  it('reads as soon as the page is back after a pairing made while it was hidden', async () => {
    mock.timers.enable({ apis: ['setInterval', 'Date'], now: 1_000_000 });
    const { view, asked } = await badge(() => lanes(5));
    globalThis.document.visibilityState = 'hidden';
    paired();
    comeBack();
    await view.settle();
    assert.equal(asked.n, 2);
  });

  it('asks afresh after a new pairing', async () => {
    const { now, view, asked } = await badge((n) => lanes(n === 0 ? 5 : 1));
    paired();
    await view.settle();
    assert.equal(asked.n, 2);
    assert.equal(now().text, '1');
  });
});

const tile = (tree, id) => find(tree, (e) => e.type === 'button' && e.props['data-tile'] === id);
const shownBadge = (node) => elements(node).find((e) => e.props.className === 'm-badge');

describe('where it shows', () => {
  const three = { text: '3', said: '3 waiting on you' };

  it('is on the More tab and part of its name', () => {
    const view = show(TabBar, { tab: 'home', onTab() {}, onRecents() {}, badge: three });
    const named = elements(view.tree).filter((e) => e.type === 'button' && e.props['aria-label']);
    assert.deepEqual(named.map((e) => e.props['aria-label']), ['More, 3 waiting on you']);
    assert.equal(words(shownBadge(named[0])), '3');
    assert.equal(shownBadge(named[0]).props['aria-hidden'], true);
    const none = show(TabBar, { tab: 'home', onTab() {}, onRecents() {}, badge: null });
    assert.equal(shownBadge(none.tree), undefined);
  });

  it('is on the Projects tile and no other', () => {
    const props = {
      tiles: [
        { id: 'projects', title: 'Projects', icon: '' },
        { id: 'library', title: 'Library', icon: '' },
      ],
      pins: [],
      setPins() {},
      onOpen() {},
      profileName: 'Me',
      showProfiles() {},
      theme: 'system',
      setTheme() {},
      problems: [],
      badge: three,
    };
    const view = show(MoreScreen, props);
    assert.equal(tile(view.tree, 'projects').props['aria-label'], 'Projects, 3 waiting on you');
    assert.equal(words(shownBadge(tile(view.tree, 'projects'))), '3');
    assert.equal(tile(view.tree, 'library').props['aria-label'], undefined);
    assert.equal(shownBadge(tile(view.tree, 'library')), undefined);
  });
});
