import assert from 'node:assert/strict';
import test from 'node:test';
import {
  formatBtwCost,
  formatTuckBytes,
  isValidModelPickerNeeds,
  parseOptionalPositiveInt,
  reorderWaitingItems,
  splitMarkdownFences,
} from './coreHelpers.ts';

test('reorderWaitingItems swaps only waiting items and skips sending items', () => {
  const items = [
    { id: 's1', state: 'sending' },
    { id: 'a', state: 'queued' },
    { id: 's2', state: 'sending' },
    { id: 'b', state: 'queued' },
    { id: 'c', state: 'unsure' },
  ];

  // Moving waiting[0] ('a') down swaps with waiting[1] ('b'), leaving sending items in place.
  assert.deepEqual(reorderWaitingItems(items, 0, 1), ['s1', 'b', 's2', 'a', 'c']);
  // Moving waiting[1] ('b') up swaps with waiting[0] ('a').
  assert.deepEqual(reorderWaitingItems(items, 1, -1), ['s1', 'b', 's2', 'a', 'c']);
  // Moving waiting[2] ('c') up swaps with waiting[1] ('b').
  assert.deepEqual(reorderWaitingItems(items, 2, -1), ['s1', 'a', 's2', 'c', 'b']);
});

test('reorderWaitingItems returns null when out of bounds or invalid', () => {
  const items = [
    { id: 's1', state: 'sending' },
    { id: 'a', state: 'queued' },
    { id: 'b', state: 'queued' },
  ];

  assert.equal(reorderWaitingItems(items, 0, -1), null);
  assert.equal(reorderWaitingItems(items, 1, 1), null);
  assert.equal(reorderWaitingItems(items, -1, 1), null);
  assert.equal(reorderWaitingItems(items, 5, -1), null);
  assert.equal(reorderWaitingItems([{ id: 's1', state: 'sending' }], 0, 1), null);
  assert.equal(reorderWaitingItems([], 0, 1), null);
});

test('splitMarkdownFences handles LF, CRLF, trailing spaces, and unclosed fences', () => {
  assert.deepEqual(splitMarkdownFences(''), []);
  assert.deepEqual(splitMarkdownFences('hello world'), [{ type: 'text', body: 'hello world' }]);

  const lf = 'Intro\n```ts\nconst x = 1;\n```\nOutro';
  assert.deepEqual(splitMarkdownFences(lf), [
    { type: 'text', body: 'Intro\n' },
    { type: 'code', lang: 'ts', body: 'const x = 1;' },
    { type: 'text', body: 'Outro' },
  ]);

  const crlf = 'Before\r\n```python   \r\nprint(1)\r\n```  \r\nAfter';
  assert.deepEqual(splitMarkdownFences(crlf), [
    { type: 'text', body: 'Before\r\n' },
    { type: 'code', lang: 'python', body: 'print(1)' },
    { type: 'text', body: 'After' },
  ]);

  const streaming = 'Working:\n```rust\nfn main() {';
  assert.deepEqual(splitMarkdownFences(streaming), [
    { type: 'text', body: 'Working:\n' },
    { type: 'code', lang: 'rust', body: 'fn main() {', unclosed: true },
  ]);

  const noLang = '```\necho hi\n```';
  assert.deepEqual(splitMarkdownFences(noLang), [
    { type: 'code', lang: 'code', body: 'echo hi' },
  ]);

  const emptyBlock = '```ts\n```\nAfter';
  assert.deepEqual(splitMarkdownFences(emptyBlock), [
    { type: 'code', lang: 'ts', body: '' },
    { type: 'text', body: 'After' },
  ]);

  const trailingBlank = '```ts\na\n\n```';
  assert.deepEqual(splitMarkdownFences(trailingBlank), [
    { type: 'code', lang: 'ts', body: 'a\n' },
  ]);

  const indented = '  ```ts\nx\n  ```';
  assert.deepEqual(splitMarkdownFences(indented), [
    { type: 'code', lang: 'ts', body: 'x' },
  ]);

  const midLine = 'Use ```inline``` here\n```js\nconst y = 2;\n```';
  assert.deepEqual(splitMarkdownFences(midLine), [
    { type: 'text', body: 'Use ```inline``` here\n' },
    { type: 'code', lang: 'js', body: 'const y = 2;' },
  ]);
});

test('parseOptionalPositiveInt handles whitespace, invalid values, and valid numbers', () => {
  assert.equal(parseOptionalPositiveInt(''), null);
  assert.equal(parseOptionalPositiveInt('   '), null);
  assert.equal(parseOptionalPositiveInt('\t\n'), null);
  assert.equal(parseOptionalPositiveInt('-1'), null);
  assert.equal(parseOptionalPositiveInt('abc'), null);
  assert.equal(parseOptionalPositiveInt('NaN'), null);
  assert.equal(parseOptionalPositiveInt('Infinity'), null);
  assert.equal(parseOptionalPositiveInt('0'), 0);
  assert.equal(parseOptionalPositiveInt(' 4096 '), 4096);
  assert.equal(parseOptionalPositiveInt('4.5'), 4.5);
});

test('isValidModelPickerNeeds accepts only known confirmation kinds', () => {
  assert.equal(isValidModelPickerNeeds('confirm_too_large'), true);
  assert.equal(isValidModelPickerNeeds('replace'), true);
  assert.equal(isValidModelPickerNeeds('confirm_in_use'), true);
  assert.equal(isValidModelPickerNeeds('program'), true);

  assert.equal(isValidModelPickerNeeds('unknown_kind'), false);
  assert.equal(isValidModelPickerNeeds('toString'), false);
  assert.equal(isValidModelPickerNeeds('constructor'), false);
  assert.equal(isValidModelPickerNeeds(''), false);
  assert.equal(isValidModelPickerNeeds(null), false);
  assert.equal(isValidModelPickerNeeds(42), false);
});

test('formatTuckBytes formats valid byte counts and rejects invalid inputs', () => {
  assert.equal(formatTuckBytes(0), '0 B');
  assert.equal(formatTuckBytes(512), '512 B');
  assert.equal(formatTuckBytes(1024), '1.0 KB');
  assert.equal(formatTuckBytes(1536), '1.5 KB');
  assert.equal(formatTuckBytes(1024 * 1024), '1.0 MB');
  assert.equal(formatTuckBytes(2.5 * 1024 * 1024), '2.5 MB');
  assert.equal(formatTuckBytes(2 * 1024 * 1024 * 1024), '2.0 GB');

  assert.equal(formatTuckBytes(Number.NaN), 'Unknown size');
  assert.equal(formatTuckBytes(-10), 'Unknown size');
  assert.equal(formatTuckBytes(Number.POSITIVE_INFINITY), 'Unknown size');
  assert.equal(formatTuckBytes('1024'), 'Unknown size');
  assert.equal(formatTuckBytes(null), 'Unknown size');
  assert.equal(formatTuckBytes(undefined), 'Unknown size');
});

test('formatBtwCost formats finite numbers to 5 decimals and returns null otherwise', () => {
  assert.equal(formatBtwCost(0), '0.00000');
  assert.equal(formatBtwCost(0.0123456), '0.01235');
  assert.equal(formatBtwCost(1.5), '1.50000');

  assert.equal(formatBtwCost(Number.NaN), null);
  assert.equal(formatBtwCost(-0.001), null);
  assert.equal(formatBtwCost(Number.POSITIVE_INFINITY), null);
  assert.equal(formatBtwCost('0.01'), null);
  assert.equal(formatBtwCost(null), null);
  assert.equal(formatBtwCost(undefined), null);
});
