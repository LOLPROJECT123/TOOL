import assert from 'node:assert/strict';
import test from 'node:test';
import {
  MAX_QUOTE_CHARS,
  formatQuotedBlock,
  insertQuoteIntoDraft,
  normalizeQuoteText,
  selectedTextWithin,
} from './quoteToComposer.ts';

test('normalizeQuoteText normalizes CRLF, CR, outer whitespace, and excessive blank lines', () => {
  const res = normalizeQuoteText('  line 1\r\n\r\n\r\nline 2\r\r\r\rline 3  ');
  assert.deepEqual(res, {
    text: 'line 1\n\nline 2\n\nline 3',
    truncated: false,
  });
});

test('normalizeQuoteText leaves text at exact MAX_QUOTE_CHARS untruncated', () => {
  const exact = 'a'.repeat(MAX_QUOTE_CHARS);
  const res = normalizeQuoteText(exact);
  assert.equal(res.truncated, false);
  assert.equal(res.text.length, MAX_QUOTE_CHARS);
  assert.equal(res.text, exact);
});

test('normalizeQuoteText truncates text over MAX_QUOTE_CHARS', () => {
  const over = 'b'.repeat(MAX_QUOTE_CHARS + 25);
  const res = normalizeQuoteText(over);
  assert.equal(res.truncated, true);
  assert.equal(res.text.length, MAX_QUOTE_CHARS);
  assert.equal(res.text, 'b'.repeat(MAX_QUOTE_CHARS));
});

test('normalizeQuoteText avoids splitting a UTF-16 surrogate pair at the truncation boundary', () => {
  // 1999 ASCII chars + 2-code-unit emoji (high surrogate at index 1999, low at 2000).
  const prefix = 'x'.repeat(MAX_QUOTE_CHARS - 1);
  const input = `${prefix}😀tail`;
  const res = normalizeQuoteText(input);
  assert.equal(res.truncated, true);
  assert.equal(res.text.length, MAX_QUOTE_CHARS - 1);
  assert.equal(res.text, prefix);
});

test('formatQuotedBlock handles single line, multi-line, and inner empty lines', () => {
  assert.equal(formatQuotedBlock('hello'), '> hello');
  assert.equal(formatQuotedBlock('first\n\nsecond\nthird'), '> first\n>\n> second\n> third');
});

test('insertQuoteIntoDraft returns null for empty or whitespace-only quote', () => {
  assert.equal(insertQuoteIntoDraft('hello', ''), null);
  assert.equal(insertQuoteIntoDraft('hello', '   \r\n\t  '), null);
});

test('insertQuoteIntoDraft inserts into an empty draft', () => {
  const res = insertQuoteIntoDraft('   ', 'quoted line');
  assert.deepEqual(res, {
    draft: '> quoted line\n\n',
    truncated: false,
  });
});

test('insertQuoteIntoDraft appends after existing draft with or without trailing spaces', () => {
  assert.deepEqual(insertQuoteIntoDraft('Follow up', 'quoted\n\ntext'), {
    draft: 'Follow up\n\n> quoted\n>\n> text\n\n',
    truncated: false,
  });
  assert.deepEqual(insertQuoteIntoDraft('Follow up   \n', 'quoted'), {
    draft: 'Follow up\n\n> quoted\n\n',
    truncated: false,
  });
});

test('insertQuoteIntoDraft propagates truncated flag and marks clipped quote with ellipsis', () => {
  const res = insertQuoteIntoDraft('', 'z'.repeat(MAX_QUOTE_CHARS + 10));
  assert.ok(res);
  assert.equal(res.truncated, true);
  assert.equal(res.draft, `> ${'z'.repeat(MAX_QUOTE_CHARS)}…\n\n`);
});

test('selectedTextWithin returns null for missing container, missing selection, or collapsed selection', () => {
  const container = { contains: () => true };
  assert.equal(selectedTextWithin(null, { isCollapsed: false, rangeCount: 1 }), null);
  assert.equal(selectedTextWithin(container, null), null);
  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: true,
      rangeCount: 1,
      getRangeAt: () => ({ startContainer: {}, endContainer: {} }),
      toString: () => 'ignored',
    }),
    null,
  );
  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: false,
      rangeCount: 0,
      toString: () => 'ignored',
    }),
    null,
  );
});

test('selectedTextWithin returns trimmed text only when selection stays inside container', () => {
  const insideA = {};
  const insideB = {};
  const outside = {};
  const container = {
    contains: (node) => node === insideA || node === insideB,
  };

  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: false,
      rangeCount: 1,
      anchorNode: insideA,
      focusNode: insideB,
      getRangeAt: () => ({ startContainer: insideA, endContainer: insideB }),
      toString: () => '  picked text  ',
    }),
    'picked text',
  );

  // Range crosses outside container.
  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: false,
      rangeCount: 1,
      anchorNode: insideA,
      focusNode: outside,
      getRangeAt: () => ({ startContainer: insideA, endContainer: outside }),
      toString: () => 'picked text',
    }),
    null,
  );

  // Anchor/focus outside container even if range endpoints are inside.
  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: false,
      rangeCount: 1,
      anchorNode: outside,
      focusNode: insideB,
      getRangeAt: () => ({ startContainer: insideA, endContainer: insideB }),
      toString: () => 'picked text',
    }),
    null,
  );
});

test('selectedTextWithin checks all ranges in multi-range selections', () => {
  const insideA = {};
  const insideB = {};
  const outside = {};
  const container = {
    contains: (node) => node === insideA || node === insideB,
  };

  const allInside = [
    { startContainer: insideA, endContainer: insideA },
    { startContainer: insideB, endContainer: insideB },
  ];
  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: false,
      rangeCount: allInside.length,
      anchorNode: insideA,
      focusNode: insideB,
      getRangeAt: (i) => allInside[i],
      toString: () => '  multi inside  ',
    }),
    'multi inside',
  );

  const secondOutside = [
    { startContainer: insideA, endContainer: insideB },
    { startContainer: insideA, endContainer: outside },
  ];
  assert.equal(
    selectedTextWithin(container, {
      isCollapsed: false,
      rangeCount: secondOutside.length,
      anchorNode: insideA,
      focusNode: insideB,
      getRangeAt: (i) => secondOutside[i],
      toString: () => 'leaked text',
    }),
    null,
  );
});
