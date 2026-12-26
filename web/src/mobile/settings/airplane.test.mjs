import assert from 'node:assert/strict';
import { test } from 'node:test';
import { answer, button, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: SettingsScreen } = await import('./SettingsScreen.tsx');
const { AirplaneSwitch } = await import('../../components/AirplaneSwitch.tsx');

const LOCK = 'GET /api/settings/local-only';
const SWITCH = 'GET /api/settings/airplane-mode';
const UNKNOWN = /Airplane Mode Unknown — treating as on/;

/** The screen with its switch run, both in one. */
const Screen = () => {
  const tree = SettingsScreen({});
  const inside = find(tree, (e) => e.type === AirplaneSwitch);
  return [tree, AirplaneSwitch(inside.props)];
};
const theSwitch = (tree) => words(tree[1]);
const refresh = (tree) => find(tree, (e) => e.props['aria-label'] === 'Refresh Privacy & Security').props.onClick();

for (const on of [false, true]) {
  const before = on ? 'On' : 'Off';
  test(`after "${before}", a failed read and a Retry on its way show neither on nor off`, async () => {
    let failing = false;
    let slow = null;
    const lock = { enabled: on, source: on ? 'airplane' : null, airplane: on };
    gateway({
      [LOCK]: () => (slow ? slow.promise : failing ? answer(500, {}) : lock),
      [SWITCH]: () => (slow ? slow.promise : failing ? answer(500, {}) : { enabled: on }),
    });
    const screen = mount(Screen);
    let tree = await screen.settle();
    assert.match(theSwitch(tree), new RegExp(`Airplane Mode ${before}`));

    failing = true;
    refresh(tree);
    tree = await screen.settle();
    assert.match(theSwitch(tree), UNKNOWN);

    slow = held();
    button(tree, 'Retry').props.onClick();
    tree = await screen.settle();
    assert.match(theSwitch(tree), UNKNOWN);
    assert.doesNotMatch(theSwitch(tree), /Airplane Mode (On|Off)/);
    screen.unmount();
  });
}

test('a switch turned elsewhere is not shown as before while it is read again', async () => {
  let on = false;
  let slow = null;
  gateway({
    [LOCK]: () => ({ enabled: on, source: on ? 'airplane' : null, airplane: on }),
    [SWITCH]: () => (slow ? slow.promise : { enabled: on }),
  });
  const screen = mount(Screen);
  let tree = await screen.settle();
  on = true;
  slow = held();
  refresh(tree);
  tree = await screen.settle();
  assert.match(theSwitch(tree), UNKNOWN);
  slow.give({ enabled: true });
  tree = await screen.settle();
  assert.match(theSwitch(tree), /Airplane Mode On/);
  screen.unmount();
});

test('while the page reads again, the older "Off" is not left standing', async () => {
  let slow = null;
  gateway({
    [LOCK]: () => (slow ? slow.promise : { enabled: false, airplane: false }),
    [SWITCH]: () => ({ enabled: false }),
  });
  const screen = mount(Screen);
  let tree = await screen.settle();
  assert.match(theSwitch(tree), /Airplane Mode Off/);
  slow = held();
  refresh(tree);
  tree = await screen.settle();
  assert.match(theSwitch(tree), UNKNOWN);
  screen.unmount();
});

test('a lock answer that does not say how Airplane Mode stands is not shown as off', async () => {
  gateway({ [LOCK]: () => ({ enabled: false }), [SWITCH]: () => ({ enabled: false }) });
  const screen = mount(Screen);
  const tree = await screen.settle();
  assert.match(theSwitch(tree), UNKNOWN);
  assert.match(words(tree[0]), /TOOL could not tell whether Airplane Mode is on, so it is treated as on\./);
  assert.doesNotMatch(words(tree[0]), /bots may use online models/);
  screen.unmount();
});
