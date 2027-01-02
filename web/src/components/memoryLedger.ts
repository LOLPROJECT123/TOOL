// Strict types, scope/URL/payload builders, import validation, response parsers,
// and fetch helpers for the memory ledger API (#52).
// Pure erasable TypeScript so Node's built-in test runner can import this directly.

export const MAX_QUERY_LIMIT = 50;
export const DEFAULT_QUERY_LIMIT = 50;
export const MAX_SEARCH_QUERY_BYTES = 256;
export const MAX_IMPORT_ITEMS = 500;
export const MAX_IMPORT_BYTES = 1024 * 1024;
export const MAX_SUPERSEDE_BYTES = 64 * 1024;
export const MAX_SCOPE_ID_LEN = 128;
export const FETCH_TIMEOUT_MS = 30_000;

export const SCOPE_KINDS = ['global', 'bot', 'session'] as const;
export type ScopeKind = (typeof SCOPE_KINDS)[number];

export const PROVENANCE_VALUES = ['asserted', 'inferred'] as const;
export type MemoryProvenance = (typeof PROVENANCE_VALUES)[number];

export type ScopeDto =
  | { kind: 'global' }
  | { kind: 'bot'; id: string }
  | { kind: 'session'; id: string };

export interface MemoryItemDto {
  id: string;
  scope: ScopeDto;
  category: string;
  title: string;
  content: string;
  tags: string[];
  thread_id: string | null;
  seq: number | null;
  created_at: string;
  provenance: MemoryProvenance;
  content_sha256: string;
  superseded_by: string | null;
  superseded_at: number | null;
}

export interface ScoredMemoryDto {
  item: MemoryItemDto;
  score: number;
  snippet: string;
  prev_context: string | null;
  next_context: string | null;
}

export interface ContradictionPairDto {
  title: string;
  first: MemoryItemDto;
  second: MemoryItemDto;
}

export interface SearchResponse {
  query: string;
  scope: ScopeDto;
  include_global: boolean;
  items: ScoredMemoryDto[];
}

export interface AsOfResponse {
  scope: ScopeDto;
  as_of_unix: number;
  results: ScoredMemoryDto[];
}

export interface ContradictionsResponse {
  scope: ScopeDto;
  contradictions: ContradictionPairDto[];
}

export interface ExportResponse {
  scope: ScopeDto;
  include_superseded: boolean;
  count: number;
  items: MemoryItemDto[];
}

export interface SupersedeRequest {
  old_id: string;
  scope: ScopeDto;
  category?: string;
  title?: string;
  content: string;
  tags?: string[];
  thread_id?: string;
  seq?: number;
  provenance?: MemoryProvenance;
}

export interface SupersedeResponse {
  id: string;
  content_sha256: string;
  old_id: string;
  item: MemoryItemDto;
}

export interface ImportRequest {
  scope: ScopeDto;
  items: MemoryItemDto[];
}

export interface ImportResponse {
  scope: ScopeDto;
  imported: number;
}

export type Result<T> = { ok: true; value: T } | { ok: false; error: string };
export type PayloadResult<T> = { ok: true; payload: T } | { ok: false; error: string };

const SCOPE_ID_RE = /^[A-Za-z0-9_.:-]+$/;
const SHA256_HEX_RE = /^[0-9a-fA-F]{64}$/;
const KNOWN_SCOPE_KINDS = new Set<string>(SCOPE_KINDS);
const KNOWN_PROVENANCE = new Set<string>(PROVENANCE_VALUES);
const ALLOWED_ITEM_KEYS = new Set<string>([
  'id',
  'scope',
  'category',
  'title',
  'content',
  'tags',
  'thread_id',
  'seq',
  'created_at',
  'provenance',
  'content_sha256',
  'superseded_by',
  'superseded_at',
]);
const ALLOWED_SCOPE_KEYS = new Set<string>(['kind', 'id']);

const utf8Encoder = new TextEncoder();

function byteLengthUtf8(text: string): number {
  return utf8Encoder.encode(text).byteLength;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

export function isScopeKind(v: unknown): v is ScopeKind {
  return typeof v === 'string' && KNOWN_SCOPE_KINDS.has(v);
}

export function isMemoryProvenance(v: unknown): v is MemoryProvenance {
  return typeof v === 'string' && KNOWN_PROVENANCE.has(v);
}

function hasControlChar(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const code = s.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return true;
  }
  return false;
}

