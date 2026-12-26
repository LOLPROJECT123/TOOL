import { useEffect, useRef, useState } from 'react';
import { EFFORTS } from './autoModel';
import { OFFERED, ONLY_HERE, choiceName, levelName, levelOf, type StoredLevel } from './privacyLevel';
import './RouteCard.css';

/** What `POST /api/model-picker/resolve` answers. */
interface Answer {
  provider: string;
  model_id: string;
  name: string;
  status: string;
  reasons: string[];
  runners_up: { model: { provider: string; model_id: string }; why_not: string }[];
  effort: string;
  privacy_class: string;
}

interface Chat {
  id: string;
  title: string;
  privacy_class?: string;
}

const LIMIT = 600;
const WAIT_MS = 30000;
export const UNREACHED = 'TOOL could not be reached. What you typed is still here.';
export const SLOW =
  'TOOL was slow: nothing came within 30 seconds, and it is not known whether there was an answer. What you typed is still here.';
export const UNREADABLE = "TOOL's answer could not be read. What you typed is still here.";
export const CHATS_UNREAD = 'Your chats could not be read.';

const isText = (v: unknown): v is string => typeof v === 'string';

function readAnswer(data: unknown): Answer | null {
  const d = data as Partial<Answer> | null;
  if (!d || ![d.provider, d.model_id, d.name, d.status, d.effort, d.privacy_class].every(isText)) return null;
  if (!Array.isArray(d.reasons) || !d.reasons.every(isText) || !Array.isArray(d.runners_up)) return null;
  const whole = d.runners_up.every((r) => isText(r?.why_not) && isText(r.model?.provider) && isText(r.model.model_id));
  return whole ? (d as Answer) : null;
}

const HOW: Record<string, string> = {
  chosen: 'Picked',
  pinned: "This chat's pinned model",
  default: 'Kept',
};

const effortName = (effort: string) =>
  EFFORTS.find(([value]) => value === effort)?.[1] ?? (effort === 'auto' ? 'Automatic' : effort);

/**
 * Which model the picker would give one message of a chat set to Automatic,
 * and why. Nothing is sent or saved.
 */
