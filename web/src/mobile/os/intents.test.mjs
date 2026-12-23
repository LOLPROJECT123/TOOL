import test from 'node:test';
import assert from 'node:assert/strict';
import {
  INTENT_DEFINITIONS,
  NOTIFICATION_ACTION_CONTRACTS,
  addWatchLaterItem,
  buildIntentUri,
  clearWatchLater,
  hasRequiredScope,
  parseIntentUri,
  parseWatchLaterStorage,
  removeWatchLaterItem,
  sanitizeSharePayload,
  validateNotificationPayload,
} from './intents.ts';

test('parseIntentUri accepts valid harness://intent URIs', () => {
  const quickAsk = parseIntentUri('harness://intent/quick_ask');
  assert.equal(quickAsk.ok, true);
  if (quickAsk.ok) {
    assert.equal(quickAsk.action, 'quick_ask');
    assert.equal(quickAsk.requiredScope, 'share_capture');
    assert.equal(quickAsk.normalizedUri, 'harness://intent/quick_ask');
  }

  const approve = parseIntentUri('harness://intent/approve_pending?card_id=appr_123');
  assert.equal(approve.ok, true);
  if (approve.ok) {
    assert.equal(approve.action, 'approve_pending');
    assert.equal(approve.requiredScope, 'approve_only');
    assert.equal(approve.params.card_id, 'appr_123');
  }

  const share = parseIntentUri('harness://intent/share_to_harness?kind=url&privacy=local_only');
  assert.equal(share.ok, true);
  if (share.ok) {
    assert.equal(share.action, 'share_to_harness');
    assert.equal(share.params.kind, 'url');
    assert.equal(share.params.privacy, 'local_only');
  }
});

test('parseIntentUri rejects non-harness schemes, userinfo, fragments, traversal, and unknown actions', () => {
  assert.equal(parseIntentUri('https://example.com/intent/quick_ask').ok, false);
  assert.equal(parseIntentUri('javascript:alert(1)').ok, false);
  assert.equal(parseIntentUri('harness://user:pass@intent/quick_ask').ok, false);
  assert.equal(parseIntentUri('harness://other/quick_ask').ok, false);
  assert.equal(parseIntentUri('harness://intent/quick_ask#frag').ok, false);
  assert.equal(parseIntentUri('harness://intent/../secret').ok, false);
  assert.equal(parseIntentUri('harness://intent/quick_ask/extra').ok, false);
  assert.equal(parseIntentUri('harness://intent/delete_everything').ok, false);
  assert.equal(parseIntentUri('harness://intent/quick_ask?privacy=cloud').ok, false);
  assert.equal(parseIntentUri('harness://intent/approve_pending?card_id=bad/id').ok, false);
  assert.equal(parseIntentUri('').ok, false);
});

test('parseIntentUri strictly rejects tokens and credentials in query params', () => {
  const badUris = [
    'harness://intent/quick_ask?token=abc123',
    'harness://intent/approve_pending?code=123456',
    'harness://intent/approve_pending?approval_code=123456',
    'harness://intent/approve_pending?payload_hash=deadbeef',
    'harness://intent/share_to_harness?api_key=sk-1234567890abcdef',
    'harness://intent/share_to_harness?access_token=xyz',
    'harness://intent/quick_ask?privacy=Bearer%20secretvalue1234',
    'harness://intent/watch_later?auth=1',
  ];
  for (const uri of badUris) {
    const result = parseIntentUri(uri);
    assert.equal(result.ok, false, `Expected rejection for ${uri}`);
  }
});

test('buildIntentUri enforces validation and scope helpers check granted scopes', () => {
  assert.equal(buildIntentUri('watch_later', { kind: 'url' }), 'harness://intent/watch_later?kind=url');
  assert.throws(() => buildIntentUri('quick_ask', { token: 'secret' }));
  assert.equal(hasRequiredScope(['read_inbox', 'share_capture'], 'share_capture'), true);
  assert.equal(hasRequiredScope(['read_inbox'], 'approve_only'), false);
  assert.equal(INTENT_DEFINITIONS.length, 4);
});

