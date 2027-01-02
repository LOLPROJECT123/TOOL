import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MAX_IMPORT_BYTES,
  MAX_IMPORT_ITEMS,
  MAX_SEARCH_QUERY_BYTES,
  MAX_SUPERSEDE_BYTES,
  buildAsOfUrl,
  buildContradictionsUrl,
  buildExportUrl,
  buildScopeDto,
  buildSearchUrl,
  buildSupersedePayload,
  parseAsOfInput,
  parseAsOfResponse,
  parseContradictionsResponse,
  parseExportResponse,
  parseImportResponse,
  parseSearchResponse,
  parseSupersedeResponse,
  validateImportJson,
} from './memoryLedger.ts';

const VALID_SHA = 'a'.repeat(64);
const VALID_SHA_2 = 'b'.repeat(64);

function makeItem(overrides = {}) {
  return {
    id: 'mem-1',
    scope: { kind: 'bot', id: 'bot-alpha' },
    category: 'note',
    title: 'Deploy target',
    content: 'Use staging first.',
    tags: ['ops'],
    thread_id: null,
    seq: null,
    created_at: '2026-01-01T00:00:00Z',
    provenance: 'asserted',
    content_sha256: VALID_SHA,
    superseded_by: null,
    superseded_at: null,
    ...overrides,
  };
}

test('buildScopeDto handles global, bot, and session strictly', () => {
  assert.deepEqual(buildScopeDto('global'), { ok: true, value: { kind: 'global' } });
  assert.deepEqual(buildScopeDto('global', ''), { ok: true, value: { kind: 'global' } });
  assert.equal(buildScopeDto('global', 'abc').ok, false);
  assert.deepEqual(buildScopeDto('bot', ' my-bot:1 '), {
    ok: true,
    value: { kind: 'bot', id: 'my-bot:1' },
  });
  assert.deepEqual(buildScopeDto('session', 'sess_42.a'), {
    ok: true,
    value: { kind: 'session', id: 'sess_42.a' },
  });
  assert.equal(buildScopeDto('bot', '').ok, false);
  assert.equal(buildScopeDto('session', '   ').ok, false);
  assert.equal(buildScopeDto('bot', 'bad id').ok, false);
  assert.equal(buildScopeDto('bot', 'bad\nid').ok, false);
  assert.equal(buildScopeDto('other', 'x').ok, false);
});

test('URL builders validate params and encode query strings', () => {
  const asOf = buildAsOfUrl('bot', 'bot-1', 'deploy target', 1700000000, 10);
  assert.equal(asOf.ok, true);
  assert.equal(
    asOf.value,
    '/api/memory/as-of?scope_kind=bot&scope_id=bot-1&query=deploy+target&as_of_unix=1700000000&limit=10',
  );
  assert.equal(buildAsOfUrl('global', 'oops', 'q', 100).ok, false);
  assert.equal(buildAsOfUrl('global', '', 'q', 0).ok, false);
  assert.equal(buildAsOfUrl('global', '', 'q', -5).ok, false);
  assert.equal(buildAsOfUrl('global', '', 'q', 100, 0).ok, false);
  assert.equal(buildAsOfUrl('global', '', 'q', 100, 51).ok, false);

  const contra = buildContradictionsUrl('global', undefined, 50, 'ops');
  assert.equal(contra.ok, true);
  assert.equal(contra.value, '/api/memory/contradictions?scope_kind=global&category=ops&limit=50');
  assert.equal(buildContradictionsUrl('global', '', 0).ok, false);
  assert.equal(buildContradictionsUrl('global', '', 51).ok, false);
  assert.equal(buildContradictionsUrl('session', '').ok, false);

  const exp = buildExportUrl('session', 's1', true);
  assert.equal(exp.ok, true);
  assert.equal(exp.value, '/api/memory/export?scope_kind=session&scope_id=s1&include_superseded=true');
  const expActive = buildExportUrl('global', undefined, false);
  assert.equal(expActive.ok, true);
  assert.equal(expActive.value, '/api/memory/export?scope_kind=global');

  const srchDefault = buildSearchUrl('session', 'sess-a', 'deploy target', 15);
  assert.equal(srchDefault.ok, true);
  assert.equal(
    srchDefault.value,
    '/api/memory/search?scope_kind=session&scope_id=sess-a&q=deploy+target&limit=15',
  );
  const srchGlobal = buildSearchUrl('session', 'sess-a', 'deploy', 5, true);
  assert.equal(srchGlobal.ok, true);
  assert.equal(
    srchGlobal.value,
    '/api/memory/search?scope_kind=session&scope_id=sess-a&q=deploy&limit=5&include_global=true',
  );
  assert.equal(buildSearchUrl('global', 'oops', 'deploy').ok, false);
  assert.equal(buildSearchUrl('global', '', '   ').ok, false);
  assert.equal(buildSearchUrl('global', '', 'x'.repeat(MAX_SEARCH_QUERY_BYTES + 1)).ok, false);
  assert.equal(buildSearchUrl('global', '', 'bad\nquery').ok, false);
  assert.equal(buildSearchUrl('global', '', 'deploy', 0).ok, false);
  assert.equal(buildSearchUrl('global', '', 'deploy', 51).ok, false);
});