/**
 * Strict scope DTO builder matching `gateway/src/memory/routes.rs`.
 * - `'global'` returns `{ kind: 'global' }` with no `id`, and rejects non-empty `scopeId`.
 * - `'bot'` / `'session'` require a non-empty valid scope ID (1..=128 chars of `[A-Za-z0-9_.:-]`).
 */
export function buildScopeDto(kind: string, scopeId?: string | null): Result<ScopeDto> {
  if (!isScopeKind(kind)) {
    return { ok: false, error: 'Invalid scope kind; expected global, bot, or session.' };
  }
  const rawId = scopeId ?? '';
  if (typeof rawId !== 'string') {
    return { ok: false, error: 'Scope ID must be a string.' };
  }
  if (kind === 'global') {
    if (rawId.trim().length > 0) {
      return { ok: false, error: 'Global scope must not include a scope ID.' };
    }
    return { ok: true, value: { kind: 'global' } };
  }
  const trimmed = rawId.trim();
  if (!trimmed) {
    return { ok: false, error: `${kind} scope requires a scope ID.` };
  }
  if (hasControlChar(trimmed) || trimmed.length > MAX_SCOPE_ID_LEN || !SCOPE_ID_RE.test(trimmed)) {
    return {
      ok: false,
      error: `Invalid ${kind} scope ID (use 1-${MAX_SCOPE_ID_LEN} chars of letters, digits, _, -, ., or :).`,
    };
  }
  return { ok: true, value: { kind, id: trimmed } };
}

export function scopeLabel(scope: ScopeDto): string {
  return scope.kind === 'global' ? 'global' : `${scope.kind}:${scope.id}`;
}

export function scopesEqual(a: ScopeDto, b: ScopeDto): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === 'global' || b.kind === 'global') return true;
  return a.id === b.id;
}

function validateLimit(limit?: number | null): Result<number | undefined> {
  if (limit === undefined || limit === null) {
    return { ok: true, value: undefined };
  }
  if (typeof limit !== 'number' || !Number.isInteger(limit) || limit < 1 || limit > MAX_QUERY_LIMIT) {
    return { ok: false, error: `limit must be an integer between 1 and ${MAX_QUERY_LIMIT}.` };
  }
  return { ok: true, value: limit };
}

function appendScopeParams(params: URLSearchParams, scope: ScopeDto): void {
  params.set('scope_kind', scope.kind);
  if (scope.kind !== 'global') {
    params.set('scope_id', scope.id);
  }
}

/**
 * Parses an as-of timestamp from either a positive safe Unix integer string
 * (seconds) or a date/time string accepted by `Date.parse`.
 * Numeric strings that are negative, signed, fractional, zero, or unsafe
 * integers are rejected before calling `Date.parse`.
 */
export function parseAsOfInput(raw: string): number | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^[+-]?\d+(\.\d+)?$/.test(trimmed)) {
    if (!/^\d+$/.test(trimmed)) return null;
    const n = Number(trimmed);
    return Number.isSafeInteger(n) && n > 0 ? n : null;
  }
  const ms = Date.parse(trimmed);
  if (!Number.isFinite(ms)) return null;
  const unix = Math.floor(ms / 1000);
  return Number.isSafeInteger(unix) && unix > 0 ? unix : null;
}

export function buildSearchUrl(
  kind: string,
  scopeId: string | null | undefined,
  query: string,
  limit?: number | null,
  includeGlobal?: boolean,
): Result<string> {
  const scope = buildScopeDto(kind, scopeId);
  if (!scope.ok) return scope;
  const trimmedQuery = typeof query === 'string' ? query.trim() : '';
  if (!trimmedQuery) {
    return { ok: false, error: 'Search query must not be empty.' };
  }
  if (byteLengthUtf8(trimmedQuery) > MAX_SEARCH_QUERY_BYTES) {
    return {
      ok: false,
      error: `Search query must not exceed ${MAX_SEARCH_QUERY_BYTES} bytes.`,
    };
  }
  if (hasControlChar(trimmedQuery)) {
    return { ok: false, error: 'Search query contains disallowed control characters.' };
  }
  const lim = validateLimit(limit);
  if (!lim.ok) return lim;

  const params = new URLSearchParams();
  appendScopeParams(params, scope.value);
  params.set('q', trimmedQuery);
  if (lim.value !== undefined) {
    params.set('limit', String(lim.value));
  }
  if (includeGlobal === true) {
    params.set('include_global', 'true');
  }
  return { ok: true, value: `/api/memory/search?${params.toString()}` };
}

