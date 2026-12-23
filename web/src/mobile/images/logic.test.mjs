import assert from 'node:assert/strict';
import test from 'node:test';
import {
  NO_IMAGE_MODEL_NOTE,
  PATTERN_LABEL,
  formatImageBytes,
  splitMasonry,
  svgToDataUrl,
  validatePrompt,
} from './logic.ts';

test('honest pattern labels are exported', () => {
  assert.equal(PATTERN_LABEL, 'Pattern, made on this computer');
  assert.match(NO_IMAGE_MODEL_NOTE, /no image model here yet/i);
});

test('validatePrompt rejects empty and overly long text', () => {
  assert.equal(validatePrompt('   '), 'Enter some words first.');
  assert.equal(validatePrompt('a'.repeat(1001)), 'Text must be 1000 characters or fewer.');
  assert.equal(validatePrompt('calm mountain ridge'), null);
});

test('svgToDataUrl produces offline UTF-8 data URL', () => {
  const url = svgToDataUrl('<svg><rect/></svg>');
  assert.ok(url.startsWith('data:image/svg+xml;charset=utf-8,'));
  assert.ok(url.includes(encodeURIComponent('<svg>')));
});

test('splitMasonry alternates items across two columns', () => {
  const [left, right] = splitMasonry(['a', 'b', 'c', 'd', 'e']);
  assert.deepEqual(left, ['a', 'c', 'e']);
  assert.deepEqual(right, ['b', 'd']);
});

test('formatImageBytes formats sizes cleanly', () => {
  assert.equal(formatImageBytes(512), '512 B');
  assert.equal(formatImageBytes(2048), '2.0 KB');
  assert.equal(formatImageBytes(-1), 'Unavailable');
});
