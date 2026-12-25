import test from 'node:test';
import assert from 'node:assert/strict';
import {
  TEMPLATES,
  addArtifactToSession,
  applyTemplateToComposer,
  buildExportMarkdown,
  clearArtifactDraft,
  clearComposerDraft,
  computeLineDiff,
  createArtifact,
  currentContent,
  formatAttribution,
  getArtifactDraft,
  getComposerDraft,
  getSessionArtifacts,
  hasUnexportedWork,
  isArtifactDraftDirty,
  isComposerDraftDirty,
  isSignedOut,
  markArtifactExported,
  restoreVersion,
  safeFileSlug,
  saveNewVersion,
  setArtifactDraft,
  setComposerDraft,
  setSessionArtifacts,
  slideCount,
  updateArtifactInSession,
} from './artifacts.ts';
import { paired, signedOut } from '../shell/reach.ts';

test('TEMPLATES are strictly local starter templates covering Doc, Deck, Checklist, ADR, Spec', () => {
  const names = TEMPLATES.map((t) => t.name);
  assert.ok(names.includes('Doc Brief'));
  assert.ok(names.includes('Slide Deck'));
  assert.ok(names.includes('Checklist'));
  assert.ok(names.includes('ADR'));
  assert.ok(names.includes('Feature Spec'));
});

test('createArtifact scaffolds a doc or deck with v1 and attribution', () => {
  const deck = createArtifact({
    templateId: 'deck-pitch',
    kind: 'deck',
    title: 'Launch Deck',
    outline: 'Share the rollout plan.',
    now: '2026-12-23T08:00:00Z',
  });

  assert.equal(deck.kind, 'deck');
  assert.equal(deck.currentVersion, 1);
  assert.equal(deck.versions.length, 1);
  assert.equal(slideCount(currentContent(deck)), 5);
  assert.match(currentContent(deck), /Launch Deck/);
  assert.match(currentContent(deck), /Share the rollout plan\./);
  assert.equal(formatAttribution(deck.createdBy), 'You (local editor)');
});

test('saveNewVersion and restoreVersion keep prior versions and update attribution', () => {
  const v1 = createArtifact({
    kind: 'doc',
    title: 'Notes',
    outline: 'Original line',
    now: '2026-12-23T08:00:00Z',
  });

  const modelAttr = { actorKind: 'model', label: 'qwen3-4b-local', residency: 'local' };
  const v2 = saveNewVersion(v1, {
    content: '# Notes\n\nRevised line\n',
    note: 'Tightened draft',
    attribution: modelAttr,
    now: '2026-12-23T08:05:00Z',
  });

  assert.equal(v2.currentVersion, 2);
  assert.equal(v2.versions.length, 2);
  assert.equal(formatAttribution(v2.createdBy), 'You (local editor)');
  assert.equal(formatAttribution(v2.lastEditedBy), 'Model: qwen3-4b-local (local)');

  const v3 = restoreVersion(v2, 1, undefined, '2026-12-23T08:10:00Z');
  assert.equal(v3.currentVersion, 3);
  assert.equal(v3.versions.length, 3);
  assert.equal(currentContent(v3), currentContent(v1));
  assert.equal(v3.versions[0].note, 'Restored from v1');
});

test('unsaved artifact and composer drafts persist in memory until explicitly cleared', () => {
  setSessionArtifacts([]);
  clearComposerDraft();
  const art = createArtifact({ kind: 'doc', title: 'Draft Test', outline: 'Start' });
  addArtifactToSession(art);

  assert.equal(isArtifactDraftDirty(art, getArtifactDraft(art.id)), false);
  setArtifactDraft(art.id, { text: '# Draft Test\n\nEdited text', note: 'wip' });
  assert.equal(isArtifactDraftDirty(art, getArtifactDraft(art.id)), true);
  assert.equal(hasUnexportedWork(), true);

  clearArtifactDraft(art.id);
  assert.equal(isArtifactDraftDirty(art, getArtifactDraft(art.id)), false);

  markArtifactExported(art.id, art.currentVersion);
  assert.equal(hasUnexportedWork(), false);

  setComposerDraft({ templateId: 'doc-brief', kind: 'doc', title: 'My Doc', titleEdited: true, outline: 'Key points', alsoStartChat: false });
  assert.equal(isComposerDraftDirty(getComposerDraft()), true);
  assert.equal(hasUnexportedWork(), true);
  clearComposerDraft();
  assert.equal(hasUnexportedWork(), false);
});

