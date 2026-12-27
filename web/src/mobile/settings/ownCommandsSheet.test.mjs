import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: SettingsScreen } = await import('./SettingsScreen.tsx');
const { OwnCommandsCard } = await import('../../components/OwnCommandsCard.tsx');

const isOwnCommandsSheet = (e) => e.type?.name === 'Sheet' && e.props.title === 'Custom slash commands';

const findAll = (node, pred, out = []) => {
  if (!node || typeof node !== 'object') return out;
  if (Array.isArray(node)) {
    for (const child of node) findAll(child, pred, out);
    return out;
  }
  if (pred(node)) out.push(node);
  if (node.props?.children) findAll(node.props.children, pred, out);
  return out;
};

test('SettingsScreen opens OwnCommandsCard inside a Sheet only when triggered', async () => {
  gateway({});
  const screen = mount(() => SettingsScreen({}));
  let tree = await screen.settle();

  // Closed by default: OwnCommandsCard is not mounted.
  assert.equal(findAll(tree, (e) => e.type === OwnCommandsCard).length, 0);
  assert.equal(findAll(tree, isOwnCommandsSheet).length, 0);

  // Clicking the trigger row opens the Sheet containing OwnCommandsCard.
  const trigger = find(
    tree,
    (e) => e.type === 'button' && /Custom slash commands/.test(words(e)),
  );
  assert.ok(trigger, 'expected "Custom slash commands" trigger button');
  trigger.props.onClick();
  tree = await screen.settle();

  const sheet = find(tree, isOwnCommandsSheet);
  assert.ok(sheet, 'expected Sheet titled "Custom slash commands"');
  assert.ok(find(sheet, (e) => e.type === OwnCommandsCard), 'expected OwnCommandsCard inside Sheet');

  // Closing the sheet unmounts OwnCommandsCard again.
  sheet.props.onClose();
  tree = await screen.settle();
  assert.equal(findAll(tree, (e) => e.type === OwnCommandsCard).length, 0);
  assert.equal(findAll(tree, isOwnCommandsSheet).length, 0);

  screen.unmount();
});

/**
 * The real card, rendered at the moments the sheet may be closed: with a new
 * command still blank, with words in it, while its save is on its way, and after.
 */
async function realCard() {
  const save = held();
  gateway({ 'GET /api/commands/own': () => ({ commands: [] }), 'POST /api/commands/own': () => save.promise });
  const card = mount(OwnCommandsCard);
  await card.settle();
  const shots = { list: card.tree };
  find(card.tree, (e) => e.type === 'button' && words(e) === 'New command').props.onClick();
  await card.settle();
  shots.blank = card.tree;
  find(card.tree, (e) => e.type === 'textarea').props.onChange({ target: { value: 'half' } });
  await card.settle();
  shots.written = card.tree;
  find(card.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
  await card.settle();
  shots.saving = card.tree;
  save.give({});
  await card.settle();
  shots.saved = card.tree;
  card.unmount();
  return shots;
}

/** What the sheet asks the page, answered from what the card rendered. */
function pageOf(shot) {
  return {
    querySelector(wanted) {
      assert.equal(wanted, 'form');
      const form = elements(shot()).find((e) => e.type === 'form');
      if (!form) return null;
      return {
        querySelector(inner) {
          assert.equal(inner, 'button[type="submit"]');
          const save = elements(form).find((e) => e.type === 'button' && e.props.type === 'submit');
          return save && { disabled: !!save.props.disabled };
        },
        querySelectorAll(inner) {
          assert.equal(inner, 'input, textarea');
          return elements(form)
            .filter((e) => e.type === 'input' || e.type === 'textarea')
            .map((e) => ({ value: e.props.value ?? '' }));
        },
      };
    },
  };
}

/** The sheet open over the form as `shot` shows it. */
async function openCommands(shot) {
  gateway({});
  const screen = mount(() => SettingsScreen({}));
  let tree = await screen.settle();
  find(tree, (e) => e.type === 'button' && /Custom slash commands/.test(words(e))).props.onClick();
  tree = await screen.settle();
  const inside = find(find(tree, isOwnCommandsSheet), (e) => e.props.ref);
  inside.props.ref.current = pageOf(shot);
  return {
    async settle() {
      tree = await screen.settle();
    },
    async close() {
      find(tree, isOwnCommandsSheet).props.onClose();
      tree = await screen.settle();
    },
    open: () => findAll(tree, isOwnCommandsSheet).length === 1,
    words: () => words(tree),
    done: () => screen.unmount(),
  };
}

test('closing with a half-written command asks first', async () => {
  const asked = [];
  let answer = false;
  globalThis.window.confirm = (q) => (asked.push(q), answer);
  const card = await realCard();
  const sheet = await openCommands(() => card.written);
  await sheet.close();
  assert.equal(sheet.open(), true);
  assert.match(asked[0], /lost/);
  answer = true;
  await sheet.close();
  assert.equal(sheet.open(), false);
  sheet.done();
  for (const at of ['list', 'blank', 'saved']) {
    const empty = await openCommands(() => card[at]);
    await empty.close();
    assert.equal(empty.open(), false, at);
    empty.done();
  }
  assert.equal(asked.length, 2);
});

test('"Still saving" goes when the save ends', async () => {
  const card = await realCard();
  const ticks = new Map();
  let next = 0;
  Object.assign(globalThis.window, {
    setInterval: (tick) => (ticks.set(++next, tick), next),
    clearInterval: (id) => ticks.delete(id),
  });
  for (const end of ['saved', 'written']) {
    let now = card.saving;
    const sheet = await openCommands(() => now);
    await sheet.close();
    assert.match(sheet.words(), /Still saving/);
    for (const tick of ticks.values()) tick();
    await sheet.settle();
    assert.match(sheet.words(), /Still saving/);
    now = card[end];
    for (const tick of ticks.values()) tick();
    await sheet.settle();
    assert.doesNotMatch(sheet.words(), /Still saving/);
    assert.equal(sheet.open(), true);
    assert.equal(ticks.size, 0);
    sheet.done();
  }
});

test('a save still under way keeps the sheet, and leaving it anyway says the outcome is not known', async () => {
  const card = await realCard();
  const sheet = await openCommands(() => card.saving);
  await sheet.close();
  assert.equal(sheet.open(), true);
  assert.match(sheet.words(), /Still saving/);
  await sheet.close();
  assert.equal(sheet.open(), false);
  assert.match(sheet.words(), /not known whether your command was saved/);
  sheet.done();
});

test('docs/commands.md notes custom slash commands in desktop and phone Settings', () => {
  const docs = readFileSync(new URL('../../../../docs/commands.md', import.meta.url), 'utf8');
  assert.match(docs, /desktop Settings/i);
  assert.match(docs, /phone Settings/i);
  assert.match(docs, /Custom slash commands/);
});
