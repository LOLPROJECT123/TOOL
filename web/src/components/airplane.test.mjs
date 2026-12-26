import assert from 'node:assert/strict';
import { test } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const air = await import('./airplane.ts');
const level = await import('./privacyLevel.ts');
const { AirplaneSwitch } = await import('./AirplaneSwitch.tsx');
const { parseLocalOnlyPut } = await import('../mobile/home/normalize.ts');
const { normalizeLocalOnly } = await import('../mobile/settings/logic.ts');
const { parseLocalOnlyResult } = await import('./onboarding/logic.ts');
const { readLocalOnly } = await import('./modelDownloads.ts');
const { createCard } = await import('./provider-balances/card.ts');

const SWITCH = '/api/settings/airplane-mode';
const LOCK = '/api/settings/local-only';
/** What the lock's route answers while Airplane Mode alone holds. */
const HELD = { enabled: true, source: 'airplane', airplane: true };
const refused = () => answer(403, { error: 'owner only' });

const buttons = (tree) => elements(tree).filter((e) => e.type === 'button').map((e) => words(e).trim());

test('the switch shows how it stands and turns it', async () => {
  let on = false;
  gateway({
    [`GET ${SWITCH}`]: () => ({ enabled: on }),
    [`PUT ${SWITCH}`]: () => {
      on = true;
      return { enabled: true };
    },
  });
  const screen = mount(AirplaneSwitch);
  let tree = await screen.settle();
  assert.match(words(tree), /Airplane Mode Off/);
  assert.match(words(tree), /While this is on, TOOL itself sends nothing off this computer\./);
  assert.match(words(tree), /A command you or an agent runs can use the network where this computer has no sandbox for commands\. Your browser and other programs aren't held\./);
  button(tree, 'Turn on').props.onClick();
  tree = await screen.settle();
  assert.match(words(tree), /Airplane Mode On/);
  assert.deepEqual(buttons(tree), ['Turn off']);
});

test('who may not switch it sees how it stands, no switch, and where it is switched', async () => {
  gateway({ [`GET ${SWITCH}`]: refused, [`GET ${LOCK}`]: () => HELD });
  let tree = await mount(AirplaneSwitch).settle();
  assert.match(words(tree), /Airplane Mode On/);
  assert.match(words(tree), /It can only be changed on the computer that runs TOOL\./);
  assert.deepEqual(buttons(tree), []);

  gateway({ [`GET ${SWITCH}`]: refused, [`GET ${LOCK}`]: refused });
  tree = await mount(AirplaneSwitch).settle();
  assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
  assert.deepEqual(buttons(tree), ['Retry']);
});

test('what cannot be read is treated as on, and turning it on stays open', async () => {
  for (const given of [answer(500, {}), { enabled: 'yes' }, {}, null]) {
    gateway({ [`GET ${SWITCH}`]: () => given });
    const tree = await mount(AirplaneSwitch).settle();
    assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
    assert.doesNotMatch(words(tree), /Airplane Mode (On|Off)/);
    assert.deepEqual(buttons(tree), ['Turn on', 'Retry']);
  }
});

test('while it is being read it is not said to be off', async () => {
  gateway({ [`GET ${SWITCH}`]: () => new Promise(() => {}) });
  const tree = await mount(AirplaneSwitch).settle();
  assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
});

test("after the page's own read failed, neither on nor off is left standing", async () => {
  for (const enabled of [true, false]) {
    gateway({ [`GET ${SWITCH}`]: () => ({ enabled }) });
    const tree = await mount(AirplaneSwitch, { failed: true }).settle();
    assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
    assert.ok(buttons(tree).includes('Retry'));
  }
});

test('nothing is added under a refusal whose own sentence names the switch', () => {
  for (const destination of ['internet', 'your_network']) {
    const no = { class: 'local_only', destination };
    assert.equal(level.refusalHint(no, 'off', 'api_ok', 'api_ok', 'on'), null, destination);
    assert.equal(level.refusalHint(no, 'on', 'api_ok', 'api_ok', 'off'), null, destination);
  }
});

test('a page that is reading again shows neither on nor off', async () => {
  gateway({ [`GET ${SWITCH}`]: () => ({ enabled: false }) });
  const tree = await mount(AirplaneSwitch, { seen: 'loading', failed: false }).settle();
  assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
});

test('while a turn is on its way the old answer is gone, and the button keeps its name', async () => {
  for (const [enabled, pressed] of [[false, 'Turn on'], [true, 'Turn off']]) {
    gateway({ [`GET ${SWITCH}`]: () => ({ enabled }), [`PUT ${SWITCH}`]: () => new Promise(() => {}) });
    const screen = mount(AirplaneSwitch);
    button(await screen.settle(), pressed).props.onClick();
    const tree = await screen.settle();
    assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
    assert.deepEqual(buttons(tree), [pressed]);
  }
});

test('a send is held here, and said so, while either switch is not known', () => {
  for (const [lock, airplane, name] of [['off', 'unreadable', 'Airplane Mode'], ['off', 'loading', 'Airplane Mode'], ['unreadable', 'off', 'Local Only']]) {
    assert.equal(level.sendAs('api_ok', lock, airplane), 'local_only');
    assert.equal(level.unsureNote('api_ok', lock, airplane), `TOOL could not tell whether ${name} is on, so this goes to models on this computer only.`);
  }
  // Nothing to say where that is not why.
  for (const [chosen, lock, airplane] of [['api_ok', 'off', 'off'], ['api_ok', 'on', 'unreadable'], ['api_ok', 'off', 'on'], ['local_only', 'off', 'unreadable']]) {
    assert.equal(level.unsureNote(chosen, lock, airplane), null, `${chosen} ${lock} ${airplane}`);
  }
});

test("the phone's button names neither off nor the chosen level while a switch is not known", () => {
  const unknown = 'Unknown — treating as on';
  assert.equal(level.phoneBadge(false, 'api_ok', 'loading', 'loading'), unknown);
  for (const airplane of ['loading', 'unreadable']) assert.equal(level.phoneBadge(true, 'api_ok', 'off', airplane), unknown, airplane);
  assert.equal(level.phoneBadge(true, 'api_ok', 'off', 'on'), air.AIRPLANE_BADGE);
  assert.equal(level.phoneBadge(true, 'api_ok', 'on', 'unreadable'), 'Local Only lock on');
  assert.equal(level.phoneBadge(true, 'api_ok', 'off', 'off'), level.levelName('api_ok'));
});

test('while Retry is on its way the switch stays unknown and offers no Retry twice', async () => {
  let slow = null;
  gateway({ [`GET ${SWITCH}`]: () => (slow ? slow.promise : answer(500, {})) });
  const screen = mount(AirplaneSwitch);
  let tree = await screen.settle();
  slow = held();
  button(tree, 'Retry').props.onClick();
  tree = await screen.settle();
  assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
  assert.deepEqual(buttons(tree), ['Turn on']);
  screen.unmount();
});

test('a page that could not read Airplane Mode shows neither on nor off', async () => {
  gateway({ [`GET ${SWITCH}`]: () => ({ enabled: false }) });
  const tree = await mount(AirplaneSwitch, { seen: 'unreadable' }).settle();
  assert.match(words(tree), /Airplane Mode Unknown — treating as on/);
});

test('a screen with its own level stays here while a switch is not known', async () => {
  for (const [lock, expected] of [[{ enabled: false, airplane: false }, 'api_ok'], [{ enabled: false }, 'local_only'], [answer(500, {}), 'local_only']]) {
    gateway({ [`GET ${LOCK}`]: () => lock });
    const got = await level.levelNow('api_ok');
    assert.equal(got.level, expected);
    assert.equal(got.note === null, expected === 'api_ok');
  }
});

test('while a switch is not known, no wider level may be chosen', () => {
  for (const state of ['loading', 'unreadable']) {
    for (const [lock, airplane] of [[state, 'off'], ['off', state]]) {
      assert.equal(level.mayChoose('api_ok', 'local_only', lock, airplane), false, `${lock} ${airplane}`);
      assert.equal(level.mayChoose('self_hosted', 'local_only', lock, airplane), false);
      assert.equal(level.mayChoose('local_only', 'api_ok', lock, airplane), true);
      assert.equal(level.headerBadge('api_ok', lock, undefined, airplane), 'Unknown — treating as on');
    }
  }
  assert.equal(level.mayChoose('api_ok', 'local_only', 'off', 'off'), true);
});

test('a turn that did not work is said so, and it is read again', async () => {
  for (const given of [answer(500, {}), { enabled: false }]) {
    let reads = 0;
    gateway({
      [`GET ${SWITCH}`]: () => ({ enabled: ++reads > 1 }),
      [`PUT ${SWITCH}`]: () => given,
    });
    const screen = mount(AirplaneSwitch);
    button(await screen.settle(), 'Turn on').props.onClick();
    const tree = await screen.settle();
    assert.match(words(tree), /Could not confirm whether Airplane Mode was turned on\./);
    assert.match(words(tree), /Airplane Mode On/);
    assert.equal(reads, 2);
  }
});

test('while Airplane Mode alone holds, the chosen level is what is sent', () => {
  assert.equal(level.lockStateOf(HELD), 'off');
  assert.equal(level.sendAs('api_ok', level.lockStateOf(HELD)), 'api_ok');
  for (const source of ['env', 'settings']) {
    const lock = level.lockStateOf({ enabled: true, source, airplane: true });
    assert.equal(level.sendAs('api_ok', lock), 'local_only', source);
  }
  assert.deepEqual(parseLocalOnlyPut(HELD), { enabled: false, source: null, error: null });
  assert.equal(normalizeLocalOnly(HELD).enabled, false);
  assert.equal(normalizeLocalOnly(HELD).airplane, true);
});

test('the chat says Airplane Mode where it is what holds', () => {
  assert.equal(level.headerBadge('api_ok', 'off', 'api_ok', 'on'), air.AIRPLANE_BADGE);
  assert.notEqual(level.headerBadge('api_ok', 'off', 'api_ok', 'unreadable'), 'Local + BYOK API');
  assert.equal(level.chatNote('api_ok', 'api_ok', 'off', 'on'), air.AIRPLANE_NOTE);
  const no = { class: 'local_only', destination: 'your_network' };
  assert.equal(level.refusalHint(no, 'off', 'api_ok', 'api_ok', 'on'), null);
});

test('pages that say why nothing is sent name the right switch', async () => {
  assert.equal(parseLocalOnlyResult(200, HELD).label, air.AIRPLANE_BADGE);
  assert.equal(parseLocalOnlyResult(200, { enabled: true, source: 'settings' }).label, 'On');

  const fromEnv = /^Local Only is on, so .*HARNESS_LOCAL_ONLY set it where TOOL is started, not on the page/;
  for (const [lock, name] of [[HELD, /^Airplane Mode/], [{ enabled: true, source: 'settings' }, /^Local Only is on.*Turn it off in Settings/], [{ enabled: true, source: 'env' }, fromEnv]]) {
    let said = '';
    gateway({ [`GET ${LOCK}`]: () => lock });
    assert.equal(await readLocalOnly(fetch, (words) => (said = words)), true);
    assert.match(said, name);

    gateway({ [`GET ${LOCK}`]: () => lock, 'GET /api/provider-balances': () => ({ providers: [] }) });
    const card = createCard();
    await card.open();
    assert.equal(card.get().localOnly, true);
    assert.match(card.get().offWords, name);
    card.close();
  }
});
