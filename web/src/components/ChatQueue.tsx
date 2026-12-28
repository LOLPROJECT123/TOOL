import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { UNCONFIRMED_ADD, isQueueList, reorderWaitingItems } from './coreHelpers';

// Messages typed while a reply is being written (#110). The gateway holds the
// queue and sends from it; this only shows it and asks for changes.

export type SendMode = 'queue' | 'interrupt' | 'send_now';

export interface QueuedModel {
  provider: string;
  model_id: string;
  endpoint?: string;
  privacy_class: string;
  explanation_level: string;
}

interface Item {
  id: string;
  state: 'queued' | 'sending' | 'unsure';
  text: string;
  provider: string;
  model_id: string;
  note: string | null;
  changed: string | null;
}

interface View {
  items: Item[];
  paused: string | null;
  running: boolean;
  waiting_for_you: boolean;
  /** The gateway could not check for a question, so it holds the queue. */
  questions_unchecked?: boolean;
}

const NO_STEERING =
  "This reply can't be steered midway. TOOL keeps what is written and continues with your message.";

const UNREADABLE = 'TOOL could not read the list of waiting messages.';
const LOST = 'Could not reach the gateway about the waiting messages.';
// After these, what was read before is taken off. Only signing in again can be
// followed by another look.
const SIGNED_OUT = 'The waiting messages cannot be read: this browser is not signed in. Sign in again.';
const NOT_ALLOWED = 'The waiting messages cannot be read: you are not allowed to see them.';