export function buildAsOfUrl(
  kind: string,
  scopeId: string | null | undefined,
  query: string,
  asOfUnix: number,
  limit?: number | null,
): Result<string> {
  const scope = buildScopeDto(kind, scopeId);
  if (!scope.ok) return scope;
  const trimmedQuery = typeof query === 'string' ? query.trim() : '';
  if (!trimmedQuery) {
    return { ok: false, error: 'Search query must not be empty.' };
  }
  if (typeof asOfUnix !== 'number' || !Number.isSafeInteger(asOfUnix) || asOfUnix <= 0) {
    return { ok: false, error: 'as_of_unix must be a positive safe integer.' };
  }
  const lim = validateLimit(limit);
  if (!lim.ok) return lim;

  const params = new URLSearchParams();
  appendScopeParams(params, scope.value);
  params.set('query', trimmedQuery);
  params.set('as_of_unix', String(asOfUnix));
  if (lim.value !== undefined) {
    params.set('limit', String(lim.value));
  }
  return { ok: true, value: `/api/memory/as-of?${params.toString()}` };
}

export function buildContradictionsUrl(
  kind: string,
  scopeId?: string | null,
  limit?: number | null,
  category?: string | null,
): Result<string> {
  const scope = buildScopeDto(kind, scopeId);
  if (!scope.ok) return scope;
  const lim = validateLimit(limit);
  if (!lim.ok) return lim;

  const params = new URLSearchParams();
  appendScopeParams(params, scope.value);
  const trimmedCategory = typeof category === 'string' ? category.trim() : '';
  if (trimmedCategory) {
    params.set('category', trimmedCategory);
  }
  if (lim.value !== undefined) {
    params.set('limit', String(lim.value));
  }
  return { ok: true, value: `/api/memory/contradictions?${params.toString()}` };
}

export function buildExportUrl(
  kind: string,
  scopeId?: string | null,
  includeSuperseded?: boolean,
): Result<string> {
  const scope = buildScopeDto(kind, scopeId);
  if (!scope.ok) return scope;

  const params = new URLSearchParams();
  appendScopeParams(params, scope.value);
  if (includeSuperseded) {
    params.set('include_superseded', 'true');
  }
  return { ok: true, value: `/api/memory/export?${params.toString()}` };
}

export interface BuildSupersedeInput {
  scopeKind: string;
  scopeId?: string | null;
  oldId: string;
  content: string;
  title?: string;
  category?: string;
  provenance?: string;
  tags?: string[];
  threadId?: string;
  seq?: number;
}

/**
 * Builds a strict `POST /api/memory/supersede` JSON body matching `SupersedeReq`
 * (`#[serde(deny_unknown_fields)]`). Validates UTF-8 size <= 64 KiB.
 */
