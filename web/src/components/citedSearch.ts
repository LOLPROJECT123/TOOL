// Strict types, response parsers, and request payload builder for cited search
// (GET /api/search/channels and POST /api/search/cited). Pure helpers with
// erasable TypeScript so Node's built-in test runner can import this directly.

export const SEARCH_CHANNELS = [
  'local_workspace',
  'local_searxng_loopback',
  'rust_xng_sidecar',
  'web_research_mcp',
] as const;

export type SearchChannel = (typeof SEARCH_CHANNELS)[number];

/** What the gateway's workspace search leaves out, said where nothing matched. */
export const NOT_SEARCHED =
  'Not searched: files over 512 KB, any beyond the first 500, .env, key and password files, the .git, target, node_modules, dist and .harness-worktrees folders, links, files that aren’t text, and folders or files that could not be opened.';

export function noMatches(query: string, channel: SearchChannel): string {
  return channel === 'local_workspace'
    ? `No matches for “${query}” in the files searched. ${NOT_SEARCHED}`
    : `No matches for “${query}” came back.`;
}

export const MIN_MAX_RESULTS = 1;
export const MAX_MAX_RESULTS = 50;
export const MAX_PATH_PREFIX_BYTES = 256;

const UTF8 = new TextEncoder();

export interface SearchChannelInfo {
  name: string;
  channel: SearchChannel;
  allowed_in_local_only: boolean;
  allowed_now: boolean;
  implemented: boolean;
  description: string;
}

export interface SearchChannelsEnvelope {
  local_only: boolean;
  search_channels: SearchChannelInfo[];
}

export interface CitedSearchRequest {
  query: string;
  channel: SearchChannel;
  max_results?: number;
  path_prefix?: string;
}

export interface CitedSearchHit {
  citation_id: string;
  source: string;
  line_number: number;
  snippet: string;
  score: number;
}

export interface CitedSearchResponse {
  query: string;
  channel_used: SearchChannel;
  hits: CitedSearchHit[];
  elapsed_ms: number;
  metric_source: string;
  files_searched?: number;
  skipped_files?: number;
  file_cap_reached?: boolean;
  unlisted_folders?: number;
}

/**
 * How much of the workspace a search covered: the counts, and why it stopped
 * short of all of it. Used by the desktop and the phone.
 */
export function coverage(found: CitedSearchResponse): { counts: string; partial: string[] } {
  const { files_searched: searched, skipped_files: skipped, unlisted_folders: unlisted, file_cap_reached: capped } = found;
  // The skipped count is the whole of them only if every folder was listed to its end.
  const complete = !capped && unlisted === 0;
  const counts: string[] = [];
  if (searched !== undefined) counts.push(`${searched} file${searched === 1 ? '' : 's'} searched`);
  if (skipped !== undefined && (complete || skipped > 0)) counts.push(`${complete ? '' : 'at least '}${skipped} skipped`);
  const partial: string[] = [];
  if (capped) partial.push('File cap reached (500 files max)');
  if (unlisted) {
    partial.push(`${unlisted} folder${unlisted === 1 ? '' : 's'} could not be listed in full, so some files may not have been searched`);
  }
  return { counts: counts.join(' · '), partial };
}

export function formatCitation(hit: CitedSearchHit): string {
  return hit.line_number > 0
    ? `${hit.citation_id} ${hit.source}:${hit.line_number} — ${hit.snippet}`
    : `${hit.citation_id} ${hit.source} — ${hit.snippet}`;
}

export type BuildCitedSearchResult =
  | { ok: true; payload: CitedSearchRequest }
  | { ok: false; error: string };

const KNOWN_CHANNELS = new Set<string>(SEARCH_CHANNELS);

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

export function isSearchChannel(v: unknown): v is SearchChannel {
  return typeof v === 'string' && KNOWN_CHANNELS.has(v);
}

function isSearchChannelInfo(v: unknown): v is SearchChannelInfo {
  if (!isRecord(v)) return false;
  return (
    typeof v.name === 'string' &&
    isSearchChannel(v.channel) &&
    typeof v.allowed_in_local_only === 'boolean' &&
    typeof v.allowed_now === 'boolean' &&
    typeof v.implemented === 'boolean' &&
    typeof v.description === 'string'
  );
}

function isCitedSearchHit(v: unknown): v is CitedSearchHit {
  if (!isRecord(v)) return false;
  return (
    typeof v.citation_id === 'string' &&
    typeof v.source === 'string' &&
    typeof v.line_number === 'number' &&
    Number.isInteger(v.line_number) &&
    v.line_number >= 0 &&
    typeof v.snippet === 'string' &&
    typeof v.score === 'number' &&
    Number.isFinite(v.score) &&
    v.score >= 0
  );
}

/**
 * Strictly parses the `GET /api/search/channels` JSON envelope.
 * Returns `null` when malformed so failed/unreadable reads are never shown as empty.
 */
export function parseSearchChannels(raw: unknown): SearchChannelInfo[] | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.local_only !== 'boolean') return null;
  if (!Array.isArray(raw.search_channels)) return null;
  if (!raw.search_channels.every(isSearchChannelInfo)) return null;
  return raw.search_channels.map((ch) => ({
    name: ch.name,
    channel: ch.channel,
    allowed_in_local_only: ch.allowed_in_local_only,
    allowed_now: ch.allowed_now,
    implemented: ch.implemented,
    description: ch.description,
  }));
}

/**
 * Strictly parses the `GET /api/search/channels` envelope including `local_only`.
 */