test('buildSupersedePayload enforces exact fields and 64 KiB cap', () => {
  const ok = buildSupersedePayload({
    scopeKind: 'bot',
    scopeId: 'bot-1',
    oldId: 'old-123',
    content: 'New fact',
    title: 'Fact',
    category: 'note',
    provenance: 'inferred',
  });
  assert.equal(ok.ok, true);
  assert.deepEqual(ok.payload, {
    old_id: 'old-123',
    scope: { kind: 'bot', id: 'bot-1' },
    content: 'New fact',
    category: 'note',
    title: 'Fact',
    provenance: 'inferred',
  });

  const globalOk = buildSupersedePayload({
    scopeKind: 'global',
    oldId: 'old-1',
    content: 'Updated global',
  });
  assert.equal(globalOk.ok, true);
  assert.deepEqual(globalOk.payload.scope, { kind: 'global' });
  assert.equal('id' in globalOk.payload.scope, false);

  assert.equal(
    buildSupersedePayload({ scopeKind: 'global', oldId: '', content: 'x' }).ok,
    false,
  );
  assert.equal(
    buildSupersedePayload({ scopeKind: 'global', oldId: '1', content: '   ' }).ok,
    false,
  );
  assert.equal(
    buildSupersedePayload({
      scopeKind: 'global',
      oldId: '1',
      content: 'x',
      provenance: 'guessed',
    }).ok,
    false,
  );
  const tooBig = buildSupersedePayload({
    scopeKind: 'global',
    oldId: '1',
    content: 'x'.repeat(MAX_SUPERSEDE_BYTES),
  });
  assert.equal(tooBig.ok, false);
});

test('validateImportJson accepts bundle or array and enforces all guards', () => {
  const item = makeItem();
  const fromArray = validateImportJson(JSON.stringify([item]), 'bot', 'bot-alpha');
  assert.equal(fromArray.ok, true);
  assert.deepEqual(fromArray.payload.scope, { kind: 'bot', id: 'bot-alpha' });
  assert.equal(fromArray.payload.items.length, 1);

  const fromObj = validateImportJson(JSON.stringify({ items: [item] }), 'bot', 'bot-alpha');
  assert.equal(fromObj.ok, true);
  assert.equal(fromObj.payload.items.length, 1);

  // Empty rejected
  assert.equal(validateImportJson('[]', 'bot', 'bot-alpha').ok, false);
  // Invalid JSON rejected
  assert.equal(validateImportJson('{bad', 'bot', 'bot-alpha').ok, false);
  // > 500 items rejected
  const tooMany = Array.from({ length: MAX_IMPORT_ITEMS + 1 }, (_, i) => makeItem({ id: `m-${i}` }));
  assert.equal(validateImportJson(JSON.stringify(tooMany), 'bot', 'bot-alpha').ok, false);
  // > 1 MiB rejected
  assert.equal(validateImportJson(' '.repeat(MAX_IMPORT_BYTES + 1) + '[]', 'bot', 'bot-alpha').ok, false);
  // Superseded item rejected
  const supBy = validateImportJson(JSON.stringify([makeItem({ superseded_by: 'mem-2' })]), 'bot', 'bot-alpha');
  assert.equal(supBy.ok, false);
  assert.match(supBy.error, /superseded\/retired/i);
  const supAt = validateImportJson(JSON.stringify([makeItem({ superseded_at: 1700000001 })]), 'bot', 'bot-alpha');
  assert.equal(supAt.ok, false);
  assert.match(supAt.error, /superseded\/retired/i);
  // Cross-scope rejected
  assert.equal(validateImportJson(JSON.stringify([makeItem()]), 'bot', 'other-bot').ok, false);
  assert.equal(validateImportJson(JSON.stringify([makeItem()]), 'global').ok, false);
  // Unknown key rejected
  assert.equal(validateImportJson(JSON.stringify([makeItem({ extra: true })]), 'bot', 'bot-alpha').ok, false);
  // Bad content_sha256 rejected
  assert.equal(validateImportJson(JSON.stringify([makeItem({ content_sha256: 'abc' })]), 'bot', 'bot-alpha').ok, false);
  assert.equal(validateImportJson(JSON.stringify([makeItem({ content_sha256: '' })]), 'bot', 'bot-alpha').ok, false);
});

