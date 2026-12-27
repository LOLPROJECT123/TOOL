// Pins kept in TOOL, on the real screen with stand-ins for React and the gateway.

import assert from 'node:assert/strict';
import { beforeEach, test } from 'node:test';
import { answer, button, find,gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Projects } = await import('./ProjectsScreen.tsx');
const { MAY_NOT_PIN, PINS_KEPT, TRIED_KEY, pinState, readPins } = await import('./pins.ts');
const { PINNED_KEY } = await import('./projects.ts');
const { signedOut } = await import('../shell/reach.ts');

const PINS = '/api/projects/pins';
const chat = (id, workspace) => ({ id, title: id, workspace_id: workspace, updated_at: '2026-12-24T00:00:00Z', created_at: '2026-12-24T00:00:00Z' });

let browser;
globalThis.localStorage = {
  getItem: (k) => browser.get(k) ?? null,
  setItem: (k, v) => browser.set(k, v),
  removeItem: (k) => browser.delete(k),
};
const inBrowser = () => (browser.has(PINNED_KEY) ? JSON.parse(browser.get(PINNED_KEY)) : null);

beforeEach(() => {
  browser = new Map();
  signedOut();
});

/**
 * TOOL with these pins. `change` and `read` may answer instead; what they
 * return as `undefined` is answered as usual.
 */
function tool(pins = [], { change = () => undefined, read = () => undefined } = {}) {
  const it = { pins: [...pins], sent: [] };
  const list = () => ({ pins: it.pins.map((workspace_id) => ({ workspace_id, pinned_at: 'x' })) });
  gateway({
    'GET /api/sessions': () => [chat('s1', 'alpha'), chat('s2', 'beta'), chat('s3', 'gamma')],
    'GET /api/inbox': () => ({ needs_you: [] }),
    [`GET ${PINS}`]: (n) => read(n) ?? list(),
    [`POST ${PINS}`]: async (n) => {
      const body = it.sent[n];
      const instead = await change(body, n, it);
      if (instead !== undefined) return instead;
      it.pins = it.pins.filter((id) => id !== body.workspace_id).concat(body.pinned ? [body.workspace_id] : []);
      return list();
    },
  });
  const through = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (init?.method === 'POST') it.sent.push(JSON.parse(init.body));
    return through(url, init);
  };
  return it;
}

async function open() {
  const view = mount(Projects);
  await view.settle();
  return view;
}

const pinButton = (view, name) =>
  find(view.tree, (e) => e.type === 'button' && new RegExp(`^(Pin|Unpin) ${name}( |$)`).test(e.props['aria-label'] ?? ''));
const press = async (view, name) => {
  pinButton(view, name).props.onClick();
  await view.settle();
};
const said = (view) => words(view.tree);
const sends = (...pairs) => pairs.map(([workspace_id, pinned]) => ({ workspace_id, pinned }));

test('pins come from TOOL, and the page says where they are kept', async () => {
  tool(['beta']);
  const view = await open();
  assert.equal(pinButton(view, 'beta').props['aria-pressed'], true);
  assert.equal(pinButton(view, 'alpha').props['aria-pressed'], false);
  assert.match(said(view), /Pinned \(1\)/);
  assert.ok(said(view).includes(PINS_KEPT));
  view.unmount();
});

