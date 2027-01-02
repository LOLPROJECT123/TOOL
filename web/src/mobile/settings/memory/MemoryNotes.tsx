import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { GatewayProblem, getJson, namedProblem, onPaired, onSignOut, SIGNED_OUT } from '../../shell/reach';
import { onShownAgain } from '../../../components/shownAgain';
import {
  LIST_CAP,
  LIST_URL,
  cameFrom,
  choices,
  decide,
  decisions,
  dismiss,
  ifApproved,
  isExpired,
  isInUse,
  isWaiting,
  parseNotes,
  privacyWords,
  stillFits,
  watchDecisions,
  whenDecided,
  type Note,
  type NoteList,
} from './notes';
import { noteChange } from '../../../components/NoteChange';
import { CHANGED_SINCE } from '../../../components/noteDiff';
import '../settings.css';

const UNREAD = 'Could not read the memory notes';

const day = (unix: number) => new Date(unix * 1000).toLocaleDateString();

/** Review of curated memory notes, for the owner sign-in on the phone layout. */
export function MemoryNotes() {
  // `refused`: this device may not read the notes, so asking again is of no use.
  const [read, setRead] = useState<{ list: NoteList | null; problem: string; reading: boolean; refused?: boolean }>({
    list: null,
    problem: '',
    reading: true,
  });
  const latest = useRef(0);
  const board = useSyncExternalStore(watchDecisions, decisions);

  const look = useCallback(async () => {
    const mine = ++latest.current;
    setRead((r) => ({ ...r, reading: true }));
    let next: { list: NoteList | null; problem: string; reading: boolean; refused?: boolean };
    try {
      const list = parseNotes(await getJson<unknown>(LIST_URL, UNREAD, { cache: 'no-store' }));
      next = { list, problem: list ? '' : `${UNREAD}.`, reading: false };
    } catch (e) {
      const refused = e instanceof GatewayProblem && e.status === 403;
      next = { list: null, problem: namedProblem(e, UNREAD), reading: false, refused };
    }
    if (mine === latest.current) setRead(next);
  }, []);

  useEffect(() => {
    let gone = false;
    void Promise.resolve().then(() => {
      if (!gone) void look();
    });
    const stops = [
      onShownAgain(() => void look()),
      whenDecided(() => void look()),
      // A sign-in in this tab: "Not signed in." no longer holds.
      onPaired(() => void look()),
      onSignOut(() => {
        latest.current += 1;
        setRead({ list: null, problem: SIGNED_OUT, reading: false });
      }),
    ];
    return () => {
      gone = true;
      latest.current += 1;
      for (const stop of stops) stop();
    };
  }, [look]);

  const { list, problem, reading, refused } = read;
  const all = list?.notes ?? [];
  const waiting = all.filter((n) => isWaiting(n) && !board.decided.has(n.id));
  const inUse = list ? all.filter((n) => isInUse(n, list.now)) : [];
  const expired = list ? all.filter((n) => isExpired(n, list.now)) : [];
  const cutOff = all.length >= LIST_CAP;
  const contentOf = (id: string) => all.find((n) => n.id === id)?.content;

  /** What approving would replace: only a note in use, or one a cut list may hold. */
  const replaces = (n: Note) => {
    if (!list || n.state !== 'review' || !n.supersedes || n.target !== undefined) return null;
    const old = all.find((o) => o.id === n.supersedes);
    if (old) return isInUse(old, list.now) ? `Approving replaces: “${old.content}”` : null;
    return cutOff ? 'Approving replaces a note that is not listed here.' : null;
  };

  /** For a waiting change: the note it is about, as the gateway holds it. */
  const changing = (n: Note) => (isWaiting(n) && n.supersedes && n.target ? n.target : null);

  const card = (n: Note) => (
    <li key={n.id} data-note={n.id} className="ms-principal-card">
      <div className="ms-principal-top">
        <strong>{n.title || 'Note'}</strong>
        {n.state === 'blocked' && <span className="ms-badge ms-badge-warn">Blocked, can only be rejected</span>}
        {n.removes && <span className="ms-badge">Removes an approved note</span>}
        {!n.removes && (replaces(n) || changing(n)) && <span className="ms-badge">Changes an approved note</span>}
        {n.state === 'review' && !n.supersedes && n.conflicts_with.length > 0 && (
          <span className="ms-badge">Has the title of an approved note</span>
        )}
      </div>
      {changing(n) ? (
        noteChange(changing(n)!, n.removes ? null : n)
      ) : (
        <span style={{ whiteSpace: 'pre-wrap' }}>{n.content}</span>
      )}
      {isWaiting(n) && !stillFits(n) && <span className="ms-item-error">{CHANGED_SINCE}</span>}
      <span className="ms-item-sub">
        {cameFrom(n)} · added {day(n.created_at)}
      </span>
      {n.rationale && <span className="ms-item-sub">Why: {n.rationale}</span>}
      {isInUse(n, list?.now ?? 0) && <span className="ms-item-sub">Used in {n.tier === 'personal' ? 'that chat only' : 'all chats'}.</span>}
      {isWaiting(n) && n.state !== 'blocked' && stillFits(n) &&<span className="ms-item-sub">{ifApproved(n)}</span>}
      {privacyWords(n) && <span className="ms-item-sub">{privacyWords(n)}</span>}
      {n.block_reason && <span className="ms-item-error">{n.block_reason}</span>}
      {replaces(n) && <span className="ms-item-sub">{replaces(n)}</span>}
      {isWaiting(n) && n.conflicts_with.length > 0 && (
        <span className="ms-item-error">
          May contradict: {n.conflicts_with.map((id) => `“${contentOf(id) ?? 'a note not listed here'}”`).join(', ')}
        </span>
      )}
      {isExpired(n, list?.now ?? 0) && <span className="ms-item-sub">Its time ran out.</span>}
      {isInUse(n, list?.now ?? 0) && n.expires_at !== null && <span className="ms-item-sub">Used until {day(n.expires_at)}.</span>}
      {isWaiting(n) && (
        <div className="ms-item-right">
          {choices(n).map((choice) => (
            <button
              key={choice.label}
              type="button"
              className="ms-inline-btn"
              disabled={reading || board.running[n.id] !== undefined}
              onClick={() => void decide(n, choice)}
            >
              {choice.label}
            </button>
          ))}
        </div>
      )}
    </li>
  );

  // `partly`: the gateway may hold more of these than it listed.
  const section = (title: string, notes: Note[], none: string, partly = false) => (
    <section className="ms-section" aria-label={title}>
      <h3 className="ms-section-title">
        {title} ({partly ? `${notes.length} listed` : notes.length})
      </h3>
      {notes.length > 0 ? <ul className="ms-principal-list">{notes.map(card)}</ul> : none && <p className="ms-foot-note">{none}</p>}
    </section>
  );

  return (
    <div className="ms-root">
      <div className="ms-section-head">
        <span className="ms-item-sub">
          A note is given to the AI only after you approve it, and only until it expires. When there are many, not all of
          them are sent.
        </span>
        {!refused && (
          <button type="button" className="ms-inline-btn" disabled={reading} onClick={() => void look()}>
            Refresh
          </button>
        )}
      </div>
      {/* Always there, so that what appears in it is announced. */}
      <div role="status">
        {Object.entries(board.running).map(([id, doing]) => (
          <p key={id} className="ms-item-notice">
            {doing}
          </p>
        ))}
        {Object.entries(board.outcomes).map(([id, outcome]) => (
          <p key={id} className={outcome.failed ? 'ms-item-error' : 'ms-item-notice'}>
            {outcome.text}
            {outcome.failed && (
              <button type="button" className="ms-inline-btn" onClick={() => dismiss(id)}>
                Dismiss
              </button>
            )}
          </p>
        ))}
      </div>
      {problem && (
        <div>
          <p role="alert" className="ms-item-error">
            {problem}
          </p>
          {!refused && (
            <button type="button" className="ms-inline-btn" disabled={reading} onClick={() => void look()}>
              Try again
            </button>
          )}
        </div>
      )}
      {!list && reading && <p className="ms-item-sub">Reading…</p>}
      {list && (
        <>
          {cutOff && (
            <p className="ms-foot-note">
              Only {LIST_CAP} notes are listed, waiting ones first. Older approved or expired notes may be missing here.
            </p>
          )}
          {section('Waiting for you', waiting, 'Nothing is waiting for you.')}
          {section('In use', inUse, cutOff ? '' : 'No approved notes are in use.', cutOff)}
          {expired.length > 0 && section('Expired, no longer used', expired, '', cutOff)}
        </>
      )}
    </div>
  );
}
