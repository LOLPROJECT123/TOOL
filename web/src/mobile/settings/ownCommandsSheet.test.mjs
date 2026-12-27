import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { find, gateway, mount, words } from '../shell/testing/screenStand.mjs';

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

test('docs/commands.md notes custom slash commands in desktop and phone Settings', () => {
  const docs = readFileSync(new URL('../../../../docs/commands.md', import.meta.url), 'utf8');
  assert.match(docs, /desktop Settings/i);
  assert.match(docs, /phone Settings/i);
  assert.match(docs, /Custom slash commands/);
});
