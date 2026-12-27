import { useEffect, useRef, useState, type FormEvent } from 'react';
import {
  MAX_MAX_RESULTS,
  MIN_MAX_RESULTS,
  buildCitedSearchPayload,
  parseSearchChannelsEnvelope,
  parseSearchResponse,
  type CitedSearchResponse,
  type SearchChannel,
  type SearchChannelInfo,
} from './citedSearch';

const REQUEST_TIMEOUT_MS = 30000;

const CHANNEL_LABELS: Record<SearchChannel, string> = {
  local_workspace: 'Local Workspace (files)',
  local_searxng_loopback: 'Local SearXNG (loopback)',
  rust_xng_sidecar: 'RustXNG Sidecar (loopback)',
  web_research_mcp: 'Web Research MCP (not implemented)',
};

function readErrorMessage(raw: unknown, fallback: string): string {
  if (typeof raw === 'object' && raw !== null && 'error' in raw) {
    const err = (raw as { error?: unknown }).error;
    if (typeof err === 'string' && err.trim().length > 0) {
      return err.trim();
    }
  }
  return fallback;
}

/**
 * Cited local search panel wired to `GET /api/search/channels` and
 * `POST /api/search/cited`. Never supplies an endpoint override from the client
 * and never renders malformed or failed channel reads as empty.
 */
