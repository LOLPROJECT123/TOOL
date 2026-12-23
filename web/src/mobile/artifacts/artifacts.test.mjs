import test from 'node:test';
import assert from 'node:assert/strict';
import {
  TEMPLATES,
  buildExportMarkdown,
  computeLineDiff,
  createArtifact,
  currentContent,
  formatAttribution,
  restoreVersion,
  safeFileSlug,
  saveNewVersion,
  slideCount,
} from './artifacts.ts';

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

test('saveNewVersion and restoreVersion preserve immutable history and update attribution', () => {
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

test('buildExportMarkdown includes version and attribution header', () => {
  const art = createArtifact({
    kind: 'note',
    title: 'My Checklist!',
    outline: 'Do the thing',
    now: '2026-12-23T08:00:00Z',
  });
  const exported = buildExportMarkdown(art);
  assert.match(exported, /My Checklist! \| Note \| v1 \| Last edited by: You \(local editor\)/);
  assert.match(exported, /Do the thing/);
  assert.equal(safeFileSlug('My Checklist!'), 'my-checklist');
});