export function buildSupersedePayload(input: BuildSupersedeInput): PayloadResult<SupersedeRequest> {
  const scope = buildScopeDto(input.scopeKind, input.scopeId);
  if (!scope.ok) return scope;

  const oldId = typeof input.oldId === 'string' ? input.oldId.trim() : '';
  if (!oldId) {
    return { ok: false, error: 'old_id must not be empty.' };
  }
  const content = typeof input.content === 'string' ? input.content : '';
  if (!content.trim()) {
    return { ok: false, error: 'Replacement content must not be empty.' };
  }

  const payload: SupersedeRequest = {
    old_id: oldId,
    scope: scope.value,
    content,
  };

  if (input.category !== undefined && input.category.trim() !== '') {
    payload.category = input.category.trim();
  }
  if (input.title !== undefined && input.title !== '') {
    payload.title = input.title;
  }
  if (input.provenance !== undefined && input.provenance !== '') {
    if (!isMemoryProvenance(input.provenance)) {
      return { ok: false, error: 'provenance must be "asserted" or "inferred".' };
    }
    payload.provenance = input.provenance;
  }
  if (input.tags !== undefined) {
    if (!Array.isArray(input.tags) || !input.tags.every((t) => typeof t === 'string')) {
      return { ok: false, error: 'tags must be an array of strings.' };
    }
    payload.tags = input.tags;
  }
  if (input.threadId !== undefined && input.threadId.trim() !== '') {
    const tid = input.threadId.trim();
    if (hasControlChar(tid) || tid.length > MAX_SCOPE_ID_LEN || !SCOPE_ID_RE.test(tid)) {
      return { ok: false, error: 'Invalid thread_id.' };
    }
    payload.thread_id = tid;
  }
  if (input.seq !== undefined) {
    if (typeof input.seq !== 'number' || !Number.isSafeInteger(input.seq)) {
      return { ok: false, error: 'seq must be a safe integer.' };
    }
    payload.seq = input.seq;
  }

  const encodedBytes = byteLengthUtf8(JSON.stringify(payload));
  if (encodedBytes > MAX_SUPERSEDE_BYTES) {
    return {
      ok: false,
      error: `Supersede payload exceeds ${MAX_SUPERSEDE_BYTES} bytes limit (${encodedBytes} bytes).`,
    };
  }

  return { ok: true, payload };
}

function parseScopeDto(raw: unknown): ScopeDto | null {
  if (!isRecord(raw)) return null;
  for (const key of Object.keys(raw)) {
    if (!ALLOWED_SCOPE_KEYS.has(key)) return null;
  }
  if (!isScopeKind(raw.kind)) return null;
  if (raw.kind === 'global') {
    if (raw.id !== undefined && raw.id !== null) {
      if (typeof raw.id !== 'string' || raw.id.length > 0) return null;
    }
    return { kind: 'global' };
  }
  if (typeof raw.id !== 'string' || !raw.id) return null;
  const built = buildScopeDto(raw.kind, raw.id);
  return built.ok ? built.value : null;
}

function parseMemoryItemDto(raw: unknown, rejectUnknownKeys: boolean): Result<MemoryItemDto> {
  if (!isRecord(raw)) {
    return { ok: false, error: 'Memory item must be an object.' };
  }
  if (rejectUnknownKeys) {
    for (const key of Object.keys(raw)) {
      if (!ALLOWED_ITEM_KEYS.has(key)) {
        return { ok: false, error: `Unexpected field "${key}" in memory item.` };
      }
    }
  }
  if (typeof raw.id !== 'string' || !raw.id.trim()) {
    return { ok: false, error: 'Item id must be a non-empty string.' };
  }
  const scope = parseScopeDto(raw.scope);
  if (!scope) {
    return { ok: false, error: 'Item scope is missing or invalid.' };
  }
  if (typeof raw.category !== 'string') {
    return { ok: false, error: 'Item category must be a string.' };
  }
  if (typeof raw.title !== 'string') {
    return { ok: false, error: 'Item title must be a string.' };
  }
  if (typeof raw.content !== 'string') {
    return { ok: false, error: 'Item content must be a string.' };
  }
  if (!Array.isArray(raw.tags) || !raw.tags.every((t) => typeof t === 'string')) {
    return { ok: false, error: 'Item tags must be an array of strings.' };
  }
  if (raw.thread_id !== undefined && raw.thread_id !== null && typeof raw.thread_id !== 'string') {
    return { ok: false, error: 'Item thread_id must be a string or null.' };
  }
  if (
    raw.seq !== undefined &&
    raw.seq !== null &&
    (typeof raw.seq !== 'number' || !Number.isInteger(raw.seq))
  ) {
    return { ok: false, error: 'Item seq must be an integer or null.' };
  }
  if (typeof raw.created_at !== 'string' || !raw.created_at.trim()) {
    return { ok: false, error: 'Item created_at must be a non-empty string.' };
  }
  const provenance = raw.provenance === undefined ? 'asserted' : raw.provenance;
  if (!isMemoryProvenance(provenance)) {
    return { ok: false, error: 'Item provenance must be "asserted" or "inferred".' };
  }
  const contentSha256 = raw.content_sha256 === undefined ? '' : raw.content_sha256;
  if (typeof contentSha256 !== 'string') {
    return { ok: false, error: 'Item content_sha256 must be a string.' };
  }
  if (
    raw.superseded_by !== undefined &&
    raw.superseded_by !== null &&
    typeof raw.superseded_by !== 'string'
  ) {
    return { ok: false, error: 'Item superseded_by must be a string or null.' };
  }
  if (
    raw.superseded_at !== undefined &&
    raw.superseded_at !== null &&
    (typeof raw.superseded_at !== 'number' || !Number.isInteger(raw.superseded_at))
  ) {
    return { ok: false, error: 'Item superseded_at must be an integer or null.' };
  }

  return {
    ok: true,
    value: {
      id: raw.id,
      scope,
      category: raw.category,
      title: raw.title,
      content: raw.content,
      tags: [...raw.tags],
      thread_id: raw.thread_id === undefined ? null : raw.thread_id,
      seq: raw.seq === undefined ? null : raw.seq,
      created_at: raw.created_at,
      provenance,
      content_sha256: contentSha256,
      superseded_by: raw.superseded_by === undefined ? null : raw.superseded_by,
      superseded_at: raw.superseded_at === undefined ? null : raw.superseded_at,
    },
  };
}

