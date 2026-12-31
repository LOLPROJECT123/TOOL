import { useCallback, useEffect, useRef, useState } from 'react';
import { PATTERN_LABEL, svgToDataUrl } from '../images/logic';
import { getJson, messageOf, namedProblem, onSignOut, shortName } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  KIND_FILTERS,
  QUICK_FILTERS,
  buildSearchUrl,
  cannotOpen,
  formatBytes,
  formatCount,
  hasQueryFilter,
  kindLabel,
  rowOf,
  targetOf,
  toggleQueryFilter,
  type LibraryKind,
  type Picture,
  type SearchResponse,
  type SearchResultItem,
  type StorageBucket,
  type StorageResponse,
} from './logic';

interface ScreenProps {
  itemId: string | null;
  /** Shows a chat. Without it, chats cannot be opened from here. */
  openChat?: (id: string) => void;
}

/** What was on screen when a result took the person elsewhere. */
interface Kept {
  query: string;
  kind: LibraryKind;
  results: SearchResultItem[];
  searchErrors: string[];
  truncated: boolean;
  storage: StorageResponse | null;
  opened: string;
}

// In memory only, for one return, and never for another owner.
let kept: Kept | null = null;
onSignOut(() => {
  kept = null;
});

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

export default function LibraryScreen({ openChat }: ScreenProps) {
  const [back] = useState(() => kept);
  const [query, setQuery] = useState(back?.query ?? '');
  const [kind, setKind] = useState<LibraryKind>(back?.kind ?? 'all');
  const [results, setResults] = useState<SearchResultItem[]>(back?.results ?? []);
  const [searchErrors, setSearchErrors] = useState<string[]>(back?.searchErrors ?? []);
  const [truncated, setTruncated] = useState(back?.truncated ?? false);
  const [searching, setSearching] = useState(false);
  // False until a search has answered: nothing can be said to be missing before.
  const [searched, setSearched] = useState(back !== null);
  const [error, setError] = useState<string | null>(null);

  const [storage, setStorage] = useState<StorageResponse | null>(back?.storage ?? null);
  const [storageError, setStorageError] = useState<string | null>(null);

  const [opening, setOpening] = useState<string | null>(null);
  const [picture, setPicture] = useState<Picture | null>(null);
  /** What was said about a result that did not open, by result. */
  const [notes, setNotes] = useState<Record<string, { gone: boolean; text: string }>>({});
  const openSeqRef = useRef(0);
  const rootRef = useRef<HTMLDivElement>(null);
  /** The result to go back to, until its row is on the screen. */
  const returnToRef = useRef(back?.opened ?? null);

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
      setNotes({});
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

  /** Looks that the thing is still there, then shows it. Reads only. */
  async function open(item: SearchResultItem) {
    const target = targetOf(item);
    if (!target) return;
    const seq = ++openSeqRef.current;
    const stale = () => seq !== openSeqRef.current;
    const name = shortName(item.title);
    setOpening(item.id);
    setNotes(({ [item.id]: _before, ...rest }) => rest);
    // Anything pressed since, also outside this screen, drops the answer: it
    // must not close a sheet or move the person elsewhere. A finger on the
    // list itself may only be scrolling it.
    const drop = (e: Event) => {
      if (e.type === 'pointerdown' && rootRef.current?.contains(e.target as Node)) return;
      openSeqRef.current += 1;
      setOpening(null);
    };
    document.addEventListener('click', drop, true);
    document.addEventListener('pointerdown', drop, true);
    const unread = `Could not read whether “${name}” is still there`;
    try {
      let found: { id: string } | null;
      if (target.kind === 'chat') {
        found = rowOf(await getJson<unknown>('/api/sessions', unread), target.id);
      } else {
        const data = await getJson<{ images?: unknown } | null>('/api/images', unread);
        found = rowOf<Picture>(data?.images, target.id, (row) => typeof row.svg === 'string');
      }
      if (stale()) return;
      if (!found) {
        setNotes((all) => ({ ...all, [item.id]: { gone: true, text: `“${name}” is gone. It was deleted after this search.` } }));
      } else if (target.kind === 'picture') {
        setPicture(found as Picture);
      } else if (openChat) {
        kept = { query, kind, results, searchErrors, truncated, storage, opened: item.id };
        openChat(target.id);
      }
    } catch (e) {
      if (stale()) return;
      setNotes((all) => ({ ...all, [item.id]: { gone: false, text: namedProblem(e, unread) } }));
    } finally {
      document.removeEventListener('click', drop, true);
      document.removeEventListener('pointerdown', drop, true);
      if (!stale()) setOpening(null);
    }
  }

  // A new search, or leaving, gives up what was being opened.
  useEffect(() => {
    return () => {
      openSeqRef.current += 1;
      setOpening(null);
    };
  }, [query, kind]);

  // The kept search has been taken: the next visit starts fresh.
  useEffect(() => {
    kept = null;
  }, []);

  /** On the way back, the list shows the result that was opened. */
  const goBackTo = useCallback((node: HTMLButtonElement | null) => {
    if (!node || returnToRef.current === null) return;
    returnToRef.current = null;
    node.scrollIntoView({ block: 'center' });
    node.focus();
  }, []);

  /** The pressed button is gone with the thing: the focus goes to why. */
  const focusOnGone = useCallback((node: HTMLParagraphElement | null) => node?.focus(), []);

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
    <div ref={rootRef} style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem', paddingBottom: '1rem' }}>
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

      <div style={{ display: 'flex', gap: '0.375rem', flexWrap: 'wrap' }} role="group" aria-label="Quick filters">
        {QUICK_FILTERS.map((f) => {
          const active = hasQueryFilter(query, f.token);
          return (
            <button
              key={f.token}
              type="button"
              className={active ? 'm-pill m-strong' : 'm-pill'}
              aria-pressed={active}
              onClick={() => {
                const next = toggleQueryFilter(query, f.token);
                setQuery(next);
                clearSearchTimer();
                void runSearch(next, kind);
              }}
            >
              {f.label}
            </button>
          );
        })}
      </div>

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

      {/* Always here, so that a screen reader hears its words change. */}
      <p className="m-note" role="status" style={{ minHeight: 0, margin: 0 }}>
        {opening ? 'Opening…' : ''}
      </p>

      {results.length > 0 && (
        <ul className="m-rows" style={{ display: 'flex', flexDirection: 'column', gap: '0.5rem' }}>
          {results.map((item) => {
            const target = targetOf(item);
            const opens = target !== null && (target.kind === 'picture' || openChat !== undefined);
            const note = notes[item.id];
            const about = `library-about-${item.id}`;
            const content = (
              <>
                <span style={{ display: 'flex', alignItems: 'baseline', gap: '0.5rem', justifyContent: 'space-between', flexWrap: 'wrap' }}>
                  <strong style={{ overflowWrap: 'anywhere', fontSize: '0.95rem', minWidth: 0 }}>{item.title}</strong>
                  <span className="m-meta" style={{ flex: 'none' }}>{kindLabel(item.kind)}</span>
                </span>
                <span id={about} style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem', overflowWrap: 'anywhere' }}>
                  <span style={{ fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
                    {item.subtitle}
                    {item.bytes !== null ? ` · ${formatBytes(item.bytes)}` : ''}
                  </span>
                  {item.snippet && <span style={{ fontSize: '0.875rem', color: 'var(--text-secondary)' }}>{item.snippet}</span>}
                </span>
              </>
            );
            const box = {
              display: 'flex',
              flexDirection: 'column',
              gap: '0.25rem',
              padding: '0.625rem 0.75rem',
              width: '100%',
            } as const;
            return (
              <li
                key={item.id}
                style={{ border: '1px solid var(--border)', borderRadius: '1rem', background: 'var(--bg-surface)' }}
              >
                {opens && !note?.gone ? (
                  <button
                    type="button"
                    ref={item.id === back?.opened ? goBackTo : undefined}
                    aria-label={`Open ${target.kind}: ${item.title}`}
                    aria-describedby={about}
                    onClick={() => void open(item)}
                    style={{ ...box, textAlign: 'left', background: 'none', border: 0, borderRadius: 'inherit', font: 'inherit', color: 'inherit' }}
                  >
                    {content}
                  </button>
                ) : (
                  <div style={box}>
                    {content}
                    {!opens && <span className="m-meta">{cannotOpen(item.kind)}</span>}
                  </div>
                )}
                {note && (
                  <p
                    className="m-problem"
                    role="alert"
                    tabIndex={-1}
                    ref={note.gone ? focusOnGone : undefined}
                    style={{ margin: 0, padding: '0 0.75rem 0.625rem' }}
                  >
                    {note.text}
                  </p>
                )}
              </li>
            );
          })}
        </ul>
      )}

      {picture && (
        <Sheet title={PATTERN_LABEL} onClose={() => setPicture(null)}>
          <img
            src={svgToDataUrl(picture.svg)}
            alt={`${PATTERN_LABEL}: ${picture.prompt}`}
            style={{ display: 'block', width: '100%', height: 'auto' }}
          />
          <p style={{ overflowWrap: 'anywhere' }}>{picture.prompt}</p>
        </Sheet>
      )}

      {truncated && (
        <p className="m-note" style={{ fontSize: '0.8125rem', textAlign: 'center' }}>
          Some items or longer files/chats were skipped or shortened. Refine your search to narrow down.
        </p>
      )}
    </div>
  );
}
