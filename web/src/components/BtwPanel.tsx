import React, { useEffect, useRef, useState } from 'react';
import { formatBtwCost, isSideAnswer } from './coreHelpers';
import { isStoppedReply, NOTHING_SENT, Run, stopFailed, stoppedNote } from '../stops';

// Side questions (/btw, #110): asked about a chat without changing it. Answers
// are shown as plain text with the recorded data they were given.

interface Piece {
  id: string;
  source: string;
  at: string;
  available: boolean;
  text: string;
}

interface Item {
  id: string;
  question: string;
  answer: string;
  backed: boolean;
  note: string | null;
  unknown_citations: string[];
  snapshot: Piece[];
  provider: string;
  model: string;
  residency: string;
  cost_usd: number;
  cost_source: string;
  saved?: boolean;
  save_note?: string | null;
}

export interface BtwModel {
  provider: string;
  model_id: string;
  label: string;
  residency: string;
  endpoint?: string;
}

interface Props {
  sessionId: string;
  /** Asked once when the panel opens from "/btw <question>". */
  question: string;
  onAsked: () => void;
  models: BtwModel[];
  /** The composer's model: used when it is a local engine. */
  current: BtwModel;
  /** The composer's model, checked as the chat checks it before sending. */
  checkCurrent: (sessionId: string) => Promise<{ model: BtwModel } | { error: string }>;
  privacyClass: string;
  onClose: () => void;
  onAddToChat: (text: string) => void;
}

const LOCAL_ENGINES = ['ollama', 'llamacpp', 'lmstudio', 'vllm', 'basalt', 'magnitude'];
// A model taken from the picker carries no residency label.
const isLocal = (m: BtwModel) => LOCAL_ENGINES.includes(m.provider) && (m.residency === 'Local' || m.residency === '');
const keyOf = (m: BtwModel) => `${m.provider}::${m.model_id}`;

