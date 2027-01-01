// "Cited search" (#47) on the phone: the words are looked for in the workspace
// files only, and each match comes with its file and line. No other channel is
// offered here, so nothing goes to the web.

import { useEffect, useRef, useState, type FormEvent } from 'react';
import { buildCitedSearchPayload, coverage, noMatches, parseSearchResponse, type CitedSearchResponse } from '../../components/citedSearch';
import { onPaired, onSignOut, problemText, SIGNED_OUT, UNREACHABLE } from '../shell/reach';
import './search.css';

const WAIT_MS = 30000;
const UNREADABLE = 'The answer from TOOL could not be read.';
const NOT_HERE =
  'This device may not search files. In a browser paired as the owner, use “Cited search” under More in the phone layout, or “Cited Search Channels” under “Teams & Channels” in the full layout.';
const PAIRED_AGAIN = 'This page was paired again, so the search was cleared.';
// The gateway returns this many matches at most.
const MOST = 10;

/** The result, or why there is none. A failure is never an empty result. */
async function ask(payload: unknown): Promise<CitedSearchResponse | string> {
  try {
    const res = await fetch('/api/search/cited', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(WAIT_MS),
    });
    const data: unknown = await res.json().catch((e) => {
      if (e?.name === 'TimeoutError') throw e;
      return null;
    });
    if (res.ok) {
      const found = parseSearchResponse(data);
      // Anything but the workspace files was not asked for.
      return found?.channel_used === 'local_workspace' ? found : UNREADABLE;
    }
    if (res.status === 401) return SIGNED_OUT;
    const said = (data as { error?: unknown } | null)?.error;
    // A 403 is also how a search itself is refused, with the reason why.
    if (typeof said === 'string' && said) return /^(Phone tokens|This phone)/.test(said) ? NOT_HERE : said;
    return problemText(res.status, data, 'The search failed');
  } catch (e) {
    return (e as { name?: unknown } | null)?.name === 'TimeoutError' ? `TOOL did not answer within ${WAIT_MS / 1000} seconds.` : UNREACHABLE;
  }
}

export default function SearchScreen() {
  const [query, setQuery] = useState('');
  const [searching, setSearching] = useState(false);
  const [problem, setProblem] = useState('');
  const [result, setResult] = useState<CitedSearchResponse | null>(null);
  // The search on the screen. A higher number makes what is under way late.
  const newest = useRef(0);
  // The words under way, so that a second press does not send them again.
  const busy = useRef('');

  useEffect(() => {
    const drop = () => {
      newest.current++;
      busy.current = '';
    };
    const forget = onSignOut(() => {
      drop();
      setQuery('');
      setSearching(false);
      setResult(null);
      setProblem(SIGNED_OUT);
    });
    // A new pairing clears by way of the sign-out too, and is told here after it.
    const unheard = onPaired(() => setProblem(PAIRED_AGAIN));
    return () => {
      forget();
      unheard();
      drop();
    };
  }, []);

  const search = async (event: FormEvent) => {
    event.preventDefault();
    const built = buildCitedSearchPayload(query, 'local_workspace');
    if (!built.ok || busy.current === built.payload.query) return;
    busy.current = built.payload.query;
    const mine = ++newest.current;
    setSearching(true);
    setProblem('');
    setResult(null);
    const answer = await ask(built.payload);
    if (mine !== newest.current) return;
    busy.current = '';
    setSearching(false);
    if (typeof answer === 'string') setProblem(answer);
    else setResult(answer);
  };

  const hits = result?.hits ?? [];
  const { counts, partial } = result ? coverage(result) : { counts: '', partial: [] };

  return (
    <div className="cs-root">
      <p className="cs-quiet">Searches the files in the workspace on the computer that runs TOOL. Nothing goes to the web.</p>
      <form className="cs-form" onSubmit={(e) => void search(e)}>
        <input
          type="search"
          className="text-input"
          aria-label="Words to search for"
          placeholder="Words to search for"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        <button type="submit" className="btn primary" disabled={!query.trim()}>
          Search
        </button>
      </form>
      {/* Always there, so that what appears in it is announced. */}
      <div role="status">
        {searching && <p>Searching…</p>}
        {problem && <p className="m-problem">{problem}</p>}
        {/* Before the matches, or "no matches": how far the search got. */}
        {partial.map((why) => (
          <p key={why}>
            <span className="badge warn" style={{ whiteSpace: 'normal' }}>
              {why}
            </span>
          </p>
        ))}
        {counts && <p className="cs-quiet">{counts}</p>}
        {result && (
          <p>
            {hits.length === 0
              ? noMatches(result.query, 'local_workspace')
              : hits.length >= MOST
                ? `The best ${MOST} matches for “${result.query}”; there may be more.`
                : `${hits.length} match${hits.length === 1 ? '' : 'es'} for “${result.query}”`}
          </p>
        )}
      </div>
      {result && hits.length > 0 && (
        <>
          <ul className="cs-list">
            {hits.map((hit, i) => (
              <li key={i}>
                <p className="cs-source">
                  {hit.citation_id} {hit.source}
                  {hit.line_number > 0 ? `:${hit.line_number}` : ''}
                </p>
                <p className="cs-snippet">{hit.snippet}</p>
              </li>
            ))}
          </ul>
          <p className="cs-quiet">
            {result.elapsed_ms} ms{result.metric_source === 'measured' ? ', measured' : ''}
          </p>
        </>
      )}
    </div>
  );
}