/**
 * Validates raw JSON text before `POST /api/memory/import`.
 * Accepts either `{ items: [...] }` or a raw `[...]` array.
 */
export function validateImportJson(
  rawText: string,
  targetKind: string,
  targetScopeId?: string | null,
): PayloadResult<ImportRequest> {
  const scopeRes = buildScopeDto(targetKind, targetScopeId);
  if (!scopeRes.ok) return scopeRes;
  const targetScope = scopeRes.value;

  if (typeof rawText !== 'string' || !rawText.trim()) {
    return { ok: false, error: 'Import JSON must not be empty.' };
  }
  const rawBytes = byteLengthUtf8(rawText);
  if (rawBytes > 2 * MAX_IMPORT_BYTES) {
    return {
      ok: false,
      error: `Import input exceeds maximum allowed size (${rawBytes} bytes).`,
    };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(rawText);
  } catch (e) {
    return {
      ok: false,
      error: `Invalid JSON: ${e instanceof Error ? e.message : String(e)}`,
    };
  }

  let rawItems: unknown[];
  if (Array.isArray(parsed)) {
    rawItems = parsed;
  } else if (isRecord(parsed) && Array.isArray(parsed.items)) {
    rawItems = parsed.items;
  } else {
    return { ok: false, error: 'Expected a JSON array of items or an object with an "items" array.' };
  }

  if (rawItems.length === 0) {
    return { ok: false, error: 'Import contains no items (expected 1 to 500 items).' };
  }
  if (rawItems.length > MAX_IMPORT_ITEMS) {
    return {
      ok: false,
      error: `Import exceeds maximum of ${MAX_IMPORT_ITEMS} items (got ${rawItems.length}).`,
    };
  }

  const items: MemoryItemDto[] = [];
  for (let i = 0; i < rawItems.length; i++) {
    const itemRes = parseMemoryItemDto(rawItems[i], true);
    if (!itemRes.ok) {
      return { ok: false, error: `Item ${i}: ${itemRes.error}` };
    }
    const item = itemRes.value;
    if (!scopesEqual(item.scope, targetScope)) {
      return {
        ok: false,
        error: `Item ${i} scope (${scopeLabel(item.scope)}) does not match target scope (${scopeLabel(targetScope)}).`,
      };
    }
    if (item.superseded_by !== null || item.superseded_at !== null) {
      return {
        ok: false,
        error: `Item ${i} is superseded/retired and cannot be imported as an active memory.`,
      };
    }
    if (!SHA256_HEX_RE.test(item.content_sha256)) {
      return {
        ok: false,
        error: `Item ${i} content_sha256 must be a 64-character hex SHA-256 digest.`,
      };
    }
    items.push(item);
  }

  const payload: ImportRequest = {
    scope: targetScope,
    items,
  };
  const payloadBytes = byteLengthUtf8(JSON.stringify(payload));
  if (payloadBytes > MAX_IMPORT_BYTES) {
    return {
      ok: false,
      error: `Normalized import payload exceeds 1 MiB limit (${payloadBytes} bytes).`,
    };
  }

  return {
    ok: true,
    payload,
  };
}

