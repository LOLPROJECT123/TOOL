import assert from 'node:assert/strict';
import test from 'node:test';
import {
  MAX_BTW_QUESTION,
  MAX_QUOTES,
  MAX_QUOTE_CHARS,
  addQuote,
  buildBtwQuestionWithQuote,
  buildPromoteText,
  canPersistBtwHistory,
  clampToolbarPosition,
  formatPromptWithQuotes,
  isRequestCurrent,
  parseQuoteShortcut,
  removeQuote,
  sanitizeQuoteText,
  updateQuoteText,
} from './logic.ts';

test('sanitizeQuoteText caps length before cleaning and strips hidden/bidi/tag/control chars', () => {
  const hidden = 'Hello\u200B\u202Eworld\uFEFF\u00AD\u061C\u2060\u{E0041}\u0007\u0000!\nLine\t2';
  assert.equal(sanitizeQuoteText(hidden), 'Helloworld!\nLine\t2');

  assert.equal(sanitizeQuoteText('\u200B\u202A\u0001   \uFEFF'), '');
  assert.equal(sanitizeQuoteText('   '), '');

  const long = `${'a'.repeat(MAX_QUOTE_CHARS + 200)}\u200B`;
  const result = sanitizeQuoteText(long);
  assert.equal(result.length, MAX_QUOTE_CHARS);
});

test('parseQuoteShortcut handles Ctrl/Cmd+L and Ctrl/Cmd+E and ignores modifiers/IME', () => {
  assert.equal(parseQuoteShortcut({ key: 'l', ctrlKey: true }), 'quote');
  assert.equal(parseQuoteShortcut({ key: 'L', metaKey: true }), 'quote');
  assert.equal(parseQuoteShortcut({ key: 'e', ctrlKey: true }), 'side_question');
  assert.equal(parseQuoteShortcut({ key: 'E', metaKey: true }), 'side_question');

  assert.equal(parseQuoteShortcut({ key: 'l', ctrlKey: true, shiftKey: true }), null);
  assert.equal(parseQuoteShortcut({ key: 'e', ctrlKey: true, altKey: true }), null);
  assert.equal(parseQuoteShortcut({ key: 'l', ctrlKey: true, isComposing: true }), null);
  assert.equal(parseQuoteShortcut({ key: 'l' }), null);
  assert.equal(parseQuoteShortcut({ key: 'k', ctrlKey: true }), null);
});

test('clampToolbarPosition flips below near top and clamps cleanly on 320px narrow viewport', () => {
  const above = clampToolbarPosition(
    { top: 200, left: 100, width: 120, height: 24 },
    { width: 220, height: 48 },
    { width: 1024, height: 768 },
    8,
    8,
  );
  assert.equal(above.placement, 'above');
  assert.equal(above.top, 144);
  assert.equal(above.left, 50);

  const flipped = clampToolbarPosition(
    { top: 10, left: 5, width: 40, height: 20 },
    { width: 280, height: 52 },
    { width: 320, height: 640 },
    8,
    8,
  );
  assert.equal(flipped.placement, 'below');
  assert.equal(flipped.top, 38);
  assert.equal(flipped.left, 8);

  const rightClamped = clampToolbarPosition(
    { top: 120, left: 300, width: 20, height: 20 },
    { width: 280, height: 52 },
    { width: 320, height: 640 },
    8,
    8,
  );
  assert.equal(rightClamped.left, 32);
});

