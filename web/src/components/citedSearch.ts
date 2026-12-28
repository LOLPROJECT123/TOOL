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
  return {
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

/**
 * Builds a strict `POST /api/search/cited` payload matching `#[serde(deny_unknown_fields)]`.
 * Never includes any endpoint field. Omits `max_results` when blank.
 */
export function buildCitedSearchPayload(
  query: string,
  channel: string,
  maxResults?: string | number | null,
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

  return { ok: true, payload };
}