export function CitedSearchPanel() {
  const mountedRef = useRef(true);
  const busyRef = useRef(false);

  const [channels, setChannels] = useState<SearchChannelInfo[] | null>(null);
  const [localOnly, setLocalOnly] = useState<boolean | null>(null);
  const [channelsLoading, setChannelsLoading] = useState(true);
  const [channelsError, setChannelsError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  const [query, setQuery] = useState('');
  const [channel, setChannel] = useState<SearchChannel>('local_workspace');
  const [maxResults, setMaxResults] = useState('');
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [result, setResult] = useState<CitedSearchResponse | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    let gone = false;
    const read = async () => {
      try {
        const res = await fetch('/api/search/channels', {
          signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        });
        const data: unknown = await res.json().catch(() => null);
        if (gone || !mountedRef.current) return;
        if (!res.ok) {
          setChannels(null);
          setLocalOnly(null);
          setChannelsError(
            readErrorMessage(data, `Could not load search channels (HTTP ${res.status}).`),
          );
          return;
        }
        const parsed = parseSearchChannelsEnvelope(data);
        if (!parsed) {
          setChannels(null);
          setLocalOnly(null);
          setChannelsError('Search channels response could not be read.');
          return;
        }
        setLocalOnly(parsed.local_only);
        setChannels(parsed.search_channels);
        setChannelsError(null);
      } catch {
        if (gone || !mountedRef.current) return;
        setChannels(null);
        setLocalOnly(null);
        setChannelsError('Could not reach TOOL to load search channels.');
      } finally {
        if (!gone && mountedRef.current) {
          setChannelsLoading(false);
        }
      }
    };
    void read();
    return () => {
      gone = true;
    };
  }, [reload]);

  const refreshChannels = () => {
    setChannelsLoading(true);
    setChannelsError(null);
    setReload((n) => n + 1);
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (busyRef.current) return;

    const built = buildCitedSearchPayload(query, channel, maxResults);
    if (!built.ok) {
      setSearchError(built.error);
      setResult(null);
      return;
    }

    busyRef.current = true;
    setSearching(true);
    setSearchError(null);
    setResult(null);

    try {
      const res = await fetch('/api/search/cited', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
      const data: unknown = await res.json().catch(() => null);
      if (!mountedRef.current) return;
      if (!res.ok) {
        setSearchError(
          readErrorMessage(data, `Cited search failed (HTTP ${res.status}).`),
        );
        return;
      }
      const parsed = parseSearchResponse(data);
      if (!parsed) {
        setSearchError('Cited search response could not be read.');
        return;
      }
      setResult(parsed);
    } catch {
      if (!mountedRef.current) return;
      setSearchError('Could not reach TOOL to run cited search.');
    } finally {
      busyRef.current = false;
      if (mountedRef.current) {
        setSearching(false);
      }
    }
  };

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h2 className="card-title">Cited Search Channels</h2>
        <div className="control-group">
          {localOnly !== null && (
            <span className={`badge ${localOnly ? 'local' : 'warn'}`}>
              {localOnly ? 'Local Only: ON' : 'Local Only: OFF'}
            </span>
          )}
          <button
            type="button"
            className="btn sm"
            onClick={refreshChannels}
            disabled={channelsLoading}
          >
            {channelsLoading ? 'Refreshing…' : 'Refresh'}
          </button>
        </div>
      </div>

      <p className="muted-sm" style={{ marginTop: 0 }}>
        Search workspace files with [N] line citations or query a server-configured loopback
        meta-search engine. Non-local channels are blocked in Local Only mode, and
        WebResearchMcp is not yet implemented.
      </p>

      {channelsLoading && channels === null && (
        <p role="status" aria-live="polite" className="muted-sm">
          Loading search channels…
        </p>
      )}

      {channelsError && (
        <div
          className="badge warn"
          role="alert"
          style={{ marginBottom: 12, whiteSpace: 'normal', display: 'inline-block' }}
        >
          {channelsError}
        </div>
      )}

      {channels && (
        <div style={{ display: 'grid', gap: 8, marginBottom: 14 }}>
          {channels.map((ch) => (
            <div
              key={ch.channel}
              style={{
                padding: '8px 12px',
                border: '1px solid var(--border)',
                borderRadius: 8,
                background: 'var(--bg-surface-subtle)',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  flexWrap: 'wrap',
                  alignItems: 'center',
                  gap: 6,
                  marginBottom: 4,
                }}
              >
                <strong style={{ fontSize: 13 }}>{ch.name}</strong>
                <span className="mono" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                  {ch.channel}
                </span>
                <span className={`badge ${ch.allowed_in_local_only ? 'local' : 'warn'}`}>
                  {ch.allowed_in_local_only ? 'Local Only: allowed' : 'Local Only: blocked'}
                </span>
                <span className={`badge ${ch.allowed_now ? 'local' : 'warn'}`}>
                  {ch.allowed_now ? 'Allowed now' : 'Blocked now'}
                </span>
                <span className={`badge ${ch.implemented ? 'local' : 'warn'}`}>
                  {ch.implemented ? 'Implemented' : 'Not implemented'}
                </span>
              </div>
              <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                {ch.description}
              </div>
            </div>
          ))}
        </div>
      )}

      <form onSubmit={(e) => void handleSubmit(e)}>
        <div className="input-row" style={{ marginBottom: 10 }}>
          <input
            className="text-input"
            aria-label="Cited search query"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search workspace files or loopback index…"
          />
          <select
            className="select-pill"
            aria-label="Search channel"
            value={channel}
            onChange={(e) => setChannel(e.target.value as SearchChannel)}
          >
            {channels
              ? channels.map((ch) => (
                  <option key={ch.channel} value={ch.channel}>
                    {CHANNEL_LABELS[ch.channel] ?? ch.name}
                    {!ch.implemented ? ' (unavailable)' : !ch.allowed_now ? ' (blocked)' : ''}
                  </option>
                ))
              : (Object.keys(CHANNEL_LABELS) as SearchChannel[]).map((ch) => (
                  <option key={ch} value={ch}>
                    {CHANNEL_LABELS[ch]}
                  </option>
                ))}
          </select>
          <input
            className="text-input"
            style={{ maxWidth: 140 }}
            type="text"
            inputMode="numeric"
            aria-label="Max results"
            value={maxResults}
            onChange={(e) => setMaxResults(e.target.value)}
            placeholder={`Max (${MIN_MAX_RESULTS}–${MAX_MAX_RESULTS})`}
          />
          <button type="submit" className="btn primary" disabled={searching}>
            {searching ? 'Searching…' : 'Search'}
          </button>
        </div>
      </form>

      {searchError && (
        <div
          className="badge warn"
          role="alert"
          style={{ marginBottom: 12, whiteSpace: 'normal', display: 'inline-block' }}
        >
          {searchError}
        </div>
      )}

      {result && (
        <div style={{ borderTop: '1px solid var(--border)', paddingTop: 12 }}>
          <div
            className="control-group"
            style={{ marginBottom: 10, justifyContent: 'space-between', flexWrap: 'wrap' }}
          >
            <span className="mono" style={{ fontSize: 12.5 }}>
              {result.hits.length} hit{result.hits.length === 1 ? '' : 's'} on{' '}
              {result.channel_used}
            </span>
            <span className="mono" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {result.elapsed_ms} ms ({result.metric_source})
            </span>
          </div>

          {result.hits.length === 0 ? (
            <p className="muted-sm" style={{ margin: 0 }}>
              No matches found for &ldquo;{result.query}&rdquo;.
            </p>
          ) : (
            <div style={{ display: 'grid', gap: 8 }}>
              {result.hits.map((hit, idx) => (
                <div
                  key={`${hit.citation_id}-${hit.source}-${hit.line_number}-${idx}`}
                  style={{
                    padding: '8px 12px',
                    border: '1px solid var(--border)',
                    borderRadius: 8,
                    background: 'var(--bg-surface-subtle)',
                  }}
                >
                  <div
                    style={{
                      display: 'flex',
                      flexWrap: 'wrap',
                      gap: 8,
                      alignItems: 'baseline',
                      marginBottom: 4,
                    }}
                  >
                    <strong className="mono" style={{ fontSize: 12.5 }}>
                      {hit.citation_id}
                    </strong>
                    <span className="mono" style={{ fontSize: 12.5, overflowWrap: 'anywhere' }}>
                      {hit.source}
                      {hit.line_number > 0 ? `:${hit.line_number}` : ''}
                    </span>
                  </div>
                  <div
                    style={{
                      fontSize: 12.5,
                      color: 'var(--text-secondary)',
                      whiteSpace: 'pre-wrap',
                      overflowWrap: 'anywhere',
                    }}
                  >
                    {hit.snippet}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