test('addQuote / updateQuoteText / removeQuote dedupe, cap at 6, mark edited, reject empty', () => {
  const make = (id, messageId, text) => ({
    id,
    messageId,
    messageLabel: `Msg ${messageId}`,
    author: 'assistant',
    text,
    createdAt: 1,
  });

  let list = [];
  list = addQuote(list, make('q1', 'm1', 'First quote'));
  assert.equal(list.length, 1);

  // Deduplicate identical (messageId, text).
  list = addQuote(list, make('q2', 'm1', '  First quote\u200B  '));
  assert.equal(list.length, 1);

  // Reject empty after sanitization.
  list = addQuote(list, make('q-empty', 'm2', '\u200B\uFEFF'));
  assert.equal(list.length, 1);

  // Cap at MAX_QUOTES (6).
  for (let i = 2; i <= MAX_QUOTES + 3; i++) {
    list = addQuote(list, make(`q${i}`, `m${i}`, `Quote ${i}`));
  }
  assert.equal(list.length, MAX_QUOTES);

  // Empty edit is rejected.
  const unchanged = updateQuoteText(list, 'q1', '\u200B   ');
  assert.equal(unchanged[0].text, 'First quote');
  assert.equal(unchanged[0].edited, undefined);

  // Valid edit updates text and marks edited: true.
  const edited = updateQuoteText(list, 'q1', 'Updated quote');
  assert.equal(edited[0].text, 'Updated quote');
  assert.equal(edited[0].edited, true);

  // Remove quote.
  const removed = removeQuote(edited, 'q1');
  assert.equal(removed.length, MAX_QUOTES - 1);
  assert.equal(removed.some((q) => q.id === 'q1'), false);
});

test('formatPromptWithQuotes renders plain-text blockquotes prepended to prompt', () => {
  const quotes = [
    {
      id: 'q1',
      messageId: 'm1',
      messageLabel: 'Assistant reply 1',
      author: 'assistant',
      text: 'Line A\nLine B',
      edited: true,
      createdAt: 1,
    },
    {
      id: 'q2',
      messageId: 'm2',
      messageLabel: 'User message 2',
      author: 'user',
      text: 'Second quote',
      createdAt: 2,
    },
  ];

  const out = formatPromptWithQuotes(quotes, 'Please clarify both.');
  assert.equal(
    out,
    '> Quoted from Assistant reply 1 (edited):\n> Line A\n> Line B\n\n> Quoted from User message 2:\n> Second quote\n\nPlease clarify both.',
  );
  assert.equal(formatPromptWithQuotes([], 'Hello'), 'Hello');
});

test('buildBtwQuestionWithQuote preserves user question and enforces <= 2000 chars', () => {
  const hugeQuote = {
    messageLabel: 'Assistant reply 4',
    text: 'X'.repeat(5000),
  };
  const question = 'Why did this step fail?';
  const combined = buildBtwQuestionWithQuote(question, hugeQuote);
  assert.ok(combined.length <= MAX_BTW_QUESTION, `expected <= ${MAX_BTW_QUESTION}, got ${combined.length}`);
  assert.ok(combined.endsWith(question), 'user question must never be truncated');
  assert.ok(combined.includes('Excerpt from Assistant reply 4:'));
});

test('buildPromoteText formats answer and quote_and_answer and marks unbacked honestly', () => {
  const quote = { messageLabel: 'Assistant reply 2', text: 'Retry after 5s' };
  const unbacked = {
    question: 'Is that guaranteed?',
    answer: 'Not guaranteed.',
    model: 'local-model',
    backed: false,
  };

  const answerOnly = buildPromoteText('answer', unbacked, quote);
  assert.ok(answerOnly.includes('(not backed by recorded data)'));
  assert.ok(!answerOnly.startsWith('> Quoted from'));

  const withQuote = buildPromoteText('quote_and_answer', unbacked, quote);
  assert.ok(withQuote.startsWith('> Quoted from Assistant reply 2:\n> Retry after 5s\n\n'));
  assert.ok(withQuote.includes('(not backed by recorded data)'));
});

test('canPersistBtwHistory returns false for ephemeral or missing sessionId', () => {
  assert.equal(canPersistBtwHistory(true, 'session-123'), false);
  assert.equal(canPersistBtwHistory(false, ''), false);
  assert.equal(canPersistBtwHistory(false, '   '), false);
  assert.equal(canPersistBtwHistory(false, null), false);
  assert.equal(canPersistBtwHistory(false, 'session-123'), true);
});

test('isRequestCurrent guards stale and inactive responses', () => {
  assert.equal(isRequestCurrent(3, 3, true), true);
  assert.equal(isRequestCurrent(2, 3, true), false);
  assert.equal(isRequestCurrent(3, 3, false), false);
});