const newKey =() => `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;

interface Options {
  sessionId: string | null;
  /** This tab is already reading a reply. */
  watching: boolean;
  /** The model picked in the composer now, to show when a chip differs. */
  currentModel: string;
  /** The gateway sent something: reload the chat and watch the reply. */
  onSent: (sessionId: string) => void;
}

export function useChatQueue({ sessionId, watching, currentModel, onSent }: Options) {
  const [loaded, setLoaded] = useState<{ sid: string; view: View } | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Apart from `error`, so that the next good look clears it and nothing else.
  const [unreadable, setUnreadable] = useState<string | null>(null);
  // `from` is the text the edit began from; `n` tells one opening from the next.
  const [editing, setEditing] = useState<{ id: string; n: number; text: string; from: string } | null>(null);
  // The edit as it is now, for a save that has been waiting on the gateway.
  const openEdit = useRef(editing);
  const opened = useRef(0);
  const saving = useRef(false);
  const [asked, setAsked] = useState(false);
  const view = loaded && loaded.sid === sessionId ? loaded.view : null;
  const seen = useRef<{ sid: string; ids: string[] }>({ sid: '', ids: [] });
  const deletedIds = useRef<Set<string>>(new Set());
  const sent = useRef(onSent);
  const retry = useRef<{ of: string; key: string } | null>(null);
  const panelRef = useRef<HTMLElement>(null);
  const mountedRef = useRef(true);
  const sessionRef = useRef(sessionId);
  const inFlightMutationsRef = useRef(0);
  const mutationEpochRef = useRef(0);
  const latestMutSeqRef = useRef(0);
  const pollSeqRef = useRef(0);
  /** Numbers the looks, so that only the newest one of the open visit is said. */
  const looks = useRef(0);
  useEffect(() => {
    sent.current = onSent;
    openEdit.current = editing;
  });
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  useEffect(() => {
    sessionRef.current = sessionId;
    setEditing(null);
    setAsked(false);
    deletedIds.current.clear();
  }, [sessionId]);

  const call = useCallback(
    async (sid: string, tail: string, method = 'GET', body?: unknown, deleted?: string[]): Promise<string | null> => {
      const isMutation = method !== 'GET';
      const mutSeq = isMutation ? ++latestMutSeqRef.current : 0;
      const epochBefore = mutationEpochRef.current;
      const pollSeq = isMutation ? 0 : ++pollSeqRef.current;
      if (isMutation) inFlightMutationsRef.current += 1;
      try {
        const res = await fetch(`/api/chat-queue/${encodeURIComponent(sid)}${tail}`, {
          method,
          headers: body ? { 'Content-Type': 'application/json' } : undefined,
          body: body ? JSON.stringify(body) : undefined,
        });
        const data = await res.json().catch(() => ({}));
        if (!isMutation && (res.status === 401 || res.status === 403)) {
          if (mountedRef.current && sessionRef.current === sid) setLoaded(null);
          return res.status === 401 ? SIGNED_OUT : NOT_ALLOWED;
        }
        if (!res.ok) return data.error ?? `The message queue request failed (${res.status}).`;
        const readable = isQueueList(data);
        if (mountedRef.current && sessionRef.current === sid) {
          if (isMutation) {
            if (mutSeq === latestMutSeqRef.current) {
              if (deleted && deleted.length > 0) {
                for (const id of deleted) deletedIds.current.add(id);
              }
              if (readable) setLoaded({ sid, view: data as View });
            }
          } else if (
            readable &&
            inFlightMutationsRef.current === 0 &&
            mutationEpochRef.current === epochBefore &&
            pollSeq === pollSeqRef.current
          ) {
            setLoaded({ sid, view: data as View });
          }
        }
        return readable ? null : UNREADABLE;
      } catch {
        return LOST;
      } finally {
        if (isMutation) {
          inFlightMutationsRef.current -= 1;
          mutationEpochRef.current += 1;
        }
      }
    },
    [],
  );

  // Any failed look is said: without it a list never read is just not shown.
  const look = async (sid: string) => {
    const mine = ++looks.current;
    const problem = await call(sid, '');
    if (mine === looks.current) setUnreadable(problem);
  };

  // Look again while there is something to watch, chained so slow responses never overlap.
  const busy = watching || asked || !!view?.items.length;
  useEffect(() => {
    if (!sessionId) return;
    setError(null);
    setUnreadable(null);
    let stopped = false;
    let timer: number | undefined;
    const tick = async () => {
      await look(sessionId);
      if (!stopped && busy) {
        timer = window.setTimeout(() => void tick(), 1000);
      }
    };
    void tick();
    return () => {
      stopped = true;
      // A look of the visit left behind, also one begun by "Try again".
      looks.current++;
      window.clearTimeout(timer);
    };
  }, [sessionId, busy, watching, call]);

  useEffect(() => {
    if (!view || !sessionId) return;
    const ids = view.items.filter((i) => i.state === 'queued').map((i) => i.id);
    const before = seen.current;
    if (watching) {
      const merged = before.sid === sessionId ? [...new Set([...before.ids, ...ids])] : ids;
      seen.current = { sid: sessionId, ids: merged };
      return;
    }
    seen.current = { sid: sessionId, ids };
    const left =
      before.sid === sessionId &&
      before.ids.some((id) => !ids.includes(id) && !deletedIds.current.has(id));
    for (const id of Array.from(deletedIds.current)) {
      if (!ids.includes(id)) deletedIds.current.delete(id);
    }
    if (left || view.running) sent.current(sessionId);
  }, [view, sessionId, watching]);

  /** Put a message in the queue. Returns a plain message when it was not added. */
  const add = async (sid: string, mode: SendMode, text: string, model: QueuedModel) => {
    // Trying the same message again reuses its key, so it is added once.
    const of = JSON.stringify([sid, text]);
    if (retry.current?.of !== of) retry.current = { of, key: newKey() };
    const problem = await call(sid, '/items', 'POST', { ...model, text, mode, client_key: retry.current.key });
    if (!problem) retry.current = null;
    return problem === LOST || problem === UNREADABLE ? UNCONFIRMED_ADD : problem;
  };

  const act = async (tail: string, method: string, body?: unknown, deleted?: string[]) => {
    if (!sessionId) return false;
    const problem = await call(sessionId, tail, method, body, deleted);
    setError(problem);
    return !problem;
  };

  const move = (waitingIndex: number, step: -1 | 1) => {
    const ids = reorderWaitingItems(view?.items ?? [], waitingIndex, step);
    if (ids) void act('/order', 'POST', { ids });
  };

  const save = async () => {
    // One at a time, so that a second press does not take the first for another's change.
    if (!editing || !sessionId || saving.current) return;
    saving.current = true;
    const { id, n } = editing;
    try {
      // The text may have been changed elsewhere since the edit began: read it now.
      let fresh: View | null = null;
      try {
        const res = await fetch(`/api/chat-queue/${encodeURIComponent(sessionId)}`);
        const data: unknown = await res.json();
        if (res.ok && isQueueList(data)) fresh = data as View;
      } catch {
        // said below
      }
      // Cancelled, or the chat was left, while reading.
      const edit = openEdit.current;
      if (sessionRef.current !== sessionId || !edit || edit.n !== n) return;
      if (!fresh) {
        setError('The stored text could not be read, so nothing was saved.');
        return;
      }
      const now = fresh.items.find((item) => item.id === id);
      if (!now) {
        setError('This message is no longer waiting, so nothing was saved.');
        return;
      }
      // Stored as typed already, as after a save whose answer was lost.
      if (now.text === edit.text.trim()) {
        setError(null);
        setEditing(null);
        void look(sessionId);
        return;
      }
      if (now.text !== edit.from) {
        // Saving once more, with that said, replaces it.
        setEditing((e) => e && { ...e, from: now.text });
        setError(`This message was changed elsewhere to “${now.text}”. Nothing was saved: save again to replace it.`);
        return;
      }
      if (await act(`/items/${encodeURIComponent(id)}`, 'PUT', { text: edit.text })) {
        // What was typed while it was being saved stays in the box.
        setEditing((e) => (e?.n !== n ? e : e.text === edit.text ? null : { ...e, from: edit.text.trim() }));
      }
    } finally {
      saving.current = false;
    }
  };

  /** `/queue`: show the list, even when it is empty. */
  const show = () => {
    setAsked(true);
    window.setTimeout(() => panelRef.current?.focus(), 0);
  };

  const items = view?.items ?? [];
  const waiting = items.filter((i) => i.state !== 'sending');
  const problem = error ?? unreadable;
  const panel = sessionId && (waiting.length > 0 || asked || problem) && (
    <section
      ref={panelRef}
      tabIndex={-1}
      aria-label="Waiting messages"
      style={{ marginBottom: 8, maxHeight: '35vh', overflow: 'auto' }}
    >
      <div className="control-group" style={{ flexWrap: 'wrap', gap: 8 }}>
        <strong>Waiting messages{view ? ` (${waiting.length})` : ''}</strong>
        {view?.paused && <span role="status">Paused. {view.paused}</span>}
        {view?.paused && waiting.length > 0 && (
          <button type="button" className="btn sm primary" onClick={() => void act('/continue', 'POST')}>
            Continue
          </button>
        )}
        {view?.waiting_for_you && (
          <span role="status">
            {view.questions_unchecked
              ? 'Could not check whether a question is waiting for you. Messages wait until it can be checked.'
              : 'Waiting for your answer before sending more.'}
          </span>
        )}
        {waiting.length > 0 && (
          <button
            type="button"
            className="btn sm"
            // The gateway would also remove messages that were never shown here.
            disabled={!!unreadable}
            onClick={() => void act('', 'DELETE', undefined, waiting.map((item) => item.id))}
          >
            Remove all
          </button>
        )}
        {asked && (
          <button type="button" className="btn sm" onClick={() => setAsked(false)}>
            Close
          </button>
        )}
      </div>
      {problem && (
        <div role="alert" style={{ color: 'var(--danger-text)' }}>
          {problem}
          {unreadable && waiting.length > 0 && ' What is shown is from the last time it was read.'}{' '}
          {unreadable && unreadable !== NOT_ALLOWED && (
            <button type="button" className="btn sm" onClick={() => void look(sessionId)}>
              Try again
            </button>
          )}
        </div>
      )}
      {view && !unreadable && waiting.length === 0 && <p>Nothing is waiting in this chat.</p>}
      <ol style={{ listStyle: 'none', padding: 0, margin: '6px 0 0' }}>
        {waiting.map((item, i) => {
          const name = `waiting message ${i + 1}`;
          const encodedId = encodeURIComponent(item.id);
          return (
            <li
              key={item.id}
              style={{ border: '1px solid var(--border, #ccc)', borderRadius: 12, padding: '6px 10px', marginBottom: 6 }}
            >
              {editing?.id === item.id ? (
                <textarea
                  aria-label={`Edit ${name}`}
                  autoFocus
                  value={editing.text}
                  style={{ width: '100%' }}
                  onChange={(e) => setEditing({ ...editing, text: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                    if (e.key === 'Escape') setEditing(null);
                    if (e.key === 'Enter' && !e.shiftKey) {
                      e.preventDefault();
                      void save();
                    }
                  }}
                />
              ) : (
                <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', maxHeight: '4.5em', overflow: 'auto' }}>
                  {item.text}
                </div>
              )}
              {item.note && <div style={{ color: 'var(--danger-text)' }}>{item.note}</div>}
              {item.changed && <div>{item.changed}</div>}
              {item.model_id !== currentModel && <div>Will be sent to {item.model_id}, as picked when queued.</div>}
              <div className="control-group" style={{ flexWrap: 'wrap', gap: 6, marginTop: 4 }}>
                {item.state === 'unsure' ? (
                  <button
                    type="button"
                    className="btn sm"
                    aria-label={`Send ${name} again`}
                    onClick={() => void act(`/items/${encodedId}/resend`, 'POST')}
                  >
                    Send again
                  </button>
                ) : editing?.id === item.id ? (
                  <>
                    <button type="button" className="btn sm primary" onClick={() => void save()}>
                      Save
                    </button>
                    <button type="button" className="btn sm" onClick={() => setEditing(null)}>
                      Cancel
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      type="button"
                      className="btn sm"
                      aria-label={`Edit ${name}`}
                      onClick={() => setEditing({ id: item.id, n: ++opened.current, text: item.text, from: item.text })}
                    >
                      Edit
                    </button>
                    <button type="button" className="btn sm" aria-label={`Move ${name} up`} disabled={i === 0} onClick={() => move(i, -1)}>
                      Up
                    </button>
                    <button
                      type="button"
                      className="btn sm"
                      aria-label={`Move ${name} down`}
                      disabled={i === waiting.length - 1}
                      onClick={() => move(i, 1)}
                    >
                      Down
                    </button>
                    <button
                      type="button"
                      className="btn sm"
                      aria-label={`Send ${name} now`}
                      title={NO_STEERING}
                      onClick={() => void act(`/items/${encodedId}/now`, 'POST', { mode: 'send_now' })}
                    >
                      Send now
                    </button>
                  </>
                )}
                <button
                  type="button"
                  className="btn sm"
                  aria-label={`Remove ${name}`}
                  onClick={() => void act(`/items/${encodedId}`, 'DELETE', undefined, [item.id])}
                >
                  Remove
                </button>
              </div>
            </li>
          );
        })}
      </ol>
    </section>
  );

  return { panel, add, show };
}

/** Ctrl or Cmd+Enter interrupts, Alt+Enter sends now; plain Enter queues. */
export const sendModeOf = (e: { ctrlKey: boolean; metaKey: boolean; altKey: boolean }): SendMode =>
  e.ctrlKey || e.metaKey ? 'interrupt' : e.altKey ? 'send_now' : 'queue';

/** The three ways to send while a reply is being written. */
export function SendChoices({ disabled, onSend }: { disabled: boolean; onSend: (mode: SendMode) => void }) {
  const sendNowNoteId = useId();
  return (
    <div className="control-group" role="group" aria-label="Send while a reply is written" style={{ flexWrap: 'wrap', gap: 6 }}>
      <button type="button" className="btn sm primary" disabled={disabled} onClick={() => onSend('queue')}>
        Queue <kbd>Enter</kbd>
      </button>
      <button type="button" className="btn sm" disabled={disabled} onClick={() => onSend('interrupt')}>
        Interrupt and send <kbd>Ctrl/⌘+Enter</kbd>
      </button>
      <button
        type="button"
        className="btn sm"
        disabled={disabled}
        title={NO_STEERING}
        aria-describedby={sendNowNoteId}
        onClick={() => onSend('send_now')}
      >
        Send now <kbd>Alt+Enter</kbd>
      </button>
      <small id={sendNowNoteId}>Send now: {NO_STEERING}</small>
    </div>
  );
}
