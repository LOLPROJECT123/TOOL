import assert from 'node:assert/strict';
import test from 'node:test';
import { buildSearchUrl, formatBytes, formatCount, kindLabel } from './logic.ts';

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