function parseScoredMemoryDto(raw: unknown): ScoredMemoryDto | null {
  if (!isRecord(raw)) return null;
  const itemRes = parseMemoryItemDto(raw.item, false);
  if (!itemRes.ok) return null;
  if (typeof raw.score !== 'number' || !Number.isFinite(raw.score)) return null;
  if (typeof raw.snippet !== 'string') return null;
  if (raw.prev_context !== null && raw.prev_context !== undefined && typeof raw.prev_context !== 'string') {
    return null;
  }
  if (raw.next_context !== null && raw.next_context !== undefined && typeof raw.next_context !== 'string') {
    return null;
  }
  return {
    item: itemRes.value,
    score: raw.score,
    snippet: raw.snippet,
    prev_context: raw.prev_context ?? null,
    next_context: raw.next_context ?? null,
  };
}

function parseContradictionPairDto(raw: unknown): ContradictionPairDto | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.title !== 'string') return null;
  const firstRes = parseMemoryItemDto(raw.first, false);
  const secondRes = parseMemoryItemDto(raw.second, false);
  if (!firstRes.ok || !secondRes.ok) return null;
  return {
    title: raw.title,
    first: firstRes.value,
    second: secondRes.value,
  };
}

export function parseSearchResponse(raw: unknown): SearchResponse | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.query !== 'string') return null;
  const scope = parseScopeDto(raw.scope);
  if (!scope) return null;
  if (typeof raw.include_global !== 'boolean') return null;
  if (!Array.isArray(raw.items)) return null;
  const items: ScoredMemoryDto[] = [];
  for (const entry of raw.items) {
    const parsed = parseScoredMemoryDto(entry);
    if (!parsed) return null;
    items.push(parsed);
  }
  return {
    query: raw.query,
    scope,
    include_global: raw.include_global,
    items,
  };
}

export function parseAsOfResponse(raw: unknown): AsOfResponse | null {
  if (!isRecord(raw)) return null;
  const scope = parseScopeDto(raw.scope);
  if (!scope) return null;
  if (typeof raw.as_of_unix !== 'number' || !Number.isInteger(raw.as_of_unix)) return null;
  if (!Array.isArray(raw.results)) return null;
  const results: ScoredMemoryDto[] = [];
  for (const entry of raw.results) {
    const parsed = parseScoredMemoryDto(entry);
    if (!parsed) return null;
    results.push(parsed);
  }
  return {
    scope,
    as_of_unix: raw.as_of_unix,
    results,
  };
}

export function parseContradictionsResponse(raw: unknown): ContradictionsResponse | null {
  if (!isRecord(raw)) return null;
  const scope = parseScopeDto(raw.scope);
  if (!scope) return null;
  if (!Array.isArray(raw.contradictions)) return null;
  const contradictions: ContradictionPairDto[] = [];
  for (const entry of raw.contradictions) {
    const parsed = parseContradictionPairDto(entry);
    if (!parsed) return null;
    contradictions.push(parsed);
  }
  return {
    scope,
    contradictions,
  };
}

export function parseExportResponse(raw: unknown): ExportResponse | null {
  if (!isRecord(raw)) return null;
  const scope = parseScopeDto(raw.scope);
  if (!scope) return null;
  if (typeof raw.include_superseded !== 'boolean') return null;
  if (typeof raw.count !== 'number' || !Number.isInteger(raw.count) || raw.count < 0) return null;
  if (!Array.isArray(raw.items)) return null;
  const items: MemoryItemDto[] = [];
  for (const entry of raw.items) {
    const parsed = parseMemoryItemDto(entry, false);
    if (!parsed.ok) return null;
    items.push(parsed.value);
  }
  return {
    scope,
    include_superseded: raw.include_superseded,
    count: raw.count,
    items,
  };
}