export function parseSearchChannelsEnvelope(raw: unknown): SearchChannelsEnvelope | null {
  const search_channels = parseSearchChannels(raw);
  if (!search_channels || !isRecord(raw) || typeof raw.local_only !== 'boolean') {
    return null;
  }
  return {
    local_only: raw.local_only,
    search_channels,
  };
}

function isNonNegativeInt(v: unknown): v is number {
  return typeof v === 'number' && Number.isInteger(v) && v >= 0;
}

/**
 * Strictly parses the `POST /api/search/cited` JSON response.
 * Returns `null` when malformed so unreadable replies are never fabricated.
 */
export function parseSearchResponse(raw: unknown): CitedSearchResponse | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.query !== 'string') return null;
  if (!isSearchChannel(raw.channel_used)) return null;
  if (!Array.isArray(raw.hits) || !raw.hits.every(isCitedSearchHit)) return null;
  if (typeof raw.elapsed_ms !== 'number' || !Number.isFinite(raw.elapsed_ms) || raw.elapsed_ms < 0) {
    return null;
  }
  if (typeof raw.metric_source !== 'string') return null;
  if (raw.files_searched !== undefined && !isNonNegativeInt(raw.files_searched)) return null;
  if (raw.skipped_files !== undefined && !isNonNegativeInt(raw.skipped_files)) return null;
  if (raw.file_cap_reached !== undefined && typeof raw.file_cap_reached !== 'boolean') return null;
  if (raw.unlisted_folders !== undefined && !isNonNegativeInt(raw.unlisted_folders)) return null;

  const parsed: CitedSearchResponse = {
    query: raw.query,
    channel_used: raw.channel_used,
    hits: raw.hits.map((h) => ({
      citation_id: h.citation_id,
      source: h.source,
      line_number: h.line_number,
      snippet: h.snippet,
      score: h.score,
    })),
    elapsed_ms: raw.elapsed_ms,
    metric_source: raw.metric_source,
  };
  if (raw.files_searched !== undefined) parsed.files_searched = raw.files_searched;
  if (raw.skipped_files !== undefined) parsed.skipped_files = raw.skipped_files;
  if (raw.file_cap_reached !== undefined) parsed.file_cap_reached = raw.file_cap_reached;
  if (raw.unlisted_folders !== undefined) parsed.unlisted_folders = raw.unlisted_folders;
  return parsed;
}

function parseStrictInt(raw: string | number): number | null {
  if (typeof raw === 'number') {
    return Number.isInteger(raw) ? raw : null;
  }
  const s = raw.trim();
  if (!/^-?\d+$/.test(s)) return null;
  const n = Number(s);
  return Number.isSafeInteger(n) ? n : null;
}

function isBlank(v: string | number | null | undefined): boolean {
  return v === undefined || v === null || (typeof v === 'string' && v.trim() === '');
}

function validatePathPrefix(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: 'Subfolder prefix must not be empty.' };
  }
  if (UTF8.encode(trimmed).length > MAX_PATH_PREFIX_BYTES) {
    return { ok: false, error: `Subfolder prefix must be at most ${MAX_PATH_PREFIX_BYTES} bytes.` };
  }
  for (let i = 0; i < trimmed.length; i++) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return { ok: false, error: 'Subfolder prefix must not contain control characters.' };
    }
  }
  if (trimmed.includes('\\') || trimmed.includes(':')) {
    return { ok: false, error: "Subfolder prefix must use forward slashes and must not contain ':'." };
  }
  if (trimmed.startsWith('/') || trimmed.endsWith('/')) {
    return { ok: false, error: "Subfolder prefix must not start or end with '/'." };
  }
  for (const segment of trimmed.split('/')) {
    if (segment === '' || segment === '.' || segment === '..') {
      return { ok: false, error: "Subfolder prefix must not contain empty, '.', or '..' segments." };
    }
  }
  return { ok: true, value: trimmed };
}

/**
 * Builds a strict `POST /api/search/cited` payload matching `#[serde(deny_unknown_fields)]`.
 * Never includes any endpoint field. Omits `max_results` and `path_prefix` when blank.
 */
export function buildCitedSearchPayload(
  query: string,
  channel: string,
  maxResults?: string | number | null,
  pathPrefix?: string | null,
): BuildCitedSearchResult {
  if (typeof query !== 'string') {
    return { ok: false, error: 'Search query must not be empty.' };
  }
  const trimmedQuery = query.trim();
  if (!trimmedQuery) {
    return { ok: false, error: 'Search query must not be empty.' };
  }
  if (!isSearchChannel(channel)) {
    return { ok: false, error: `Unknown search channel: ${String(channel)}.` };
  }

  const payload: CitedSearchRequest = {
    query: trimmedQuery,
    channel,
  };

  if (!isBlank(maxResults)) {
    const parsed = parseStrictInt(maxResults as string | number);
    if (parsed === null || parsed < MIN_MAX_RESULTS || parsed > MAX_MAX_RESULTS) {
      return {
        ok: false,
        error: `Max results must be a whole number between ${MIN_MAX_RESULTS} and ${MAX_MAX_RESULTS}.`,
      };
    }
    payload.max_results = parsed;
  }

  if (!isBlank(pathPrefix)) {
    if (channel !== 'local_workspace') {
      return {
        ok: false,
        error: 'Subfolder prefix is only supported for Local Workspace (files).',
      };
    }
    const validated = validatePathPrefix(String(pathPrefix));
    if (!validated.ok) return validated;
    payload.path_prefix = validated.value;
  }

  return { ok: true, payload };
}
