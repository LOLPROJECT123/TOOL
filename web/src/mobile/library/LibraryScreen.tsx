import { useCallback, useEffect, useRef, useState } from 'react';
import { getJson, messageOf } from '../shell/reach';
import {
  KIND_FILTERS,
  buildSearchUrl,
  formatBytes,
  formatCount,
  kindLabel,
  type LibraryKind,
  type SearchResponse,
  type SearchResultItem,
  type StorageBucket,
  type StorageResponse,
} from './logic';

interface ScreenProps {
  itemId: string | null;
}

function StorageRow({ label, bucket, countOnly }: { label: string; bucket: StorageBucket; countOnly?: boolean }) {
  return (
    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', gap: '0.5rem', fontSize: '0.875rem', flexWrap: 'wrap' }}>
      <span style={{ color: 'var(--text-secondary)' }}>{label}</span>
      {bucket.readable ? (
        <span>
          {countOnly
            ? formatCount(bucket.count, 'chat', 'chats')
            : `${formatBytes(bucket.bytes)} · ${formatCount(bucket.count, 'item', 'items')}`}
        </span>
      ) : (
        <span className="m-problem" style={{ textAlign: 'right' }}>
          {bucket.error ?? 'Unavailable'}
        </span>
      )}
    </div>
  );
}