export const BtwPanel: React.FC<Props> = ({
  sessionId,
  question,
  onAsked,
  models,
  current,
  checkCurrent,
  privacyClass,
  onClose,
  onAddToChat,
}) => {
  const [draft, setDraft] = useState(question);
  const [choice, setChoice] = useState('');
  const [quote, setQuote] = useState<{ key: string; label: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  // The question being answered, and whether it went to a paid model.
  const running = useRef<{ run: Run; paid: boolean } | null>(null);
  const [items, setItems] = useState<Item[]>([]);
  const [limit, setLimit] = useState(20);
  const [shown, setShown] = useState<string | null>(null);
  const askedSessionRef = useRef(sessionId);
  const inFlightSessionRef = useRef<string | null>(null);
  const privacyRef = useRef(privacyClass);
  const mountedRef = useRef(true);
  const lastAutoQuestionRef = useRef('');
  const openerRef = useRef<HTMLElement | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    privacyRef.current = privacyClass;
  }, [privacyClass]);

  useEffect(() => {
    mountedRef.current = true;
    openerRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    input.current?.focus();
    return () => {
      mountedRef.current = false;
      if (openerRef.current?.isConnected) openerRef.current.focus();
    };
  }, []);

  const paidAllowed = privacyClass === 'api_ok';
  const paidModels = models.filter((m) => !isLocal(m) && m.provider !== 'local_builtin');
  const paid = paidAllowed ? paidModels.find((m) => keyOf(m) === choice) : undefined;

  const body = (text: string, model: BtwModel | undefined, sid: string = sessionId) => ({
    session_id: sid,
    question: text,
    privacy_class: privacyClass,
    // With neither, the gateway picks the chat's or the utility local model.
    ...(model ? { provider: model.provider, model_id: model.model_id, endpoint: model.endpoint } : {}),
  });
  const post = (path: string, payload: object, extra?: Record<string, string>) =>
    fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json', ...extra }, body: JSON.stringify(payload) });

  // The typed question stays, and a paid model has to be picked again.
  const showStopped = (text: string) => {
    // A stop that could not be confirmed earlier is no longer the news.
    setError(null);
    setNote(text);
    setChoice('');
    input.current?.focus();
  };

  // The question that was on its way is over for this panel.
  const release = () => {
    running.current = null;
    inFlightSessionRef.current = null;
    setBusy(false);
    setStopping(false);
  };

  const stop = async () => {
    const current = running.current;
    if (!current) return;
    setError(null);
    const result = await current.run.stop(() => setStopping(true));
    if (result === null || !mountedRef.current || running.current !== current) return;
    if (result === 'unsent' || result === 'stopped') {
      release();
      showStopped(result === 'unsent' ? NOTHING_SENT : stoppedNote(current.paid));
      return;
    }
    setStopping(false);
    if (result === 'failed') setError(stopFailed(current.paid));
  };

  const ask = async (text: string, picked: BtwModel | undefined) => {
    const askedSid = askedSessionRef.current;
    if (!text.trim() || inFlightSessionRef.current === askedSid) return;
    if (picked && privacyRef.current !== 'api_ok') {
      setChoice('');
      setQuote(null);
      setError('Paid models are not allowed by the current privacy setting.');
      return;
    }
    inFlightSessionRef.current = askedSid;
    const run = new Run();
    running.current = { run, paid: Boolean(picked) };
    setBusy(true);
    setError(null);
    setNote(null);
    input.current?.focus();
    // Once it has left, a lost connection does not say what became of it.
    let sent = false;
    try {
      let model = picked;
      if (!model) {
        const checked = await checkCurrent(askedSid);
        if (!mountedRef.current || askedSessionRef.current !== askedSid) return;
        // Stopped before it was sent.
        if (run.over) return;
        if ('error' in checked) {
          setError(checked.error);
          return;
        }
        if (isLocal(checked.model)) model = checked.model;
      } else if (privacyRef.current !== 'api_ok') {
        setChoice('');
        setQuote(null);
        setError('Paid models are not allowed by the current privacy setting.');
        return;
      }
      sent = true;
      const res = await post('/api/btw/ask', { ...body(text, model, askedSid), allow_paid: Boolean(picked) }, run.headers());
      const data = await res.json().catch(() => ({}));
      if (!mountedRef.current || askedSessionRef.current !== askedSid || run.over) return;
      if (isStoppedReply(res.status, data)) {
        showStopped(stoppedNote(Boolean(picked)));
        return;
      }
      if (!res.ok) {
        setError(data.error ?? `The question was not answered (${res.status}).`);
        return;
      }
      if (!isSideAnswer(data)) {
        setError(`TOOL could not read the answer.${picked ? ' The paid model may still have charged for it.' : ''}`);
        return;
      }
      setError(null);
      setItems((prev) => [data as Item, ...prev.filter((i) => i.id !== data.id)].slice(0, limit));
      setDraft('');
      // A paid model is picked for one question only.
      setChoice('');
    } catch {
      if (mountedRef.current && askedSessionRef.current === askedSid && !run.over) {
        setError(
          sent
            ? "Could not reach the gateway, so TOOL can't tell whether the question was answered. A paid model may still bill it."
            : 'Could not reach the gateway. The question was not answered.',
        );
      }
    } finally {
      run.finish();
      // Not after a stop or a change of chat: a newer question may be running.
      if (running.current?.run === run) release();
    }
  };

  useEffect(() => {
    if (askedSessionRef.current !== sessionId) {
      askedSessionRef.current = sessionId;
      running.current = null;
      inFlightSessionRef.current = null;
      setStopping(false);
      setNote(null);
      setItems([]);
      setShown(null);
      setError(null);
      setQuote(null);
      setDraft(question);
      setChoice('');
      setBusy(false);
      setLimit(20);
    }
    let stale = false;
    fetch(`/api/btw/history/${encodeURIComponent(sessionId)}`)
      .then(async (res) => {
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.error);
        if (stale || !mountedRef.current || askedSessionRef.current !== sessionId) return;
        setLimit(typeof data.shown_limit === 'number' ? data.shown_limit : 20);
        if (!Array.isArray(data.items) || !data.items.every(isSideAnswer)) throw new Error('unreadable');
        const historyItems = data.items as Item[];
        // Keep an answer that arrived while the history was loading.
        setItems((prev) => [...prev, ...historyItems.filter((i) => !prev.some((p) => p.id === i.id))]);
      })
      .catch(() => {
        if (!stale && mountedRef.current && askedSessionRef.current === sessionId) {
          setError('Could not load earlier side questions.');
        }
      });
    return () => {
      stale = true;
    };
    // Reset only when switching sessions; `question` changes are handled below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId]);

  useEffect(() => {
    if (!question) {
      lastAutoQuestionRef.current = '';
      return;
    }
    const autoKey = `${sessionId}::${question}`;
    if (autoKey === lastAutoQuestionRef.current) return;
    lastAutoQuestionRef.current = autoKey;
    onAsked();
    setDraft(question);
    void ask(question, undefined);
    // Re-runs when a new /btw question arrives or the session changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [question, sessionId]);

  // Clear paid selection whenever privacy does not explicitly allow paid API calls.
  useEffect(() => {
    if (!paidAllowed && choice !== '') {
      setChoice('');
      setQuote(null);
    }
  }, [paidAllowed, choice]);

  // Name and cost of a paid model, before it can be asked.
  useEffect(() => {
    setQuote(null);
    if (!paid || !paidAllowed) return;
    let stale = false;
    const sid = sessionId;
    const timer = window.setTimeout(() => {
      post('/api/btw/quote', body(draft, paid, sid))
        .then(async (res) => {
          const data = await res.json().catch(() => ({}));
          if (stale || !mountedRef.current || askedSessionRef.current !== sid) return;
          if (!res.ok) {
            setError(data.error ?? `No cost estimate (${res.status}).`);
            return;
          }
          setError(null);
          setQuote({ key: keyOf(paid), label: data.cost_label });
        })
        .catch(() => {
          if (!stale && mountedRef.current && askedSessionRef.current === sid) {
            setError('Could not get a cost estimate.');
          }
        });
    }, 400);
    return () => {
      stale = true;
      window.clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [choice, draft, privacyClass, sessionId]);

  const canAsk = !busy && draft.trim() !== '' && (!paid || quote?.key === choice);

  const addSummary = (item: Item) => {
    const mark = item.backed ? '' : ', not backed by recorded data';
    onAddToChat(`Side question: ${item.question}\nAnswer (${item.model}${mark}): ${item.answer.slice(0, 1500)}`);
  };

  return (
    <section
      className="card"
      aria-label="Side question"
      style={{ maxHeight: '45vh', overflowY: 'auto', marginBottom: 8 }}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && !e.nativeEvent.isComposing && e.keyCode !== 229) onClose();
      }}
    >
      <div className="card-header">
        <h3 className="card-title">Side question</h3>
        <button type="button" className="btn sm" onClick={onClose}>
          Close
        </button>
      </div>
      <p className="muted-sm">The chat is not changed. The model gets a copy of its recorded data and no tools.</p>
      <textarea
        ref={input}
        className="text-input"
        aria-label="Your side question"
        placeholder="Ask about this chat"
        maxLength={2000}
        rows={2}
        style={{ width: '100%', boxSizing: 'border-box' }}
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            if (canAsk) void ask(draft, paid);
          }
        }}
      />
      <div className="control-group" style={{ flexWrap: 'wrap', marginTop: 6 }}>
        <select
          className="select-pill"
          aria-label="Model for this side question"
          value={choice}
          onChange={(e) => {
            setError(null);
            setChoice(e.target.value);
          }}
          style={{ maxWidth: '100%' }}
        >
          <option value="">{isLocal(current) ? `Local: ${current.label}` : 'My local model'}</option>
          {paidModels.map((m) => (
            <option key={keyOf(m)} value={keyOf(m)} disabled={!paidAllowed}>
              Paid: {m.label}
            </option>
          ))}
        </select>
        {busy ? (
          <button
            key="stop"
            type="button"
            className="btn sm"
            style={{ minHeight: 44, minWidth: 44 }}
            disabled={stopping}
            // The second click of a double click on Ask lands here.
            onClick={(e) => {
              if (e.detail < 2) void stop();
            }}
          >
            {stopping ? 'Stopping…' : 'Stop'}
          </button>
        ) : (
          <button
            key="ask"
            type="button"
            className="btn sm primary"
            disabled={!canAsk}
            style={{ overflowWrap: 'anywhere', maxWidth: '100%' }}
            onClick={() => void ask(draft, paid)}
          >
            {paid ? `Ask ${paid.model_id} for this question` : 'Ask'}
          </button>
        )}
      </div>
      {paid && (
        <p className="muted-sm" style={{ overflowWrap: 'anywhere', maxWidth: '100%' }}>
          {paid.provider} {paid.model_id}: {quote?.key === choice ? quote.label : 'getting the cost…'}
        </p>
      )}
      <div role="status" aria-live="polite">
        {busy && <p className="muted-sm">{stopping ? 'Stopping…' : 'Answering…'}</p>}
        {note && <p className="muted-sm">{note}</p>}
      </div>
      {/* Always here, so that a refusal is announced when it arrives. */}
      <div role="alert">
        {error && <p style={{ color: 'var(--danger-text)', overflowWrap: 'anywhere' }}>{error}</p>}
      </div>
      {items.map((item) => {
        const formattedCost = formatBtwCost(item.cost_usd);
        const unknownCitations = item.unknown_citations ?? [];
        const snapshot = item.snapshot ?? [];
        const costSourceLabel = (item.cost_source ?? 'unknown').replaceAll('_', ' ');
        return (
          <article key={item.id} style={{ borderTop: '1px solid var(--border)', paddingTop: 8, marginTop: 8 }}>
            <strong style={{ overflowWrap: 'anywhere' }}>{item.question}</strong>
            <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{item.answer}</div>
            {!item.backed && (
              <p style={{ color: 'var(--warn-text)' }}>
                {item.note}
                {unknownCitations.length > 0 && ` (cited ${unknownCitations.join(', ')})`}
              </p>
            )}
            {item.saved === false && <p style={{ color: 'var(--warn-text)' }}>{item.save_note}</p>}
            <p className="muted-sm" style={{ overflowWrap: 'anywhere' }}>
              {item.provider} {item.model} · {item.residency}
              {formattedCost !== null ? ` · $${formattedCost}` : ''} ({costSourceLabel})
            </p>
            <div className="control-group" style={{ flexWrap: 'wrap' }}>
              <button
                type="button"
                className="btn sm"
                aria-expanded={shown === item.id}
                onClick={() => setShown(shown === item.id ? null : item.id)}
              >
                {shown === item.id ? 'Hide recorded data' : 'Show recorded data'}
              </button>
              <button type="button" className="btn sm" onClick={() => addSummary(item)}>
                Add summary to chat
              </button>
            </div>
            {shown === item.id && (
              <ul style={{ paddingLeft: 16 }}>
                {snapshot.map((p) => (
                  <li key={p.id} style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                    <strong>[{p.id}]</strong> {p.source}, {p.at}
                    <div>{p.text}</div>
                  </li>
                ))}
              </ul>
            )}
          </article>
        );
      })}
      {items.length > 0 && <p className="muted-sm">Showing the last {limit}.</p>}
    </section>
  );
};
