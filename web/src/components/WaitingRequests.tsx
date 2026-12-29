// The requests that wait for the owner, each with the single-use code only the
// owner may read. A code is shown for one request at a time, kept nowhere but
// in this page's memory, and nothing is decided without a second press.

import { useEffect, useRef, useState } from 'react';
import { lists } from './readOrSay';
import type { Problem } from './readOrSay';
import { LISTED, shownParts } from './waitingText';

interface Row {
  id: string;
  session_id: string;
  action_summary: string;
  risk_level: string;
  code?: string | null;
  status: string;
  expires_at: string;
  requested_by?: string | null;
  binding_note?: string;
}

/** What the list for phones adds. It holds every waiting request. */
interface Card {
  id: string;
  payload_hash?: string;
  workspace: string | null;
  session?: { title: string | null };
}

type Decision = 'approved' | 'denied';

const isRows = (b: unknown) =>
  Array.isArray(b) &&
  b.every(
    (r) =>
      ['id', 'status', 'action_summary', 'expires_at', 'risk_level'].every((k) => typeof r?.[k] === 'string') &&
      (r.code == null || typeof r.code === 'string'),
  );
const isCards = (b: unknown) => lists(b, 'approvals');

// A time that can't be read counts as expired, as the gateway counts it.
const waitingAt = (rows: Row[], now: number) => rows.filter((r) => r.status === 'pending' && Date.parse(r.expires_at) > now);

/** Text from elsewhere on one line, with what would not be seen written out. */
const oneLine = (text: string) =>
  shownParts(text).map((p) => (p.text === '\n' || p.text === '\t' ? ' ' : p.text)).join('');
const START = 60;
/** How a request is named: the start of its text. */
const named = (row: Row) => {
  const line = oneLine(row.action_summary);
  return line.length > START ? `${line.slice(0, START)}…` : line;
};
const asker = (row: Row) => (row.requested_by === 'owner' ? 'you' : oneLine(row.requested_by ?? 'not recorded'));
const notAll = (row: Row) =>
  /\[REDACTED|REDACTED\]|^file_(write|edit) \(/.test(row.action_summary) || row.session_id === 'agents_inbox';
// These are taken up by their own pages, not by sending a command again.
const OWN_PAGES = ['egress-manifest', 'pr-feedback'];
const PROPOSAL = 'openspec';
/** A command the owner sent: it runs where it was sent, with the code. */
const ownCommand = (row: Row) =>
  row.requested_by === 'owner' && !OWN_PAGES.includes(row.session_id) && /^\w+ \(\w+\): /.test(row.action_summary);

const timeLeft = (ms: number) => {
  const s = Math.max(0, Math.ceil(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
};

/** A fetch that is given up after `limit` ms. */
async function within<T>(limit: number, run: (signal: AbortSignal) => Promise<T>) {
  const stop = new AbortController();
  const timer = window.setTimeout(() => stop.abort(), limit);
  try {
    return await run(stop.signal);
  } finally {
    window.clearTimeout(timer);
  }
}

async function get<T>(url: string, fits: (body: unknown) => boolean, limit: number) {
  try {
    return await within(limit, async (signal) => {
      const res = await fetch(url, { signal });
      const body = await res.json().catch(() => null);
      if (res.ok && fits(body)) return { data: body as T, problem: null };
      const problem: Problem = res.status === 401 ? 'signed-out' : res.status === 403 ? 'not-allowed' : 'failed';
      return { data: null, problem };
    });
  } catch {
    return { data: null, problem: 'failed' as Problem };
  }
}

const GONE = 'This request no longer waits: it was decided, used or has expired. This press changed nothing.';

// The decide route's refusals, in this page's words.
const REFUSED: [RegExp, string][] = [
  [/hash mismatch/, 'This is not the request that was listed. Nothing was decided.'],
  [/card not found/, GONE],
  [/card has expired/, 'This request has expired. Nothing was decided.'],
  [/locked out/, 'Too many wrong approval codes. Approvals are locked for some minutes. Nothing was decided.'],
  [/bound to a different/, 'This code belongs to another request. Nothing was decided.'],
  [/already-used/, 'The code was not accepted: it has been used or has expired. Nothing was decided.'],
];

/** Sends one decision and says what is known of its end. */
async function send(row: Row, hash: string, decision: Decision, limit: number): Promise<string> {
  const unconfirmed = `Could not confirm that it was ${decision}. Look at the list before you try again.`;
  try {
    return await within(limit, async (signal) => {
      const res = await fetch(`/api/inbox/cards/${encodeURIComponent(row.id)}/decide`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ payload_hash: hash, code: row.code, decision }),
        signal,
      });
      const told = await res.json().catch(() => null);
      if (res.ok && told?.approval?.id === row.id && told.approval.status === decision) {
        if (decision === 'denied') return 'Denied.';
        if (OWN_PAGES.includes(row.session_id)) return 'Approved. It is not carried out yet: continue where you asked for it.';
        return row.requested_by?.startsWith('agent:')
          ? 'Approved. Nothing runs from this page: the agent has to send it again.'
          : 'Approved.';
      }
      if (res.status === 401 || res.status === 403) return 'This page is not allowed to decide it. Nothing was decided.';
      const why = typeof told?.error === 'string' ? told.error : '';
      const known = res.status === 400 && REFUSED.find(([words]) => words.test(why));
      if (known) return known[1];
      return why ? `${unconfirmed} ${why}` : unconfirmed;
    });
  } catch {
    return unconfirmed;
  }
}