export function parseSupersedeResponse(raw: unknown): SupersedeResponse | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.id !== 'string' || !raw.id) return null;
  if (typeof raw.content_sha256 !== 'string') return null;
  if (typeof raw.old_id !== 'string' || !raw.old_id) return null;
  const itemRes = parseMemoryItemDto(raw.item, false);
  if (!itemRes.ok) return null;
  return {
    id: raw.id,
    content_sha256: raw.content_sha256,
    old_id: raw.old_id,
    item: itemRes.value,
  };
}

export function parseImportResponse(raw: unknown): ImportResponse | null {
  if (!isRecord(raw)) return null;
  const scope = parseScopeDto(raw.scope);
  if (!scope) return null;
  if (typeof raw.imported !== 'number' || !Number.isInteger(raw.imported) || raw.imported < 0) {
    return null;
  }
  return {
    scope,
    imported: raw.imported,
  };
}

export async function readErrorMessage(res: Response): Promise<string> {
  try {
    const data: unknown = await res.json();
    if (isRecord(data) && typeof data.error === 'string' && data.error.trim()) {
      return data.error;
    }
  } catch {
    /* non-JSON body */
  }
  return `Request failed (HTTP ${res.status}).`;
}

function makeTimeoutSignal(external?: AbortSignal): AbortSignal {
  const timeout = AbortSignal.timeout(FETCH_TIMEOUT_MS);
  if (!external) return timeout;
  if (typeof AbortSignal.any === 'function') {
    return AbortSignal.any([external, timeout]);
  }
  return external;
}

async function fetchParsed<T>(
  url: string,
  init: RequestInit,
  parser: (raw: unknown) => T | null,
  badShapeMessage: string,
): Promise<Result<T>> {
  let res: Response;
  try {
    res = await fetch(url, init);
  } catch (e) {
    if (e instanceof Error && e.name === 'TimeoutError') {
      return { ok: false, error: 'Request timed out after 30 seconds.' };
    }
    if (e instanceof Error && e.name === 'AbortError') {
      return { ok: false, error: 'Request was cancelled.' };
    }
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
  if (!res.ok) {
    return { ok: false, error: await readErrorMessage(res) };
  }
  let body: unknown;
  try {
    body = await res.json();
  } catch {
    return { ok: false, error: 'Server returned invalid JSON.' };
  }
  const parsed = parser(body);
  if (parsed === null) {
    return { ok: false, error: badShapeMessage };
  }
  return { ok: true, value: parsed };
}

export function fetchSearch(url: string, signal?: AbortSignal): Promise<Result<SearchResponse>> {
  return fetchParsed(
    url,
    { signal: makeTimeoutSignal(signal) },
    parseSearchResponse,
    'Server returned an unexpected search response.',
  );
}

export function fetchContradictions(
  url: string,
  signal?: AbortSignal,
): Promise<Result<ContradictionsResponse>> {
  return fetchParsed(
    url,
    { signal: makeTimeoutSignal(signal) },
    parseContradictionsResponse,
    'Server returned an unexpected contradictions response.',
  );
}

export function fetchAsOf(url: string, signal?: AbortSignal): Promise<Result<AsOfResponse>> {
  return fetchParsed(
    url,
    { signal: makeTimeoutSignal(signal) },
    parseAsOfResponse,
    'Server returned an unexpected as-of recall response.',
  );
}

export function fetchExport(url: string, signal?: AbortSignal): Promise<Result<ExportResponse>> {
  return fetchParsed(
    url,
    { signal: makeTimeoutSignal(signal) },
    parseExportResponse,
    'Server returned an unexpected export response.',
  );
}

export function postSupersede(
  payload: SupersedeRequest,
  signal?: AbortSignal,
): Promise<Result<SupersedeResponse>> {
  return fetchParsed(
    '/api/memory/supersede',
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal: makeTimeoutSignal(signal),
    },
    parseSupersedeResponse,
    'Server returned an unexpected supersede response.',
  );
}

export function postImport(
  payload: ImportRequest,
  signal?: AbortSignal,
): Promise<Result<ImportResponse>> {
  return fetchParsed(
    '/api/memory/import',
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal: makeTimeoutSignal(signal),
    },
    parseImportResponse,
    'Server returned an unexpected import response.',
  );
}
