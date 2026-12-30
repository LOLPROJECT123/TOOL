import { useEffect, useRef, useState, type FormEvent } from 'react';
import {
  MAX_MAX_RESULTS,
  MIN_MAX_RESULTS,
  buildCitedSearchPayload,
  formatCitation,
  noMatches,
  parseSearchChannelsEnvelope,
  parseSearchResponse,
  type CitedSearchHit,
  type CitedSearchResponse,
  type SearchChannel,
  type SearchChannelInfo,
} from './citedSearch';
import { AIRPLANE_WORDS, airplaneOf, type AirplaneState } from './airplane';
import { LOCK_WORDS, lockStateOf, type LockState } from './privacyLevel';
import { onShownAgain } from './shownAgain';

const REQUEST_TIMEOUT_MS = 30000;
const NO_ANSWER = `TOOL did not answer within ${REQUEST_TIMEOUT_MS / 1000} seconds.`;
const timedOut = (e: unknown) => (e as { name?: unknown } | null)?.name === 'TimeoutError';
// How the two switches stand. Unknown until read, and counted as on.
const UNREAD: { lock: LockState; airplane: AirplaneState } = { lock: 'loading', airplane: 'loading' };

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
  const [switches, setSwitches] = useState(UNREAD);
  const [channelsLoading, setChannelsLoading] = useState(true);
  const [channelsError, setChannelsError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  const [query, setQuery] = useState('');
  const [channel, setChannel] = useState<SearchChannel>('local_workspace');
  const [maxResults, setMaxResults] = useState('');
  const [pathPrefix, setPathPrefix] = useState('');
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [result, setResult] = useState<CitedSearchResponse | null>(null);
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);
  const [copyError, setCopyError] = useState<string | null>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    let gone = false;
    const readSwitches = async () => {
      const answer = await fetch('/api/settings/local-only', { cache: 'no-store', signal: AbortSignal.timeout(10000) })
        .then((r) => (r.ok ? r.json() : null))
        .catch(() => null);
      if (!gone) setSwitches({ lock: lockStateOf(answer), airplane: airplaneOf(answer) });
    };
    const read = async () => {
      try {
        const res = await fetch('/api/search/channels', {
          signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        });
        const data: unknown = await res.json().catch((e) => {
          if (timedOut(e)) throw e;
          return null;
        });
        if (gone || !mountedRef.current) return;
        if (!res.ok) {
          setChannels(null);
          setChannelsError(
            readErrorMessage(data, `Could not load search channels (HTTP ${res.status}).`),
          );
          return;
        }
        const parsed = parseSearchChannelsEnvelope(data);
        if (!parsed) {
          setChannels(null);
          setChannelsError('Search channels response could not be read.');
          return;
        }
        setChannels(parsed.search_channels);
        setChannelsError(null);
      } catch (e) {
        if (gone || !mountedRef.current) return;
        setChannels(null);
        setChannelsError(timedOut(e) ? `${NO_ANSWER} The search channels were not read.` : 'Could not reach TOOL to load search channels.');
      } finally {
        if (!gone && mountedRef.current) {
          setChannelsLoading(false);
        }
      }
    };
    void read();
    void readSwitches();
    return () => {
      gone = true;
    };
  }, [reload]);

  // What was read before is not current once it is being read again.
  // A channel that searches the web is said to be allowed only while both
  // switches are known to be off.
  const webOpen = switches.lock === 'off' && switches.airplane === 'off';
  const allowedNow = (ch: SearchChannelInfo) => ch.allowed_now && (ch.allowed_in_local_only || webOpen);

  const refreshChannels = () => {
    setSwitches(UNREAD);
    setChannels(null);
    setChannelsLoading(true);
    setChannelsError(null);
    setReload((n) => n + 1);
  };

  // Shown again: a switch may have been turned meanwhile.
  useEffect(() => onShownAgain(refreshChannels), []);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (busyRef.current) return;

    const built = buildCitedSearchPayload(query, channel, maxResults, pathPrefix);
    // Nothing was sent: the results already shown stay.
    if (!built.ok) {
      setSearchError(built.error);
      return;
    }

    busyRef.current = true;
    setSearching(true);
    setSearchError(null);
    setCopyError(null);
    setCopiedIdx(null);
    setResult(null);

    try {
      const res = await fetch('/api/search/cited', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
      const data: unknown = await res.json().catch((e) => {
        if (timedOut(e)) throw e;
        return null;
      });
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
    } catch (e) {
      if (!mountedRef.current) return;
      setSearchError(timedOut(e) ? `${NO_ANSWER} The search has no result.` : 'Could not reach TOOL to run cited search.');
    } finally {
      busyRef.current = false;
      if (mountedRef.current) {
        setSearching(false);
      }
    }
  };

  const handleCopyCitation = async (hit: CitedSearchHit, idx: number) => {
    const text = formatCitation(hit);
    const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : undefined;
    if (!clipboard || typeof clipboard.writeText !== 'function') {
      setCopyError('Clipboard is unavailable in this browser.');
      return;
    }
    try {
      await clipboard.writeText(text);
      if (!mountedRef.current) return;
      setCopyError(null);
      setCopiedIdx(idx);
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = setTimeout(() => {
        if (mountedRef.current) setCopiedIdx(null);
      }, 1500);
    } catch {
      if (!mountedRef.current) return;
      setCopyError('Could not copy citation to clipboard.');
    }
  };

  const coverageParts: string[] = [];
  if (result?.files_searched !== undefined) {
    coverageParts.push(`${result.files_searched} file${result.files_searched === 1 ? '' : 's'} searched`);
  }
  if (result?.skipped_files !== undefined) {
    coverageParts.push(`${result.skipped_files} skipped`);
  }

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h2 className="card-title">Cited Search Channels</h2>
        <div className="control-group">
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
        meta-search engine. Channels that search the web are blocked while Local Only or
        Airplane Mode is on, and web research is not built yet.
      </p>
      <p className="muted-sm switch-line" role="status">
        Local Only lock: {LOCK_WORDS[switches.lock]} · Airplane Mode: {AIRPLANE_WORDS[switches.airplane]}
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
                <strong style={{ fontSize: 13 }}>{CHANNEL_LABELS[ch.channel]}</strong>
                <span className={`badge ${ch.allowed_in_local_only ? 'local' : 'warn'}`}>
                  {ch.allowed_in_local_only ? 'Stays on this computer' : 'Searches the web'}
                </span>
                <span className={`badge ${allowedNow(ch) ? 'local' : 'warn'}`}>
                  {allowedNow(ch) ? 'Allowed now' : 'Blocked now'}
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
                    {!ch.implemented ? ' (unavailable)' : !allowedNow(ch) ? ' (blocked)' : ''}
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
          <input
            className="text-input"
            style={{ maxWidth: 230 }}
            type="text"
            aria-label="Subfolder prefix"
            value={pathPrefix}
            onChange={(e) => setPathPrefix(e.target.value)}
            placeholder={
              channel === 'local_workspace'
                ? 'Case-exact subfolder (e.g. src/search)'
                : 'Local files only'
            }
            disabled={channel !== 'local_workspace' && pathPrefix.trim() === ''}
          />
          <button type="submit" className="btn primary" disabled={searching}>
            {searching ? 'Searching…' : 'Search'}
          </button>
        </div>
        {channel !== 'local_workspace' && pathPrefix.trim() !== '' && (
          <div
            className="control-group"
            style={{ marginTop: 0, marginBottom: 10, gap: 8, alignItems: 'center', flexWrap: 'wrap' }}
          >
            <span className="muted-sm">
              Subfolder prefix applies to Local Workspace (files) only (case-exact relative subfolder). Switch back or clear it before searching.
            </span>
            <button
              type="button"
              className="btn sm"
              onClick={() => setPathPrefix('')}
            >
              Clear prefix
            </button>
          </div>
        )}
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
            style={{ marginBottom: coverageParts.length > 0 || result.file_cap_reached ? 6 : 10, justifyContent: 'space-between', flexWrap: 'wrap' }}
          >
            <span className="mono" style={{ fontSize: 12.5 }}>
              {`${result.hits.length} match${result.hits.length === 1 ? '' : 'es'} in ${CHANNEL_LABELS[result.channel_used]}`}
            </span>
            <span className="mono" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {result.elapsed_ms} ms{result.metric_source === 'measured' ? ', measured' : ''}
            </span>
          </div>

          {(coverageParts.length > 0 || result.file_cap_reached) && (
            <div
              className="control-group"
              style={{ marginBottom: 10, gap: 8, flexWrap: 'wrap', alignItems: 'center' }}
            >
              {coverageParts.length > 0 && (
                <span className="muted-sm" role="status">
                  {coverageParts.join(' · ')}
                </span>
              )}
              {result.file_cap_reached && (
                <span className="badge warn" role="status">
                  File cap reached (500 files max)
                </span>
              )}
            </div>
          )}

          {copyError && (
            <div
              className="badge warn"
              role="alert"
              style={{ marginBottom: 10, whiteSpace: 'normal', display: 'inline-block' }}
            >
              {copyError}
            </div>
          )}

          {result.hits.length === 0 ? (
            <p className="muted-sm" style={{ margin: 0 }}>
              {noMatches(result.query, result.channel_used)}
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
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      marginBottom: 4,
                    }}
                  >
                    <div
                      style={{
                        display: 'flex',
                        flexWrap: 'wrap',
                        gap: 8,
                        alignItems: 'baseline',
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
                    <button
                      type="button"
                      className="btn sm"
                      aria-label={`Copy citation ${hit.citation_id}`}
                      onClick={() => void handleCopyCitation(hit, idx)}
                    >
                      {copiedIdx === idx ? 'Copied' : 'Copy citation'}
                    </button>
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
