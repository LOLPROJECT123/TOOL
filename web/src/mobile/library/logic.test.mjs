import assert from 'node:assert/strict';
import test from 'node:test';
import {
  QUICK_FILTERS,
  buildSearchUrl,
  formatBytes,
  formatCount,
  hasQueryFilter,
  kindLabel,
  toggleQueryFilter,
} from './logic.ts';

test('buildSearchUrl creates relative /api URLs', () => {
  const url = buildSearchUrl('  roadmap notes  ', 'files');
  assert.equal(url, '/api/library/search?q=roadmap+notes&kind=files');
  assert.ok(!url.startsWith('http'));
});

test('formatBytes never fabricates 0 for null', () => {
  assert.equal(formatBytes(null), 'Unavailable');
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(1536), '1.5 KB');
  assert.equal(formatBytes(2 * 1024 * 1024), '2.0 MB');
});

test('formatCount never fabricates 0 for null', () => {
  assert.equal(formatCount(null, 'file', 'files'), 'Unavailable');
  assert.equal(formatCount(1, 'file', 'files'), '1 file');
  assert.equal(formatCount(3, 'file', 'files'), '3 files');
});

test('kindLabel returns plain labels', () => {
  assert.equal(kindLabel('files'), 'File');
  assert.equal(kindLabel('images'), 'Image');
  assert.equal(kindLabel('chats'), 'Chat');
  assert.equal(kindLabel('other'), 'Item');
});

test('toggleQueryFilter adds and removes tokens idempotently with clean whitespace', () => {
  assert.deepEqual(
    QUICK_FILTERS.map((f) => f.token),
    ['ext:md', 'ext:rs', 'min_bytes:1024'],
  );
  assert.equal(toggleQueryFilter('', 'ext:md'), 'ext:md');
  assert.equal(toggleQueryFilter('   ', 'ext:rs'), 'ext:rs');
  assert.equal(toggleQueryFilter('roadmap   notes', 'ext:md'), 'roadmap notes ext:md');
  assert.equal(toggleQueryFilter('roadmap  ext:md   notes', 'ext:md'), 'roadmap notes');
  assert.equal(toggleQueryFilter('EXT:MD notes', 'ext:md'), 'notes');
  assert.equal(toggleQueryFilter('ext:.md notes', 'ext:md'), 'notes');
  assert.equal(toggleQueryFilter('ext:md notes', 'ext:.md'), 'notes');
  assert.equal(toggleQueryFilter(toggleQueryFilter('notes', 'min_bytes:1024'), 'min_bytes:1024'), 'notes');
  assert.equal(hasQueryFilter('notes ext:md', 'ext:md'), true);
  assert.equal(hasQueryFilter('notes EXT:MD', 'ext:md'), true);
  assert.equal(hasQueryFilter('notes ext:.md', 'ext:md'), true);
  assert.equal(hasQueryFilter('notes ext:md', 'ext:.md'), true);
  assert.equal(hasQueryFilter('notes ext:rs', 'ext:md'), false);
});
