// The way into the memory notes from phone Settings.
import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, elements, find, gateway, mount, words } from '../../shell/testing/screenStand.mjs';

const { default: SettingsScreen } = await import('../SettingsScreen.tsx');
const { MemoryNotes } = await import('./MemoryNotes.tsx');
// The stand-in replaces `Sheet` in screens; this is the real one.
const { Sheet } = await import('../../shell/Sheet.tsx');

const entry = (tree) => find(tree, (e) => e.type === 'button' && words(e).startsWith('Memory notes'));
const notesSheet = (tree) => elements(tree).find((e) => e.type?.name === 'Sheet' && e.props.title === 'Memory notes');

async function opened() {
  gateway({});
  const screen = mount(() => SettingsScreen({}));
  let tree = await screen.settle();
  assert.equal(notesSheet(tree), undefined);
  assert.ok(!elements(tree).some((e) => e.type === MemoryNotes));
  entry(tree).props.onClick();
  tree = await screen.settle();
  return { screen, tree, sheet: notesSheet(tree) };
}

describe('the memory notes entry in phone Settings', () => {
  it('opens the notes, in a Memory section before About', async () => {
    const { screen, tree, sheet } = await opened();
    assert.ok(sheet);
    assert.ok(elements(sheet).some((e) => e.type === MemoryNotes));
    const headings = elements(tree)
      .filter((e) => e.type === 'h2')
      .map((e) => words(e).trim());
    assert.deepEqual(headings.slice(-2), ['Memory', 'About']);
    screen.unmount();
  });

  it('are open at once for who asked for them by /memory', async () => {
    gateway({});
    const screen = mount(() => SettingsScreen({ itemId: 'memory' }));
    let tree = await screen.settle();
    assert.ok(notesSheet(tree));
    notesSheet(tree).props.onClose();
    tree = await screen.settle();
    assert.equal(notesSheet(tree), undefined);
    screen.unmount();
  });

  it('brings the focus back to the entry when the notes are closed', async () => {
    const { screen, sheet } = await opened();
    sheet.props.onClose();
    const tree = await screen.settle();
    assert.equal(notesSheet(tree), undefined);
    assert.ok(entry(tree));
    screen.unmount();

    // The sheet gives the focus back to what had it when it opened.
    let focused = 0;
    const body = {};
    globalThis.document.body = body;
    globalThis.document.activeElement = { isConnected: true, focus: () => (focused += 1) };
    const real = mount(Sheet, sheet.props);
    globalThis.document.activeElement = body;
    real.unmount();
    assert.equal(focused, 1);
  });

  it('shows a phone’s own sign-in the plain sentence', async () => {
    const { screen, sheet } = await opened();
    const notes = elements(sheet).find((e) => e.type === MemoryNotes);
    screen.unmount();
    gateway({ 'GET /api/memory/curated': () => answer(403, { error: 'Phone tokens can only see and decide approvals.' }) });
    const view = mount(notes.type, notes.props);
    await view.settle();
    assert.match(words(view.tree), /This device may not do this\./);
    assert.doesNotMatch(words(view.tree), /Phone tokens|No approved notes/);
    view.unmount();
  });
});