for (const [what, read, shown] of [
  ['a refused read', () => answer(500, { error: 'Pinned projects could not be read or saved.' }), /not known\. Pinned projects could not be read/],
  ['an answer that is no list', () => ({ pins: 'none' }), /not known\. Could not read your pins\./],
  ['a phone token', () => answer(403, { error: 'no' }), /may not see or change pins/],
]) {
  test(`${what}: pins are not known, never none, and nothing is written`, async () => {
    browser.set(PINNED_KEY, '["alpha"]');
    const it = tool(['beta'], { read });
    const view = await open();
    assert.match(said(view), shown);
    assert.doesNotMatch(said(view), /Pinned \(/);
    const beta = pinButton(view, 'beta');
    assert.equal(beta.props.disabled, true);
    assert.equal(beta.props['aria-pressed'], undefined);
    beta.props.onClick();
    button(view.tree, 'Pinned').props.onClick();
    await view.settle();
    assert.match(said(view), /Pins are not known/);
    assert.doesNotMatch(said(view), /No matching items/);
    assert.deepEqual(it.sent, []);
    assert.deepEqual(inBrowser(), ['alpha']);
    view.unmount();
  });
}

test('MAY_NOT_PIN is a plain sentence', () => assert.match(MAY_NOT_PIN, /computer running TOOL\.$/));

test('one press sends one change for that project, and the end is what TOOL says', async () => {
  const wait = held();
  const it = tool([], {
    change: async (_body, _n, tool_) => {
      await wait.promise;
      tool_.pins = ['gamma', 'alpha']; // another device pinned gamma meanwhile
      return { pins: [{ workspace_id: 'alpha' }] };
    },
  });
  const view = await open();
  await press(view, 'alpha');
  await press(view, 'alpha');
  assert.deepEqual(it.sent, sends(['alpha', true]));
  wait.give();
  await view.settle();
  assert.equal(pinButton(view, 'alpha').props['aria-pressed'], true);
  assert.equal(pinButton(view, 'gamma').props['aria-pressed'], true);
  view.unmount();
});

test('unpin sends an unpin', async () => {
  const it = tool(['alpha']);
  const view = await open();
  await press(view, 'alpha');
  assert.deepEqual(it.sent, sends(['alpha', false]));
  assert.equal(pinButton(view, 'alpha').props['aria-pressed'], false);
  view.unmount();
});

test('a lost answer is "could not confirm", and the pins are read again', async () => {
  const it = tool([], {
    change: (body, _n, tool_) => {
      tool_.pins = [body.workspace_id]; // saved, but the answer is lost
      return answer(502, {});
    },
  });
  const view = await open();
  await press(view, 'alpha');
  assert.match(said(view), /Could not confirm that “alpha” was pinned\./);
  assert.equal(pinButton(view, 'alpha').props['aria-pressed'], true);
  assert.equal(it.sent.length, 1);
  view.unmount();
});

test('a refusal is said in the words of TOOL', async () => {
  tool([], { change: () => answer(400, { error: 'Not pinned: unpin one first.' }) });
  const view = await open();
  await press(view, 'alpha');
  assert.match(said(view), /Not pinned: unpin one first\./);
  assert.doesNotMatch(said(view), /Could not confirm/);
  view.unmount();
});

test('browser pins are carried over once, only those TOOL lacks', async () => {
  browser.set(PINNED_KEY, '["alpha","beta"]');
  const it = tool(['beta']);
  const view = await open();
  assert.deepEqual(it.sent, sends(['alpha', true]));
  assert.equal(inBrowser(), null);
  assert.equal(pinButton(view, 'alpha').props['aria-pressed'], true);
  // Unpinned on another device: nothing brings it back.
  it.pins = ['beta'];
  await readPins();
  await view.settle();
  assert.equal(it.sent.length, 1);
  view.unmount();
});

const carried = (it) => it.sent.map((s) => s.workspace_id);
const reread = async (view) => {
  await readPins();
  await view.settle();
};
const choice = (view, label) => find(view.tree, (e) => e.type === 'button' && e.props['aria-label'] === label);

test('a refused pin is named with the reason, and is not sent again by itself', async () => {
  browser.set(PINNED_KEY, '["alpha","beta","gamma"]');
  const it = tool([], { change: (body) => (body.workspace_id === 'beta' ? answer(400, { error: 'Unpin one first.' }) : undefined) });
  const view = await open();
  assert.deepEqual(inBrowser(), ['beta']);
  assert.match(said(view), /“beta” was not pinned\. Unpin one first\./);
  assert.match(said(view), /“beta” is pinned in this browser, but TOOL does not have that pin\./);
  it.pins = [];
  await reread(view);
  await reread(view);
  assert.deepEqual(carried(it), ['alpha', 'beta', 'gamma'], 'alpha is not brought back either');
  view.unmount();
});

test('an unpin made elsewhere is not undone when the answer and the next read were lost', async () => {
  browser.set(PINNED_KEY, '["alpha"]');
  let lost = true;
  const it = tool([], {
    change: (body, _n, tool_) => {
      if (!lost) return undefined;
      tool_.pins = [body.workspace_id]; // saved, but the answer is lost
      return answer(502, {});
    },
    read: (n) => (n === 1 ? answer(500, {}) : undefined),
  });
  const view = await open();
  lost = false;
  it.pins = []; // unpinned on another device
  signedOut(); // as when the page is closed: only the browser's storage stays
  await reread(view);
  assert.deepEqual(carried(it), ['alpha']);
  assert.match(said(view), /“alpha” is pinned in this browser, but TOOL does not have that pin\./);
  view.unmount();
});

test('a tried pin stays unsent while one not yet tried is carried over', async () => {
  browser.set(PINNED_KEY, '["alpha","beta"]');
  browser.set(TRIED_KEY, '["alpha"]');
  const it = tool([]);
  const view = await open();
  assert.deepEqual(carried(it), ['beta']);
  assert.deepEqual(inBrowser(), ['alpha']);
  view.unmount();
});

test('nothing is sent when the browser cannot note that it was tried', async () => {
  browser.set(PINNED_KEY, '["alpha"]');
  const write = globalThis.localStorage.setItem;
  globalThis.localStorage.setItem = () => {
    throw new Error('full');
  };
  const it = tool([]);
  const view = await open();
  globalThis.localStorage.setItem = write;
  assert.deepEqual(it.sent, []);
  assert.deepEqual(inBrowser(), ['alpha']);
  assert.match(said(view), /Some pins saved in this browser are not in TOOL yet\./);
  view.unmount();
});

for (const [label, sent, pinned] of [
  ['Pin it: alpha', ['alpha', 'alpha'], true],
  ['Forget it: alpha', ['alpha'], false],
]) {
  test(`the owner decides: ${label}`, async () => {
    browser.set(PINNED_KEY, '["alpha"]');
    const it = tool([], { change: (_body, n) => (n === 0 ? answer(400, { error: 'No.' }) : undefined) });
    const view = await open();
    choice(view, label).props.onClick();
    await view.settle();
    assert.deepEqual(carried(it), sent);
    assert.equal(inBrowser(), null);
    assert.equal(pinButton(view, 'alpha').props['aria-pressed'], pinned);
    assert.doesNotMatch(said(view), /pinned in this browser|was not pinned/);
    view.unmount();
  });
}

/** Writes under `key` are refused while `work` runs, and for good if it stays. */
function refuseWrites(key) {
  const write = globalThis.localStorage.setItem;
  globalThis.localStorage.setItem = (k, v) => {
    if (k === key) throw new Error('full');
    write(k, v);
  };
  return () => {
    globalThis.localStorage.setItem = write;
  };
}

test('a pin the owner presses is noted too: an unpin elsewhere is not undone', async () => {
  browser.set(PINNED_KEY, '["alpha","beta"]');
  const it = tool([], {
    change: (body, _n, tool_) => {
      if (body.workspace_id === 'beta') tool_.pins = ['beta']; // saved, but the answer is lost
      return answer(502, {});
    },
    read: (n) => (n === 2 ? answer(500, {}) : undefined),
  });
  const view = await open();
  assert.deepEqual(carried(it), ['alpha'], 'beta is not tried yet');
  await press(view, 'beta');
  it.pins = []; // unpinned on another device
  await reread(view);
  assert.deepEqual(carried(it), ['alpha', 'beta']);
  assert.match(said(view), /“beta” is pinned in this browser, but TOOL does not have that pin\./);
  view.unmount();
});

test('a press sends nothing when the old pin cannot be noted, and says so', async () => {
  browser.set(PINNED_KEY, '["alpha"]');
  const restore = refuseWrites(TRIED_KEY);
  const it = tool([]);
  const view = await open();
  await press(view, 'alpha');
  restore();
  assert.deepEqual(it.sent, []);
  assert.match(said(view), /Nothing was sent for “alpha”: this browser could not note its old pin\./);
  view.unmount();
});

test('the note stays for a pin the browser could not take out of its list', async () => {
  browser.set(PINNED_KEY, '["alpha","beta"]');
  browser.set(TRIED_KEY, '["alpha","beta"]');
  const restore = refuseWrites(PINNED_KEY);
  const it = tool(['alpha']);
  const view = await open();
  it.pins = [];
  await reread(view);
  restore();
  assert.deepEqual(it.sent, []);
  assert.deepEqual(JSON.parse(browser.get(TRIED_KEY)), ['alpha', 'beta']);
  view.unmount();
});

test('a note left behind without any old list is cleared', async () => {
  browser.set(TRIED_KEY, '["alpha"]');
  tool([]);
  const view = await open();
  assert.equal(browser.has(TRIED_KEY), false);
  view.unmount();
});

test('both choices are off while one is on its way', async () => {
  browser.set(PINNED_KEY, '["alpha"]');
  browser.set(TRIED_KEY, '["alpha"]');
  const wait = held();
  tool([], { change: () => wait.promise });
  const view = await open();
  const off = () => ['Pin it: alpha', 'Forget it: alpha'].map((label) => choice(view, label).props.disabled);
  assert.deepEqual(off(), [false, false]);
  choice(view, 'Pin it: alpha').props.onClick();
  await view.settle();
  assert.deepEqual(off(), [true, true]);
  wait.give(answer(400, { error: 'No.' }));
  await view.settle();
  assert.deepEqual(off(), [false, false]);
  view.unmount();
});

test('after a failed read nothing is said to be missing from TOOL', async () => {
  browser.set(PINNED_KEY, '["alpha","beta"]');
  tool([], { change: () => answer(502, {}), read: (n) => (n === 1 ? answer(500, {}) : undefined) });
  const view = await open();
  assert.match(said(view), /not known/);
  assert.doesNotMatch(said(view), /not in TOOL yet/);
  view.unmount();
});

test('the pages say who sees the pins, and only once they were read', async () => {
  assert.equal(PINS_KEPT, 'Pins are kept in TOOL. You see them wherever you open this page signed in as the owner.');
  tool([], { read: () => answer(500, {}) });
  const view = await open();
  assert.ok(!said(view).includes('Pins are kept'));
  view.unmount();
});

test('a change with no reply for a minute is given up as not confirmed', async (t) => {
  const it = tool([], { change: () => new Promise(() => {}) });
  const view = await open();
  t.mock.timers.enable({ apis: ['setTimeout'] });
  await press(view, 'alpha');
  t.mock.timers.tick(59_999);
  await view.settle();
  assert.doesNotMatch(said(view), /Could not confirm/);
  t.mock.timers.tick(1);
  await view.settle();
  assert.match(said(view), /Could not confirm that “alpha” was pinned\./);
  assert.equal(pinButton(view, 'alpha').props['aria-busy'], false);
  assert.equal(it.sent.length, 1);
  view.unmount();
});

test('a lost answer while carrying over is settled by the next read', async () => {
  browser.set(PINNED_KEY, '["alpha","beta"]');
  const it = tool([], {
    change: (body, n, tool_) => {
      if (n > 0) return undefined;
      tool_.pins = [body.workspace_id];
      return answer(502, {});
    },
  });
  const view = await open();
  assert.deepEqual(it.sent, sends(['alpha', true]), 'stops at the lost answer');
  assert.deepEqual(inBrowser(), ['beta']);
  view.unmount();
});

test('a confirmed pin leaves the browser even when the read after it fails', async () => {
  browser.set(PINNED_KEY, '["alpha"]');
  tool([], { read: (n) => (n === 0 ? undefined : answer(500, {})) });
  const view = await open();
  assert.equal(inBrowser(), null);
  view.unmount();
});

test('a sign-out during the read after a change keeps nothing of that change', async () => {
  const wait = held();
  tool([], { change: () => answer(502, {}), read: (n) => (n === 1 ? wait.promise : undefined) });
  const view = await open();
  await press(view, 'alpha');
  signedOut();
  wait.give({ pins: [] });
  await view.settle();
  assert.deepEqual(pinState.get(), { ids: null, problem: null, busy: {}, failed: {}, left: false, asked: [] });
  view.unmount();
});

test('an older read does not replace a newer one', async () => {
  const first = held();
  tool(['beta'], { read: (n) => (n === 0 ? first.promise : undefined) });
  const older = readPins();
  await readPins();
  first.give({ pins: [] });
  await older;
  assert.deepEqual(pinState.get().ids, ['beta']);
});

test('sign-out or a new pairing empties the memory, also against a late answer', async () => {
  const wait = held();
  tool(['beta'], { change: () => wait.promise });
  const view = await open();
  await press(view, 'alpha');
  signedOut();
  wait.give(answer(502, {}));
  await view.settle();
  assert.deepEqual(pinState.get(), { ids: null, problem: null, busy: {}, failed: {}, left: false, asked: [] });
  view.unmount();
});
