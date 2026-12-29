// The "Device & OS" screen with a gateway that refuses, as it does a paired
// phone's key, and with one that answers, as it does on the computer.
import assert from 'node:assert/strict';
import test from 'node:test';
import { button, find, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Screen } = await import('./OsIntegrationScreen.tsx');
const { signedOut } = await import('../shell/reach.ts');

const LANES = '/api/inbox/lanes';
const LOCK = '/api/settings/local-only';
const APPROVALS = '/api/phone/approvals';
const ELSEWHERE = /not shown on this device.*On the computer running TOOL, in the full layout.*Terminal tab under “Needs you”.*Settings → Privacy → Local Only lock/;

let listeners = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && listeners.push(run);
const opened = [];
test.afterEach(() => {
  opened.splice(0).forEach((view) => view.unmount());
  listeners = [];
});

const ok = {
  [LANES]: { lanes: [{ key: 'waiting', count: 2 }, { key: 'working', count: 1 }] },
  [LOCK]: { enabled: false, airplane: false },
  [APPROVALS]: { approvals: [{ id: 'a' }] },
};
const refusal = [403, { error: 'Phone tokens can only see and decide approvals.' }];
/** The words of the one status region of the counts and the lock. */
const status = (view) => words(find(view.tree, (e) => e.props.role === 'status'));

/** `set` maps a path to `[status, body]`, or a promise of it; others answer. */
function gateway(set = {}) {
  const g = { set, asked: [] };
  g.count = (path) => g.asked.filter((url) => url === path).length;
  globalThis.fetch = async (url) => {
    g.asked.push(url);
    const [status, body] = (await g.set[url]) ?? [200, ok[url]];
    return new Response(JSON.stringify(body), { status });
  };
  return g;
}
const show = async () => {
  const view = mount(Screen, {});
  opened.push(view);
  await view.settle();
  return view;
};
const onPhone = () => gateway({ [LANES]: refusal, [LOCK]: refusal });

test('on the computer the counts and the lock are shown', async () => {
  gateway();
  const view = await show();
  assert.match(words(view.tree), /2 waiting for you · 1 working/);
  assert.match(words(view.tree), /Local Only lock: Off \(read-only\)/);
  assert.doesNotMatch(words(view.tree), ELSEWHERE);
});

test('a refused device is told where they are, and the lock is not asked for', async () => {
  const g = onPhone();
  const view = await show();
  assert.match(words(view.tree), ELSEWHERE);
  assert.doesNotMatch(words(view.tree), /Local Only lock:|waiting for you|may not do this/);
  assert.equal(g.count(LOCK), 0);
  // What this device may read is still shown.
  assert.match(words(view.tree), /1 pending approval card visible to this device/);
});

test('a refused device does not ask again, and keeps its words while it reads', async () => {
  const g = onPhone();
  const view = await show();
  const slow = held();
  g.set[APPROVALS] = slow.promise;
  button(view.tree, 'Refresh').props.onClick();
  await view.settle();
  assert.match(words(view.tree), ELSEWHERE);
  assert.match(words(view.tree), /Checking pending approvals/);
  listeners.forEach((run) => run());
  await view.settle();
  slow.give([200, ok[APPROVALS]]);
  await view.settle();
  assert.equal(g.count(LANES), 1);
  assert.equal(g.count(LOCK), 0);
  assert.equal(g.count(APPROVALS), 3);
});

test('after a new sign-in the lists are asked for again', async () => {
  const g = onPhone();
  const view = await show();
  signedOut();
  g.set = {};
  button(view.tree, 'Refresh').props.onClick();
  await view.settle();
  assert.match(words(view.tree), /2 waiting for you/);
  assert.match(words(view.tree), /Off \(read-only\)/);
});

test('a refusal that arrives after the sign-in changed is not remembered', async () => {
  const slow = held();
  const g = gateway({ [LANES]: slow.promise });
  const view = await show();
  signedOut();
  slow.give(refusal);
  await view.settle();
  g.set = {};
  button(view.tree, 'Refresh').props.onClick();
  await view.settle();
  assert.equal(g.count(LANES), 2);
});

test('when it cannot be told, the problem is said and nothing reads as none or off', async () => {
  const g = gateway({ [LANES]: [500, { error: 'The gateway could not.' }], [LOCK]: refusal });
  const view = await show();
  assert.match(words(view.tree), /The gateway could not\./);
  assert.match(words(view.tree), /Local Only lock: Unknown — treating as on\. This device may not do this\./);
  assert.doesNotMatch(words(view.tree), ELSEWHERE);
  assert.doesNotMatch(words(view.tree), /Off \(read-only\)|waiting for you/);
  assert.equal(g.count(LOCK), 1);
});

