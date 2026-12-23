import assert from 'node:assert/strict';
import test from 'node:test';
import {
  backendNotice,
  costLabelFor,
  formatImageBytes,
  splitMasonry,
  svgToDataUrl,
  validatePrompt,
} from './logic.ts';

test('costLabelFor returns honest labels for each backend', () => {
  assert.equal(costLabelFor('local'), '$0.00 (local)');
  assert.equal(costLabelFor('fleet'), 'fleet (self-hosted)');
  assert.equal(costLabelFor('byok'), 'BYOK est');
});

test('validatePrompt rejects empty and overly long prompts', () => {
  assert.equal(validatePrompt('   '), 'Enter a prompt first.');
  assert.equal(validatePrompt('a'.repeat(1001)), 'Prompt must be 1000 characters or fewer.');
  assert.equal(validatePrompt('calm mountain ridge'), null);
});

test('backendNotice enforces Local Only for BYOK', () => {
  assert.equal(backendNotice('local', true), null);
  assert.match(backendNotice('byok', true) ?? '', /Local Only/i);
  assert.match(backendNotice('byok', false) ?? '', /not configured/i);
  assert.match(backendNotice('fleet', false) ?? '', /fleet/i);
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