export default function LibraryScreen(_props: ScreenProps) {
  const [query, setQuery] = useState('');
  const [kind, setKind] = useState<LibraryKind>('all');
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [searchErrors, setSearchErrors] = useState<string[]>([]);
  const [truncated, setTruncated] = useState(false);
  const [searching, setSearching] = useState(false);
  // False until a search has answered: nothing can be said to be missing before.
  const [searched, setSearched] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [storage, setStorage] = useState<StorageResponse | null>(null);
  const [storageError, setStorageError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const reqSeqRef = useRef(0);
  const storageSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const searchTimerRef = useRef<number | null>(null);

  const clearSearchTimer = useCallback(() => {
    if (searchTimerRef.current !== null) {
      window.clearTimeout(searchTimerRef.current);
      searchTimerRef.current = null;
    }
  }, []);

  const runSearch = useCallback(async (q: string, k: LibraryKind) => {
    clearSearchTimer();
    const seq = reqSeqRef.current + 1;
    reqSeqRef.current = seq;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setSearching(true);
    setError(null);
    try {
      const data = await getJson<SearchResponse>(
        buildSearchUrl(q, k),
        'Could not search library.',
        { signal: controller.signal },
      );
      if (controller.signal.aborted || seq !== reqSeqRef.current || !mountedRef.current) return;
      if (!data || !Array.isArray(data.results) || !Array.isArray(data.errors)) {
        setResults([]);
        setSearchErrors([]);
        setTruncated(false);
        setError('Could not read search results.');
        return;
      }
      setResults(data.results);
      setSearchErrors(data.errors);
      setTruncated(Boolean(data.truncated));
      setSearched(true);
    } catch (e) {
      if (controller.signal.aborted || seq !== reqSeqRef.current || !mountedRef.current) return;
      setResults([]);
      setSearchErrors([]);
      setTruncated(false);
      setError(messageOf(e, 'Could not search library.'));
    } finally {
      if (!controller.signal.aborted && seq === reqSeqRef.current && mountedRef.current) {
        setSearching(false);
      }
    }
  }, [clearSearchTimer]);

  const loadStorage = useCallback(async () => {
    const seq = storageSeqRef.current + 1;
    storageSeqRef.current = seq;
    setStorageError(null);
    try {
      const data = await getJson<StorageResponse>('/api/library/storage', 'Could not read storage summary.');
      if (seq !== storageSeqRef.current || !mountedRef.current) return;
      const isBucket = (v: unknown) => v !== null && typeof v === 'object';
      if (
        !data ||
        typeof data !== 'object' ||
        !isBucket(data.workspace) ||
        !isBucket(data.images) ||
        !isBucket(data.database) ||
        !isBucket(data.chats)
      ) {
        setStorage(null);
        setStorageError('Could not read storage summary.');
        return;
      }
      setStorage(data);
    } catch (e) {
      if (seq !== storageSeqRef.current || !mountedRef.current) return;
      setStorageError(messageOf(e, 'Could not read storage summary.'));
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      reqSeqRef.current += 1;
      storageSeqRef.current += 1;
      clearSearchTimer();
      abortRef.current?.abort();
    };
  }, [clearSearchTimer]);

  useEffect(() => {
    let cancelled = false;
    void Promise.resolve().then(() => {
      if (!cancelled && mountedRef.current) void loadStorage();
    });
    return () => {
      cancelled = true;
    };
  }, [loadStorage]);

  useEffect(() => {
    clearSearchTimer();
    searchTimerRef.current = window.setTimeout(() => {
      searchTimerRef.current = null;
      void runSearch(query, kind);
    }, 180);
    return () => {
      clearSearchTimer();
      abortRef.current?.abort();
    };
  }, [query, kind, runSearch, clearSearchTimer]);

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem', paddingBottom: '1rem' }}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          clearSearchTimer();
          void runSearch(query, kind);
        }}
        style={{ display: 'flex', gap: '0.5rem', flexWrap: 'wrap' }}
      >
        <input
          type="search"
          aria-label="Search files, patterns, and chats"
          placeholder="Search files, patterns, chats…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          style={{ flex: '1 1 10rem', minWidth: 0 }}
        />
        <button type="submit" className="m-pill m-strong">
          Search
        </button>
      </form>

      <div style={{ display: 'flex', gap: '0.375rem', flexWrap: 'wrap' }} role="group" aria-label="Filter library">
        {KIND_FILTERS.map((f) => (
          <button
            key={f.id}
            type="button"
            className={kind === f.id ? 'm-pill m-strong' : 'm-pill'}
            aria-pressed={kind === f.id}
            onClick={() => setKind(f.id)}
          >
            {f.label}
          </button>
        ))}
      </div>

      <p className="m-note" style={{ margin: 0, fontSize: '0.8125rem' }}>
        Only the last 40 messages of each chat and files up to 256 KB are searched.
      </p>

      <section
        aria-label="Storage summary"
        className="m-strip"
        style={{ flexDirection: 'column', alignItems: 'stretch', gap: '0.375rem' }}
      >
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', flexWrap: 'wrap', gap: '0.5rem' }}>
          <strong style={{ fontSize: '0.9rem' }}>Storage</strong>
          <span style={{ fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            {storage ? formatBytes(storage.total_bytes) : storageError ? 'Unavailable' : 'Loading…'}
          </span>
        </div>
        {storageError && (
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: '0.5rem' }} role="alert">
            <p className="m-problem" style={{ margin: 0 }}>{storageError}</p>
            <button type="button" className="m-pill" onClick={() => void loadStorage()}>
              Retry
            </button>
          </div>
        )}
        {storage && (
          <>
            <StorageRow label="Workspace" bucket={storage.workspace} />
            <StorageRow label="Images" bucket={storage.images} />
            <StorageRow label="Database" bucket={storage.database} />
            <StorageRow label="Chats" bucket={storage.chats} countOnly />
          </>
        )}
      </section>

      {error && (
        <div className="m-strip" role="alert">
          <span className="m-problem">{error}</span>
        </div>
      )}

      {searchErrors.length > 0 && (
        <div className="m-strip" role="alert" style={{ flexDirection: 'column', alignItems: 'stretch', gap: '0.25rem' }}>
          {searchErrors.map((msg, idx) => (
            <span key={idx} className="m-problem" style={{ fontSize: '0.875rem' }}>
              {msg}
            </span>
          ))}
        </div>
      )}

      {searching && <p className="m-note">Searching…</p>}

      {searched && !searching && !error && results.length === 0 && (
        <div className="m-center" style={{ padding: '1.5rem 1rem' }}>
          {/* The gateway names in `errors` what it could not search. */}
          <p>
            {searchErrors.length > 0 ? 'Nothing found in what could be searched.'
              : truncated ? 'Nothing found in what was searched.' : 'No matching items found.'}
          </p>
        </div>
      )}

      {results.length > 0 && (
        <ul className="m-rows" style={{ display: 'flex', flexDirection: 'column', gap: '0.5rem' }}>
          {results.map((item) => (
            <li
              key={item.id}
              style={{
                border: '1px solid var(--border)',
                borderRadius: '1rem',
                background: 'var(--bg-surface)',
                padding: '0.625rem 0.75rem',
                display: 'flex',
                flexDirection: 'column',
                gap: '0.25rem',
              }}
            >
              <div style={{ display: 'flex', alignItems: 'baseline', gap: '0.5rem', justifyContent: 'space-between', flexWrap: 'wrap' }}>
                <strong style={{ overflowWrap: 'anywhere', fontSize: '0.95rem', minWidth: 0 }}>{item.title}</strong>
                <span className="m-meta" style={{ flex: 'none' }}>{kindLabel(item.kind)}</span>
              </div>
              <span style={{ fontSize: '0.8125rem', color: 'var(--text-muted)', overflowWrap: 'anywhere' }}>
                {item.subtitle}
                {item.bytes !== null ? ` · ${formatBytes(item.bytes)}` : ''}
              </span>
              {item.snippet && (
                <p style={{ margin: '0.125rem 0 0', fontSize: '0.875rem', color: 'var(--text-secondary)', overflowWrap: 'anywhere' }}>
                  {item.snippet}
                </p>
              )}
            </li>
          ))}
        </ul>
      )}

      {truncated && (
        <p className="m-note" style={{ fontSize: '0.8125rem', textAlign: 'center' }}>
          Some items or longer files/chats were skipped or shortened. Refine your search to narrow down.
        </p>
      )}
    </div>
  );
}