export function RouteCard() {
  const [chats, setChats] = useState<Chat[] | null>(null);
  const [chatsFailed, setChatsFailed] = useState(false);
  const [reload, setReload] = useState(0);
  const [chat, setChat] = useState('');
  const [privacy, setPrivacy] = useState<StoredLevel>('local_only');
  const [prompt, setPrompt] = useState('');
  const [answer, setAnswer] = useState<Answer | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [asking, setAsking] = useState(false);
  // Counts the questions and the edits: an answer to an older one is dropped.
  const latest = useRef(0);

  useEffect(() => {
    let gone = false;
    const stop = new AbortController();
    const timer = window.setTimeout(() => stop.abort(), WAIT_MS);
    const read = async () => {
      try {
        const res = await fetch('/api/sessions', { signal: stop.signal });
        const data: unknown = await res.json();
        if (gone) return;
        if (!res.ok || !Array.isArray(data)) throw new Error();
        setChats(data as Chat[]);
        setChatsFailed(false);
      } catch {
        if (!gone) setChatsFailed(true);
      } finally {
        window.clearTimeout(timer);
      }
    };
    void read();
    return () => {
      gone = true;
      window.clearTimeout(timer);
    };
  }, [reload]);

  /** What was asked has changed, so an answer to it no longer applies. */
  const edited = () => {
    latest.current += 1;
    setAnswer(null);
    setProblem(null);
    setAsking(false);
  };

  const ready = !asking && chat !== '' && prompt.trim() !== '';

  const explain = async () => {
    if (!ready) return;
    const mine = ++latest.current;
    setAnswer(null);
    setProblem(null);
    setAsking(true);
    const stop = new AbortController();
    const timer = window.setTimeout(() => stop.abort(), WAIT_MS);
    let got: Answer | null = null;
    let why: string | null = null;
    try {
      const res = await fetch('/api/model-picker/resolve', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ session_id: chat, privacy_class: privacy, prompt, explain: true }),
        signal: stop.signal,
      });
      const data = (await res.json().catch(() => null)) as { error?: unknown } | null;
      if (res.ok) got = readAnswer(data);
      if (!got) why = !res.ok && isText(data?.error) ? data.error.slice(0, LIMIT) : UNREADABLE;
    } catch {
      why = UNREACHED;
    } finally {
      window.clearTimeout(timer);
    }
    // Also where the time ran out while the answer's body was being read.
    if (!got && stop.signal.aborted) why = SLOW;
    if (mine !== latest.current) return;
    setAnswer(got);
    setProblem(why);
    setAsking(false);
  };

  return (
    <div className="card route-card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h2 className="card-title">Which model would be picked, and why</h2>
      </div>
      <p className="muted-sm">
        For a chat set to Automatic. Nothing is sent or saved. Turn on Automatic for a chat in the model list beside the message
        box.
      </p>
      <div className="input-row">
        <select
          className="select-pill"
          aria-label="Chat"
          value={chat}
          onChange={(e) => {
            setChat(e.target.value);
            // The chat's own level; Local Only where it is not known.
            setPrivacy(levelOf(chats?.find((c) => c.id === e.target.value)?.privacy_class));
            edited();
          }}
        >
          <option value="">Choose a chat</option>
          {(chats ?? []).map((c) => (
            <option key={c.id} value={c.id}>{c.title}</option>
          ))}
        </select>
        <input
          className="text-input"
          aria-label="Message to explain"
          value={prompt}
          onChange={(e) => {
            setPrompt(e.target.value);
            edited();
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.nativeEvent?.isComposing) void explain();
          }}
          placeholder="Type a message to see which model it would get…"
        />
        <select
          className="select-pill"
          aria-label="Privacy level"
          value={privacy}
          onChange={(e) => {
            setPrivacy(e.target.value as StoredLevel);
            edited();
          }}
        >
          {/* A level that is not offered shows only for a chat that has it. */}
          {(privacy === 'fleet' ? [...OFFERED, privacy] : OFFERED).map((level) => (
            <option key={level} value={level}>{choiceName(level, 'API Allowed')}</option>
          ))}
        </select>
        <button type="button" className="btn primary" onClick={() => void explain()} aria-disabled={!ready}>
          {asking ? 'Asking…' : 'Explain choice'}
        </button>
      </div>
      {privacy === 'local_only' && <p className="muted-sm">{ONLY_HERE} The lock is in Settings, Privacy.</p>}
      {chatsFailed && (
        <p role="alert" style={{ fontSize: 13 }}>
          {CHATS_UNREAD}{' '}
          <button
            type="button"
            className="btn sm"
            onClick={() => {
              setChatsFailed(false);
              setReload((n) => n + 1);
            }}
          >
            Try again
          </button>
        </p>
      )}
      {chats === null && !chatsFailed && <p className="muted-sm">Reading your chats…</p>}
      {chats?.length === 0 && <p className="muted-sm">There are no chats yet.</p>}
      <div role="status" aria-live="polite" style={{ overflowWrap: 'anywhere' }}>
        {problem && <p style={{ margin: '10px 0 0', fontSize: 13.5 }}>{problem}</p>}
        {answer && (
          <div style={{ marginTop: 14, paddingTop: 12, borderTop: '1px solid var(--border)' }}>
            <p style={{ margin: '0 0 6px', fontWeight: 600 }}>
              {HOW[answer.status] ?? 'Picked'}: {answer.name} ({answer.provider})
            </p>
            <ul style={{ margin: '0 0 6px', fontSize: 13.5 }}>
              {answer.reasons.map((reason, i) => (
                <li key={i}>{reason.slice(0, LIMIT)}</li>
              ))}
            </ul>
            <p className="muted-sm">
              Effort used: {effortName(answer.effort)}. Privacy level used: {levelName(answer.privacy_class)}.
            </p>
            {answer.runners_up.length > 0 && (
              <>
                <p style={{ margin: '8px 0 4px', fontSize: 13 }}>Not picked (the answer names at most two):</p>
                <ul style={{ margin: 0, fontSize: 13 }}>
                  {answer.runners_up.map((r) => (
                    <li key={`${r.model.provider}:${r.model.model_id}`}>
                      {r.model.model_id} ({r.model.provider}): {r.why_not.slice(0, LIMIT)}
                    </li>
                  ))}
                </ul>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