test('unsaved edit still counts as unexported even after saved version was exported', () => {
  setSessionArtifacts([]);
  clearComposerDraft();
  const art = createArtifact({ kind: 'doc', title: 'Export Check', outline: 'Saved text' });
  addArtifactToSession(art);

  markArtifactExported(art.id, art.currentVersion);
  assert.equal(hasUnexportedWork(), false);

  setArtifactDraft(art.id, { text: '# Export Check\n\nUnsaved new line', note: '' });
  assert.equal(hasUnexportedWork(), true);

  const draftExport = buildExportMarkdown(art, '# Export Check\n\nUnsaved new line');
  assert.match(draftExport, /v1 \+ unsaved edits/);
  assert.match(draftExport, /Unsaved new line/);

  clearArtifactDraft(art.id);
  assert.equal(hasUnexportedWork(), false);
});

test('switching templates updates default title without marking draft unsaved unless user typed', () => {
  setSessionArtifacts([]);
  clearComposerDraft();

  const initial = { templateId: 'doc-brief', kind: 'doc', title: '', titleEdited: false, outline: '', alsoStartChat: false };
  const deck = applyTemplateToComposer(initial, 'deck-pitch');
  assert.equal(deck.title, 'Project Deck');
  assert.equal(deck.kind, 'deck');
  assert.equal(deck.titleEdited, false);
  assert.equal(isComposerDraftDirty(deck), false);
  setComposerDraft(deck);
  assert.equal(hasUnexportedWork(), false);

  const adr = applyTemplateToComposer(deck, 'doc-adr');
  assert.equal(adr.title, 'ADR: Decision Title');
  assert.equal(adr.kind, 'doc');
  assert.equal(isComposerDraftDirty(adr), false);

  const custom = { ...adr, title: 'My Custom ADR', titleEdited: true };
  const switched = applyTemplateToComposer(custom, 'note-checklist');
  assert.equal(switched.title, 'My Custom ADR');
  assert.equal(switched.kind, 'note');
  assert.equal(isComposerDraftDirty(switched), true);
  clearComposerDraft();
});

test('addArtifactToSession and updateArtifactInSession never overwrite concurrent saved versions', () => {
  setSessionArtifacts([]);
  const first = createArtifact({ kind: 'doc', title: 'First', outline: 'One' });
  const second = createArtifact({ kind: 'doc', title: 'Second', outline: 'Two' });

  addArtifactToSession(first);
  const firstV2 = saveNewVersion(first, { content: '# First\n\nUpdated One\n' });
  updateArtifactInSession(firstV2);

  // Adding a second artifact reads the latest store instead of an older snapshot.
  addArtifactToSession(second);
  const all = getSessionArtifacts();
  assert.equal(all.length, 2);
  const storedFirst = all.find((a) => a.id === first.id);
  assert.equal(storedFirst.currentVersion, 2);
  assert.match(currentContent(storedFirst), /Updated One/);
});

test('a sign-out keeps the documents and drafts, a new pairing empties them', () => {
  const art = createArtifact({ templateId: null, kind: 'doc', title: 'Private', outline: 'x' });
  addArtifactToSession(art);
  setArtifactDraft(art.id, { text: 'typed', note: '' });
  setComposerDraft({ templateId: 'blank', kind: 'doc', title: 't', titleEdited: true, outline: '', alsoStartChat: false });
  signedOut();
  assert.equal(isSignedOut(), true);
  assert.deepEqual(getSessionArtifacts().map((a) => a.id).includes(art.id), true);
  assert.equal(getArtifactDraft(art.id).text, 'typed');
  assert.equal(getComposerDraft().title, 't');
  paired();
  assert.equal(isSignedOut(), false);
  assert.deepEqual(getSessionArtifacts(), []);
  assert.equal(getArtifactDraft(art.id), undefined);
  assert.equal(getComposerDraft(), null);
});

test('computeLineDiff detects same, removed, and added lines', () => {
  const diff = computeLineDiff('a\nb\nc', 'a\nx\nc\nd');
  assert.deepEqual(diff, [
    { type: 'same', text: 'a' },
    { type: 'removed', text: 'b' },
    { type: 'added', text: 'x' },
    { type: 'same', text: 'c' },
    { type: 'added', text: 'd' },
  ]);
});

test('buildExportMarkdown sanitizes --> and safeFileSlug preserves non-ASCII filenames', () => {
  const art = createArtifact({
    kind: 'note',
    title: 'Café Plan --> v2!',
    outline: 'Do the thing',
    now: '2026-12-23T08:00:00Z',
  });
  const exported = buildExportMarkdown(art);
  assert.doesNotMatch(exported.split('\n')[0], /-->.*-->/);
  assert.match(exported, /- - >/);
  assert.match(exported, /Note \| v1 \| Last edited by: You \(local editor\)/);
  assert.equal(safeFileSlug('Café Résumé'), 'café-résumé');
  assert.equal(safeFileSlug('!!!'), 'artifact');
});