const SMALL = { fontSize: 12, margin: '0 0 6px', overflowWrap: 'anywhere' } as const;
const ROW = { display: 'flex', flexWrap: 'wrap', gap: 6, alignItems: 'center', marginBottom: 6 } as const;
const BOX = { border: '1px solid var(--border)', borderRadius: 10, padding: 10, marginBottom: 8, minWidth: 0 } as const;

export function WaitingRequests({
  every = 5000,
  limit = 10_000,
  slowAfter = 3000,
  settle = 500,
  onDecided,
}: {
  every?: number;
  limit?: number;
  slowAfter?: number;
  /** A press this soon after a question opened is not an answer to it. */
  settle?: number;
  onDecided?: () => void;
}) {
  const [rows, setRows] = useState<Row[] | null>(null);
  const [cards, setCards] = useState<Card[]>([]);
  /** Whether the newest read brought the list for phones. */
  const [cardsRead, setCardsRead] = useState(false);
  const [problem, setProblem] = useState<Problem | null>(null);
  const [slow, setSlow] = useState(false);
  const [shownCode, setShownCode] = useState<string | null>(null);
  const [asking, setAsking] = useState<{ id: string; decision: Decision; summary: string; at: number } | null>(null);
  /** How things ended, oldest first; kept until cleared. */
  const [notes, setNotes] = useState<string[]>([]);
  /** The request being decided, until the list has been read after it. */
  const [sendingId, setSendingId] = useState<string | null>(null);
  /** The same, only until the answer is there. */
  const [unanswered, setUnanswered] = useState<string | null>(null);
  const [copied, setCopied] = useState<{ id: string; text: string } | null>(null);
  const [clock, setClock] = useState(() => Date.now());
  // The requests that were on the screen at the last read, by name.
  const listed = useRef(new Map<string, string>());
  const sending = useRef<string | null>(null);
  const reading = useRef<Promise<void> | null>(null);
  const left = useRef(false);

  // Where the keyboard goes once the screen is drawn again.
  const focus = useRef('');
  const land = (place: string) => (el: HTMLElement | null) => {
    if (!el || focus.current !== place) return;
    focus.current = '';
    el.focus();
  };

  const note = (text: string) => setNotes((all) => [...all, text]);
  const hide = () => {
    setShownCode(null);
    setCopied(null);
  };

  const load = async () => {
    const timer = window.setTimeout(() => setSlow(true), slowAfter);
    // In this order, so that one the second list lacks is older than it reaches.
    const phone = await get<{ approvals: Card[] }>('/api/phone/approvals', isCards, limit);
    const all = await get<Row[]>('/api/approvals', isRows, limit);
    window.clearTimeout(timer);
    if (left.current) return;
    setSlow(false);
    setProblem(all.problem);
    setCardsRead(!!phone.data);
    if (phone.data) setCards(phone.data.approvals);
    if (all.problem === 'signed-out' || all.problem === 'not-allowed') {
      setRows(null);
      setAsking(null);
      hide();
      return;
    }
    const read = all.data;
    if (!read) return;
    const at = Date.now();
    setClock(at);
    setRows(read);
    const open = new Map(waitingAt(read, at).map((r) => [r.id, named(r)]));
    const pushed = read.length >= LISTED ? `, or is no longer among the newest ${LISTED}` : '';
    for (const [id, name] of listed.current) {
      // The one being decided here ends with an answer of its own.
      if (!open.has(id) && id !== sending.current) note(`${name}: no longer waits here: decided, used or expired${pushed}.`);
    }
    listed.current = open;
    setShownCode((id) => (id && open.has(id) ? id : null));
    setAsking((was) => (was && open.has(was.id) ? was : null));
  };

  /** One read at a time: asked for during one, it is that one. */
  const readNow = () =>
    (reading.current ??= load().finally(() => {
      reading.current = null;
    }));

  useEffect(() => {
    left.current = false;
    let timer = 0;
    let over = false;
    const turn = async () => {
      await readNow();
      if (!over) timer = window.setTimeout(turn, every);
    };
    void turn();
    return () => {
      over = true;
      left.current = true;
      window.clearTimeout(timer);
    };
    // Each turn starts only after the last read has ended.
    // oxlint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const waiting = rows ? waitingAt(rows, clock) : [];
  const full = !!rows && rows.length >= LISTED;
  const unlisted = full && cardsRead && !problem ? cards.filter((c) => !rows.some((r) => r.id === c.id)).length : 0;

  const counting = waiting.length > 0;
  useEffect(() => {
    if (!counting) return;
    const timer = window.setTimeout(() => setClock(Date.now()), 1000);
    return () => window.clearTimeout(timer);
  }, [counting, clock]);

  // A code does not stay on a page that was left.
  useEffect(() => {
    const away = () => {
      if (document.visibilityState === 'hidden') hide();
    };
    document.addEventListener('visibilitychange', away);
    return () => document.removeEventListener('visibilitychange', away);
  }, []);

  const decide = async (row: Row, hash: string, decision: Decision) => {
    if (sending.current) return;
    sending.current = row.id;
    setSendingId(row.id);
    setUnanswered(row.id);
    setAsking(null);
    hide();
    focus.current = 'heading';
    const end = await send(row, hash, decision, limit);
    setUnanswered(null);
    note(`${named(row)}: ${end}`);
    // A read that began before the answer may not know of it.
    await reading.current;
    await readNow();
    sending.current = null;
    setSendingId(null);
    onDecided?.();
  };

  // What can move the open question under a press meant for something else.
  const movedAt = useRef(0);
  const layout = [...waiting.map((r) => r.id), notes.length, problem, slow].join();
  useEffect(() => {
    movedAt.current = performance.now();
  }, [layout]);

  /** Whether a press answers the open question: not the rest of a double click,
   *  and not one made just after the question opened or moved. */
  const meant = (e?: { detail?: number }) =>
    !!asking && (e?.detail ?? 0) <= 1 && performance.now() - Math.max(asking.at, movedAt.current) >= settle;

  const request = (row: Row) => {
    const more = cards.find((c) => c.id === row.id);
    const chat = oneLine(more?.session?.title ?? row.session_id);
    const folder = more ? oneLine(more.workspace ?? 'none') : 'not known';
    const hash = more?.payload_hash;
    const mine = asking?.id === row.id ? asking : null;
    const changed = !!mine && mine.summary !== row.action_summary;
    const open = !!mine && !changed;
    const who = `from ${asker(row)}`;
    const proposal = row.risk_level === PROPOSAL;
    const opener = (decision: Decision, label: string) => (
      // These stay where they are while the question is open below them, so that
      // its "Yes" never stands where the press that opened it was.
      <button
        type="button"
        className="btn sm"
        ref={land(`${row.id}:${decision}`)}
        disabled={open || sendingId !== null}
        onClick={() => setAsking({ id: row.id, decision, summary: row.action_summary, at: performance.now() })}
      >
        {label}
      </button>
    );
    return (
      <li key={row.id} aria-label={`Request ${who}: ${named(row)}`} style={BOX}>
        <p style={SMALL}>
          Asked by <strong>{asker(row)}</strong> · time left: {timeLeft(Date.parse(row.expires_at) - clock)}
        </p>
        <p style={SMALL}>Chat: {chat}</p>
        <p style={SMALL}>Folder: {folder}</p>
        <p style={SMALL}>{proposal ? 'Kind: change proposal' : `Risk: ${row.risk_level}`}</p>
        <pre
          className="mono"
          style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-all', direction: 'ltr', unicodeBidi: 'bidi-override', fontSize: 12, margin: '0 0 6px' }}
        >
          {shownParts(row.action_summary).map((p, i) => (p.mark ? <mark key={i}>{p.text}</mark> : p.text))}
        </pre>
        {notAll(row) && (
          <p style={SMALL}>
            Not all of it is stored: a hidden part, or only a fingerprint of the file content, stands in its place. Check
            what was asked before you approve.
          </p>
        )}
        {row.binding_note && <p className="muted" style={SMALL}>{row.binding_note}</p>}
        {proposal && <p style={SMALL}>Approve this in Change proposals, where the exact text is shown. You can deny it here.</p>}
        {!proposal && ownCommand(row) && <p style={SMALL}>Copy the code and enter it in the terminal next to your command. If you didn&apos;t send this, deny it.</p>}
        {changed && <p role="alert" style={SMALL}>This request has changed. Nothing was decided. Read it again.</p>}
        {!row.code ? (
          <p style={SMALL}>The code of this request could not be read, so it can&apos;t be decided here.</p>
        ) : (
          <>
            {!hash && <p style={SMALL}>It can&apos;t be decided here until the second list has been read.</p>}
            <div style={ROW}>
              <button
                type="button"
                className="btn sm"
                ref={land(`${row.id}:code`)}
                onClick={() => {
                  focus.current = `${row.id}:code`;
                  setCopied(null);
                  setShownCode(shownCode === row.id ? null : row.id);
                }}
              >
                {shownCode === row.id ? 'Hide code' : 'Show code'}
              </button>
              {hash && !proposal && !ownCommand(row) && opener('approved', 'Approve…')}
              {hash && opener('denied', 'Deny…')}
              {unanswered === row.id && <span style={{ fontSize: 12 }}>Sending…</span>}
            </div>
            {open && hash && (
              <div role="group" aria-label="Confirm the decision" style={BOX}>
                <p style={SMALL}>
                  {mine.decision === 'approved' ? 'Approve' : 'Deny'} the request {who}, {proposal ? 'a change proposal' : `risk ${row.risk_level}`}:{' '}
                  <span className="mono">{named(row)}</span>
                </p>
                <div style={ROW}>
                  <button
                    type="button"
                    className="btn sm"
                    autoFocus
                    onClick={(e) => {
                      if (!meant(e)) return;
                      focus.current = `${row.id}:${mine.decision}`;
                      setAsking(null);
                    }}
                  >
                    Go back
                  </button>
                  <button
                    type="button"
                    className={`btn sm ${mine.decision === 'approved' ? 'primary' : 'danger'}`}
                    onClick={(e) => {
                      if (meant(e)) void decide(row, hash, mine.decision);
                    }}
                  >
                    {mine.decision === 'approved' ? 'Yes, approve it' : 'Yes, deny it'}
                  </button>
                </div>
              </div>
            )}
            {shownCode === row.id && (
              <div style={ROW}>
                <span className="mono" style={{ fontSize: 22, letterSpacing: 3, wordBreak: 'break-all' }}>{row.code}</span>
                <button
                  type="button"
                  className="btn sm"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(row.code!);
                      setCopied({ id: row.id, text: 'Copied.' });
                    } catch {
                      setCopied({ id: row.id, text: 'Could not copy it. Type it instead.' });
                    }
                  }}
                >
                  Copy
                </button>
                <span role="status" style={{ fontSize: 12 }}>{copied?.id === row.id ? copied.text : ''}</span>
              </div>
            )}
          </>
        )}
      </li>
    );
  };

  const refused = problem === 'not-allowed' || problem === 'signed-out';

  return (
    <section aria-label="Requests and codes" style={{ marginBottom: 12 }}>
      <h4 tabIndex={-1} ref={land('heading')} style={{ margin: '0 0 4px' }}>Requests and codes</h4>
      {/* Only the newest is announced; the ones before it stand below. */}
      <div role="status" style={{ fontSize: 12 }}>
        {notes.length > 0 && <p style={SMALL}>{notes[notes.length - 1]}</p>}
      </div>
      {notes.length > 0 && (
        <div style={{ fontSize: 12, marginBottom: 6 }}>
          {notes.slice(0, -1).reverse().map((text, i) => <p key={i} className="muted" style={SMALL}>{text}</p>)}
          <button type="button" className="btn sm" onClick={() => { focus.current = 'heading'; setNotes([]); }}>Clear</button>
        </div>
      )}
      <div role="status" style={{ fontSize: 12 }}>
        {refused && (
          <p style={SMALL}>
            This page isn&apos;t allowed to read the approval codes
            {problem === 'signed-out' ? ': this browser is not signed in' : ''}. Requests may be waiting.
          </p>
        )}
        {problem === 'failed' && (
          <p style={SMALL}>
            {rows
              ? 'Could not read the requests. This list may be old; others may be waiting.'
              : 'Could not read the waiting requests. Some may be waiting.'}{' '}
            <button type="button" className="btn sm" onClick={() => { focus.current = 'heading'; void readNow(); }}>Read them again</button>
          </p>
        )}
        {slow && <p style={SMALL}>Reading is slow. This list may be old.</p>}
      </div>
      {!rows && !problem && <p className="muted" style={SMALL}>Reading the waiting requests…</p>}
      {rows && !problem && !waiting.length && !unlisted && (!full || cardsRead) && <p className="muted" style={SMALL}>Nothing is waiting.</p>}
      {unlisted > 0 && (
        <p style={SMALL}>
          {unlisted} more {unlisted === 1 ? 'request waits that is' : 'requests wait that are'} older than the newest{' '}
          {LISTED} and can&apos;t be shown here.
        </p>
      )}
      {full && (
        <p className="muted" style={SMALL}>
          Only the newest {LISTED} requests, of any state, are listed.
          {!cardsRead && ' Whether older ones still wait could not be read.'}
        </p>
      )}
      {waiting.length > 0 && <ul style={{ listStyle: 'none', margin: 0, padding: 0 }}>{waiting.map(request)}</ul>}
    </section>
  );
}