test('response parsers accept valid shapes and reject malformed payloads', () => {
  const item = makeItem();
  const item2 = makeItem({ id: 'mem-2', content: 'Use prod directly.', content_sha256: VALID_SHA_2 });

  // search
  const parsedSearch = parseSearchResponse({
    query: 'staging',
    scope: { kind: 'session', id: 'sess-a' },
    include_global: false,
    items: [{ item, score: 1.25, snippet: 'Use staging', prev_context: null, next_context: null }],
  });
  assert.equal(parsedSearch?.items.length, 1);
  assert.equal(parsedSearch?.include_global, false);
  assert.equal(parseSearchResponse({}), null);
  assert.equal(
    parseSearchResponse({ query: 'x', scope: { kind: 'global' }, include_global: 'no', items: [] }),
    null,
  );
  assert.equal(
    parseSearchResponse({ query: 'x', scope: { kind: 'global' }, include_global: false, items: [{}] }),
    null,
  );

  // as-of
  assert.deepEqual(
    parseAsOfResponse({
      scope: { kind: 'bot', id: 'bot-alpha' },
      as_of_unix: 1700000000,
      results: [{ item, score: 1.5, snippet: 'Use staging', prev_context: null, next_context: null }],
    })?.results.length,
    1,
  );
  assert.equal(parseAsOfResponse({}), null);
  assert.equal(parseAsOfResponse({ scope: { kind: 'global' }, as_of_unix: 1 }), null);
  assert.equal(parseAsOfResponse({ scope: { kind: 'global' }, as_of_unix: 1, results: [{}] }), null);

  // contradictions
  assert.equal(
    parseContradictionsResponse({
      scope: { kind: 'bot', id: 'bot-alpha' },
      contradictions: [{ title: 'deploy target', first: item, second: item2 }],
    })?.contradictions.length,
    1,
  );
  assert.equal(parseContradictionsResponse({ error: 'boom' }), null);
  assert.equal(parseContradictionsResponse({ scope: { kind: 'global' } }), null);
  assert.equal(parseContradictionsResponse({ scope: { kind: 'global' }, contradictions: [{}] }), null);

  // export
  assert.equal(
    parseExportResponse({
      scope: { kind: 'bot', id: 'bot-alpha' },
      include_superseded: false,
      count: 1,
      items: [item],
    })?.count,
    1,
  );
  assert.equal(parseExportResponse({ scope: { kind: 'global' }, items: [] }), null);
  assert.equal(parseExportResponse(null), null);

  // supersede
  assert.equal(
    parseSupersedeResponse({
      id: 'mem-2',
      content_sha256: VALID_SHA_2,
      old_id: 'mem-1',
      item: item2,
    })?.id,
    'mem-2',
  );
  assert.equal(parseSupersedeResponse({ id: 'mem-2' }), null);

  // import
  assert.equal(parseImportResponse({ scope: { kind: 'global' }, imported: 2 })?.imported, 2);
  assert.equal(parseImportResponse({ scope: { kind: 'global' }, imported: -1 }), null);
  assert.equal(parseImportResponse({}), null);
});

test('regression: normalized import size, unsafe integers, and numeric as-of inputs', () => {
  // PR1-M1: raw array slightly under 1 MiB whose normalized { scope, items } payload exceeds 1 MiB
  const baseItem = makeItem({ scope: { kind: 'global' }, content: '' });
  const overhead = JSON.stringify([baseItem]).length;
  const contentLen = MAX_IMPORT_BYTES - overhead - 10;
  const rawUnderCap = JSON.stringify([
    makeItem({ scope: { kind: 'global' }, content: 'x'.repeat(contentLen) }),
  ]);
  assert.ok(Buffer.byteLength(rawUnderCap, 'utf8') < MAX_IMPORT_BYTES);
  const expanded = validateImportJson(rawUnderCap, 'global');
  assert.equal(expanded.ok, false);
  assert.match(expanded.error, /Normalized import payload exceeds 1 MiB/);

  // PR1-L1: unsafe integers rejected by buildAsOfUrl and buildSupersedePayload
  assert.equal(buildAsOfUrl('global', '', 'q', 1e25).ok, false);
  assert.equal(
    buildSupersedePayload({ scopeKind: 'global', oldId: '1', content: 'ok', seq: 1e25 }).ok,
    false,
  );

  // PR1-L1: parseAsOfInput rejects negative, signed, fractional, zero, and unsafe numeric strings
  assert.equal(parseAsOfInput('1700000000'), 1700000000);
  assert.equal(parseAsOfInput('-5'), null);
  assert.equal(parseAsOfInput('+5'), null);
  assert.equal(parseAsOfInput('1.5'), null);
  assert.equal(parseAsOfInput('0'), null);
  assert.equal(parseAsOfInput('99999999999999999999'), null);
  assert.equal(parseAsOfInput('2026-01-01T00:00:00Z'), 1767225600);
});
