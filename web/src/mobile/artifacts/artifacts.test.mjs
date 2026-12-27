import test from 'node:test';
import assert from 'node:assert/strict';
import {
  TEMPLATES,
  applyTemplateToComposer,
  buildExportMarkdown,
  computeLineDiff,
  isComposerDraftDirty,
  newDocument,
  safeFileSlug,
  slideCount,
} from './artifacts.ts';

const DRAFT = { templateId: 'doc-brief', kind: 'doc', title: '', titleEdited: false, outline: '', alsoStartChat: false };

test('TEMPLATES are strictly local starter templates covering Doc, Deck, Checklist, ADR, Spec', () => {
  const names = TEMPLATES.map((t) => t.name);
  assert.ok(names.includes('Doc Brief'));
  assert.ok(names.includes('Slide Deck'));
  assert.ok(names.includes('Checklist'));
  assert.ok(names.includes('ADR'));
  assert.ok(names.includes('Feature Spec'));
});

test('newDocument scaffolds a deck from its template', () => {
  const deck = newDocument({ ...DRAFT, templateId: 'deck-pitch', title: 'Launch Deck', outline: 'Share the rollout plan.' });
  assert.equal(deck.kind, 'deck');
  assert.equal(deck.title, 'Launch Deck');
  assert.equal(slideCount(deck.content), 5);
  assert.match(deck.content, /Share the rollout plan\./);
  assert.equal(deck.note, 'Created from Slide Deck template');
});

test('newDocument names an untitled blank document', () => {
  const blank = newDocument({ ...DRAFT, templateId: 'blank', kind: 'note' });
  assert.equal(blank.title, 'Untitled Note');
  assert.equal(blank.note, 'Created blank note');
});

test('switching templates updates default title without marking draft unsaved unless user typed', () => {
  const deck = applyTemplateToComposer(DRAFT, 'deck-pitch');
  assert.equal(deck.title, 'Project Deck');
  assert.equal(deck.kind, 'deck');
  assert.equal(deck.titleEdited, false);
  assert.equal(isComposerDraftDirty(deck), false);

  const adr = applyTemplateToComposer(deck, 'doc-adr');
  assert.equal(adr.title, 'ADR: Decision Title');
  assert.equal(adr.kind, 'doc');
  assert.equal(isComposerDraftDirty(adr), false);

  const custom = { ...adr, title: 'My Custom ADR', titleEdited: true };
  const switched = applyTemplateToComposer(custom, 'note-checklist');
  assert.equal(switched.title, 'My Custom ADR');
  assert.equal(switched.kind, 'note');
  assert.equal(isComposerDraftDirty(switched), true);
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
  const doc = { title: 'Café Plan --> v2!', kind: 'note', version: 1 };
  const exported = buildExportMarkdown(doc, 'Do the thing', 'You', false);
  assert.doesNotMatch(exported.split('\n')[0], /-->.*-->/);
  assert.match(exported, /- - >/);
  assert.match(exported, /Note \| v1 \| Last saved by: You/);
  assert.match(buildExportMarkdown(doc, 'x', 'You', true), /v1 \+ unsaved edits/);
  assert.equal(safeFileSlug('Café Résumé'), 'café-résumé');
  assert.equal(safeFileSlug('!!!'), 'artifact');
});