test('a 403 for another reason is said as it is, not taken for a phone', async () => {
  const wrong = [403, { error: 'This address is not allowed.' }];
  const g = gateway({ [LANES]: wrong });
  const view = await show();
  assert.match(words(view.tree), /This address is not allowed\./);
  assert.doesNotMatch(words(view.tree), ELSEWHERE);
  assert.equal(g.count(LOCK), 1);
});

test('the words come right after the refusal, without waiting for the approvals', async () => {
  const slow = held();
  gateway({ [LANES]: refusal, [APPROVALS]: slow.promise });
  const view = await show();
  assert.match(status(view), ELSEWHERE);
  assert.match(words(view.tree), /Checking pending approvals/);
  slow.give([200, ok[APPROVALS]]);
});

test('a slow list holds back the lock, and not the approvals', async () => {
  const slow = held();
  const g = gateway({ [LANES]: slow.promise });
  const view = await show();
  assert.match(words(view.tree), /1 pending approval card/);
  assert.match(status(view), /Unknown — treating as on/);
  assert.equal(g.count(LOCK), 0);
  slow.give([200, ok[LANES]]);
  await view.settle();
  assert.match(status(view), /Off \(read-only\)/);
});

test('a slow lock holds back neither the counts nor the approvals', async () => {
  const slow = held();
  gateway({ [LOCK]: slow.promise });
  const view = await show();
  assert.match(words(view.tree), /2 waiting for you/);
  assert.match(words(view.tree), /1 pending approval card/);
  slow.give([200, ok[LOCK]]);
});

test('a 401 after a refusal takes the words back at once', async () => {
  const g = onPhone();
  const view = await show();
  g.set[APPROVALS] = [401, {}];
  button(view.tree, 'Refresh').props.onClick();
  await view.settle();
  assert.match(status(view), /Not signed in\./);
  assert.doesNotMatch(words(view.tree), ELSEWHERE);
  g.set = {};
  button(view.tree, 'Refresh').props.onClick();
  await view.settle();
  assert.equal(g.count(LANES), 2);
});

test('a sign-out after a refusal takes the words back', async () => {
  onPhone();
  const view = await show();
  signedOut();
  await view.settle();
  assert.match(status(view), /Not signed in\./);
  assert.doesNotMatch(words(view.tree), ELSEWHERE);
});

test('a refusal from before a sign-out is not shown', async () => {
  const slow = held();
  gateway({ [LANES]: slow.promise });
  const view = await show();
  signedOut();
  slow.give(refusal);
  await view.settle();
  assert.match(status(view), /Not signed in\./);
});

test('consumes pending OS intent envelope safely and cleans up handler on unmount', async () => {
  gateway();
  globalThis.window.__harnessPendingOsIntent = JSON.stringify({
    envelope_type: 'intent_uri',
    uri: 'harness://intent/quick_ask?privacy=local_only',
    action: 'quick_ask',
    auto_execute: false,
  });
  const view = await show();
  assert.equal(globalThis.window.__harnessPendingOsIntent, undefined);
  assert.equal(typeof globalThis.window.__harnessReceiveOsIntent, 'function');
  assert.match(words(view.tree), /Opened from OS intent \(quick_ask\)\. No action was run automatically\./);

  globalThis.window.__harnessReceiveOsIntent({
    envelope_type: 'intent_uri',
    uri: 'harness://intent/quick_ask?token=secret',
    action: 'quick_ask',
  });
  await view.settle();
  assert.match(words(view.tree), /Ignored OS intent:/);

  view.unmount();
  assert.equal(globalThis.window.__harnessReceiveOsIntent, undefined);
  assert.equal(globalThis.window.__harnessNotifyOsIntent, undefined);
});

test('pulls pending OS intent envelope from native bridge on mount and warm notify', async () => {
  gateway();
  let queued = JSON.stringify({
    envelope_type: 'intent_uri',
    uri: 'harness://intent/approve_pending',
    action: 'approve_pending',
    auto_execute: false,
  });
  globalThis.window.__harnessOsIntentBridge = {
    takePendingIntentJson() {
      const next = queued;
      queued = null;
      return next;
    },
  };
  try {
    const view = await show();
    assert.equal(queued, null);
    assert.equal(typeof globalThis.window.__harnessNotifyOsIntent, 'function');
    assert.match(words(view.tree), /Opened from OS intent \(approve_pending\)\. No action was run automatically\./);

    queued = JSON.stringify({
      envelope_type: 'share',
      kind: 'text',
      title: 'Hello',
      text: 'Shared text',
      source_trust: 'untrusted_share',
      auto_execute: false,
      auto_submit: false,
      auto_fetch: false,
    });
    globalThis.window.__harnessNotifyOsIntent();
    await view.settle();
    assert.equal(queued, null);
    assert.match(words(view.tree), /Shared item received for preview\./);

    view.unmount();
    assert.equal(globalThis.window.__harnessNotifyOsIntent, undefined);
  } finally {
    delete globalThis.window.__harnessOsIntentBridge;
  }
});