test('sanitizeSharePayload strips secrets, hidden chars, full paths, and respects Local Only', () => {
  const result = sanitizeSharePayload({
    kind: 'url',
    title: 'Docs\u202E link',
    text: 'Use Bearer abcdefghij1234567890 or sk-1234567890abcdef1234',
    url: 'https://user:pass@example.com/guide?token=secret123&page=2&api_key=hidden',
    localOnly: true,
  });

  assert.equal(result.localOnly, true);
  assert.equal(result.allowExternalFetch, false);
  assert.equal(result.title.includes('\u202E'), false);
  assert.equal(result.text.includes('abcdefghij1234567890'), false);
  assert.equal(result.text.includes('sk-1234567890abcdef1234'), false);
  assert.equal(result.text.includes('[REDACTED]'), true);
  assert.equal(result.url, 'https://example.com/guide?page=2');
  assert.deepEqual(result.strippedQueryParams, ['token', 'api_key']);
  assert.ok(result.redactedCount >= 4);
  assert.ok(result.redactedCategories.includes('hidden_chars'));
  assert.ok(result.redactedCategories.includes('url_secret_param'));
  assert.ok(result.redactedCategories.includes('url_userinfo'));
});

test('sanitizeSharePayload strips unsafe URL schemes and full file paths', () => {
  const badUrl = sanitizeSharePayload({
    kind: 'url',
    url: 'javascript:alert(1)',
  });
  assert.equal(badUrl.url, null);
  assert.ok(badUrl.redactedCategories.includes('unsafe_scheme'));

  const fileRef = sanitizeSharePayload({
    kind: 'file_ref',
    text: 'C:\\Users\\alice\\secret\\notes.md',
  });
  assert.equal(fileRef.text, 'notes.md');
  assert.ok(fileRef.redactedCategories.includes('full_path'));
});

test('Watch Later queue deduplicates, bounds, removes, clears, and parses safely', () => {
  const item = sanitizeSharePayload({
    kind: 'url',
    title: 'Rust Book',
    url: 'https://doc.rust-lang.org/book/',
    localOnly: true,
  });

  let queue = addWatchLaterItem([], item, '2026-12-23T00:00:00.000Z');
  assert.equal(queue.length, 1);

  // Deduplicate same URL
  queue = addWatchLaterItem(queue, item, '2026-12-23T01:00:00.000Z');
  assert.equal(queue.length, 1);
  assert.equal(queue[0].addedAt, '2026-12-23T01:00:00.000Z');

  // Remove and clear
  const id = queue[0].id;
  assert.equal(removeWatchLaterItem(queue, id).length, 0);
  assert.equal(clearWatchLater().length, 0);

  // Bounds check at 50 items
  let many = [];
  for (let i = 0; i < 60; i += 1) {
    many = addWatchLaterItem(
      many,
      sanitizeSharePayload({ kind: 'text', title: `Item ${i}` }),
      '2026-12-23T00:00:00.000Z',
    );
  }
  assert.equal(many.length, 50);

  // Storage parsing rejects malformed entries and bad JSON
  assert.deepEqual(parseWatchLaterStorage('not-json'), []);
  assert.deepEqual(parseWatchLaterStorage(JSON.stringify([{ bad: true }])), []);
  const roundTripped = parseWatchLaterStorage(JSON.stringify(queue));
  assert.equal(roundTripped.length, 1);
  assert.equal(roundTripped[0].title, 'Rust Book');
});

test('notification contracts disallow secrets and payload validator blocks forbidden fields', () => {
  for (const contract of NOTIFICATION_ACTION_CONTRACTS) {
    assert.equal(contract.allowsSecretsInPayload, false);
  }
  assert.equal(validateNotificationPayload({ card_id: 'a1', title: '1 pending approval' }).ok, true);
  assert.equal(validateNotificationPayload({ code: '123456' }).ok, false);
  assert.equal(validateNotificationPayload({ transcript: 'hello' }).ok, false);
  assert.equal(validateNotificationPayload({ summary: 'token is sk-1234567890abcdef1234' }).ok, false);
});
