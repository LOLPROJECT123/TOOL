import assert from 'node:assert/strict';
import test from 'node:test';
import {
  MAX_SUMMARY_EDIT_BODY_BYTES,
  MAX_SUMMARY_EDIT_BYTES,
  parseEditSummaryResponse,
  savedSummaryMessage,
  submitSummaryEdit,
  utf8ByteLength,
  validateSummaryEdit,
} from './compactionSummaryEdit.ts';

test('constants match backend limits', () => {
  assert.equal(MAX_SUMMARY_EDIT_BYTES, 16384);
  assert.equal(MAX_SUMMARY_EDIT_BODY_BYTES, 32 * 1024);
});

test('utf8ByteLength counts ASCII and multi-byte UTF-8 characters', () => {
  assert.equal(utf8ByteLength(''), 0);
  assert.equal(utf8ByteLength('hello'), 5);
  assert.equal(utf8ByteLength('你好'), 6);
  assert.equal(utf8ByteLength('😀'), 4);
  assert.equal(utf8ByteLength('aé你😀'), 1 + 2 + 3 + 4);
});

test('validateSummaryEdit rejects empty, whitespace-only, and over-limit inputs', () => {
  const empty = validateSummaryEdit('');
  assert.equal(empty.ok, false);
  assert.equal(empty.bytes, 0);

  const ws = validateSummaryEdit('   \n\t  ');
  assert.equal(ws.ok, false);
  assert.equal(ws.bytes, 7);

  const exact = 'a'.repeat(MAX_SUMMARY_EDIT_BYTES);
  const exactRes = validateSummaryEdit(exact);
  assert.equal(exactRes.ok, true);
  assert.equal(exactRes.bytes, MAX_SUMMARY_EDIT_BYTES);
  assert.equal(exactRes.text, exact);

  const over = 'a'.repeat(MAX_SUMMARY_EDIT_BYTES + 1);
  const overRes = validateSummaryEdit(over);
  assert.equal(overRes.ok, false);
  assert.equal(overRes.bytes, MAX_SUMMARY_EDIT_BYTES + 1);

  // Multi-byte UTF-8 crossing 16384 bytes even when JS string length < 16384.
  const emojiOver = '😀'.repeat(4097);
  assert.ok(emojiOver.length < MAX_SUMMARY_EDIT_BYTES);
  const emojiRes = validateSummaryEdit(emojiOver);
  assert.equal(emojiRes.ok, false);
  assert.equal(emojiRes.bytes, 4097 * 4);
});

test('parseEditSummaryResponse accepts valid shape and rejects missing or wrong fields', () => {
  const valid = {
    ok: true,
    snapshot_id: 'snap-1',
    session_id: 'sess-1',
    summary_event_id: 'ev-2',
    text: 'edited summary',
    redacted: false,
    edited: true,
  };
  assert.deepEqual(parseEditSummaryResponse(valid), valid);

  assert.equal(parseEditSummaryResponse(null), null);
  assert.equal(parseEditSummaryResponse('nope'), null);
  assert.equal(parseEditSummaryResponse({ ...valid, ok: false }), null);
  assert.equal(parseEditSummaryResponse({ ...valid, edited: false }), null);
  assert.equal(parseEditSummaryResponse({ ...valid, redacted: 'yes' }), null);
  assert.equal(parseEditSummaryResponse({ ...valid, snapshot_id: '' }), null);
  assert.equal(parseEditSummaryResponse({ ...valid, session_id: 123 }), null);
  assert.equal(parseEditSummaryResponse({ ...valid, summary_event_id: undefined }), null);
  assert.equal(parseEditSummaryResponse({ ...valid, text: null }), null);
});

test('savedSummaryMessage distinguishes plain and redacted saves', () => {
  assert.equal(savedSummaryMessage(false), 'Summary saved.');
  assert.equal(
    savedSummaryMessage(true),
    'Saved. Secrets found in the text were redacted before saving.',
  );
});

test('submitSummaryEdit happy path and redacted response', async () => {
  const originalFetch = globalThis.fetch;
  try {
    let seenUrl = '';
    let seenInit = null;
    globalThis.fetch = async (url, init) => {
      seenUrl = String(url);
      seenInit = init;
      return new Response(
        JSON.stringify({
          ok: true,
          snapshot_id: 'snap/1',
          session_id: 'sess-1',
          summary_event_id: 'ev-9',
          text: 'Updated [REDACTED]',
          redacted: true,
          edited: true,
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    };

    const res = await submitSummaryEdit('snap/1', 'Updated sk-secret', 'sess-1');
    assert.equal(seenUrl, '/api/compaction/snap%2F1/summary');
    assert.equal(seenInit.method, 'PUT');
    assert.deepEqual(JSON.parse(seenInit.body), {
      summary: 'Updated sk-secret',
      session_id: 'sess-1',
    });
    assert.equal(res.redacted, true);
    assert.equal(res.text, 'Updated [REDACTED]');
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('submitSummaryEdit maps 409 working, 403, 413, and malformed JSON', async () => {
  const originalFetch = globalThis.fetch;
  try {
    globalThis.fetch = async () =>
      new Response(
        JSON.stringify({
          ok: false,
          code: 'working',
          error: 'This chat is still working on a reply. Wait for it, or press Stop first.',
        }),
        { status: 409, headers: { 'Content-Type': 'application/json' } },
      );
    await assert.rejects(() => submitSummaryEdit('s1', 'hi'), /still working on a reply/i);

    globalThis.fetch = async () =>
      new Response(JSON.stringify({ ok: false, code: 'forbidden' }), { status: 403 });
    await assert.rejects(() => submitSummaryEdit('s1', 'hi'), /owner/i);

    globalThis.fetch = async () =>
      new Response(JSON.stringify({ ok: false, code: 'payload_too_large' }), { status: 413 });
    await assert.rejects(() => submitSummaryEdit('s1', 'hi'), /32 KiB/i);

    globalThis.fetch = async () =>
      new Response('{not json', { status: 200, headers: { 'Content-Type': 'application/json' } });
    await assert.rejects(() => submitSummaryEdit('s1', 'hi'), /malformed JSON/i);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('validateSummaryEdit and submitSummaryEdit reject JSON-escaping expansion over 32 KiB', async () => {
  // 6000 NUL control chars = 6000 raw UTF-8 bytes (< 16384),
  // but JSON-escaped as \u0000 (6 bytes each) = 36000+ bytes (> 32768).
  const expanded = '\u0000'.repeat(6000);
  assert.ok(utf8ByteLength(expanded) < MAX_SUMMARY_EDIT_BYTES);
  const res = validateSummaryEdit(expanded);
  assert.equal(res.ok, false);
  assert.equal(res.bytes, 6000);
  assert.match(res.error, /32768 byte limit/i);

  const originalFetch = globalThis.fetch;
  let called = false;
  try {
    globalThis.fetch = async () => {
      called = true;
      throw new Error('fetch should not be called');
    };
    await assert.rejects(() => submitSummaryEdit('s1', expanded, 'sess-1'), /32768 byte limit/i);
    assert.equal(called, false);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('validateSummaryEdit accounts for session_id in serialized body size', () => {
  // 5458 * 6 = 32748 bytes + '{"summary":"' (12) + '"}' (2) = 32762 (fits without session_id),
  // adding session_id pushes it past 32768.
  const text = '\u0000'.repeat(5458);
  assert.equal(validateSummaryEdit(text).ok, true);
  const withSession = validateSummaryEdit(text, 'session-123456');
  assert.equal(withSession.ok, false);
  assert.match(withSession.error, /32768 byte limit/i);
});
