import React, { useEffect, useRef, useState } from 'react';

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
  const [items, setItems] = useState<Item[]>([]);
  const [limit, setLimit] = useState(20);
  const [shown, setShown] = useState<string | null>(null);
  const asked = useRef(false);
  const input = useRef<HTMLTextAreaElement>(null);

  const paidModels = models.filter((m) => !isLocal(m) && m.provider !== 'local_builtin');
  const paid = paidModels.find((m) => keyOf(m) === choice);

  const body = (text: string, model: BtwModel | undefined) => ({
    session_id: sessionId,
    question: text,
    privacy_class: privacyClass,
    // With neither, the gateway picks the chat's or the utility local model.
    ...(model ? { provider: model.provider, model_id: model.model_id, endpoint: model.endpoint } : {}),
  });
  const post = (path: string, payload: object) =>
    fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload) });

  const ask = async (text: string, picked: BtwModel | undefined) => {
    if (!text.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      let model = picked;
      if (!model) {
        const checked = await checkCurrent(sessionId);
        if ('error' in checked) {
          setError(checked.error);
          return;
        }
        if (isLocal(checked.model)) model = checked.model;
      }
      const res = await post('/api/btw/ask', {
        ...body(text, model),
        allow_paid: Boolean(picked),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        setError(data.error ?? `The question was not answered (${res.status}).`);
        return;
      }
      setItems((prev) => [data as Item, ...prev.filter((i) => i.id !== data.id)].slice(0, limit));
      setDraft('');
      // A paid model is picked for one question only.
      setChoice('');
    } catch {
      setError('Could not reach the gateway. The question was not answered.');
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    input.current?.focus();
    let stale = false;
    fetch(`/api/btw/history/${encodeURIComponent(sessionId)}`)
      .then(async (res) => {
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.error);
        if (stale) return;
        setLimit(data.shown_limit ?? 20);
        // Keep an answer that arrived while the history was loading.
        setItems((prev) => [...prev, ...(data.items as Item[]).filter((i) => !prev.some((p) => p.id === i.id))]);
      })
      .catch(() => {
        if (!stale) setError('Could not load earlier side questions.');
      });
    return () => {
      stale = true;
    };
  }, [sessionId]);

  useEffect(() => {
    if (!question || asked.current) return;
    asked.current = true;
    onAsked();
    void ask(question, undefined);
    // Runs once for the question the panel was opened with.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Name and cost of a paid model, before it can be asked.
  useEffect(() => {
    setQuote(null);
    if (!paid) return;
    let stale = false;
    const timer = window.setTimeout(() => {
      post('/api/btw/quote', body(draft, paid))
        .then(async (res) => {
          const data = await res.json().catch(() => ({}));
          if (stale) return;
          if (!res.ok) {
            setError(data.error ?? `No cost estimate (${res.status}).`);
            return;
          }
          setError(null);
          setQuote({ key: keyOf(paid), label: data.cost_label });
        })
        .catch(() => {
          if (!stale) setError('Could not get a cost estimate.');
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
        if (e.key === 'Escape') onClose();
      }}
    >
      <div className="card-header">
        <h3 className="card-title">Side question</h3>
        <button className="btn sm" onClick={onClose}>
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
            <option key={keyOf(m)} value={keyOf(m)} disabled={privacyClass === 'local_only'}>
              Paid: {m.label}
            </option>
          ))}
        </select>
        <button className="btn sm primary" disabled={!canAsk} onClick={() => void ask(draft, paid)}>
          {paid ? `Ask ${paid.model_id} for this question` : 'Ask'}
        </button>
      </div>
      {paid && (
        <p className="muted-sm">
          {paid.provider} {paid.model_id}: {quote?.key === choice ? quote.label : 'getting the cost…'}
        </p>
      )}
      <div role="status" aria-live="polite">
        {busy && <p className="muted-sm">Answering…</p>}
        {error && <p style={{ color: 'var(--danger-text)' }}>{error}</p>}
      </div>
      {items.map((item) => (
        <article key={item.id} style={{ borderTop: '1px solid var(--border)', paddingTop: 8, marginTop: 8 }}>
          <strong style={{ overflowWrap: 'anywhere' }}>{item.question}</strong>
          <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{item.answer}</div>
          {!item.backed && (
            <p style={{ color: 'var(--warn-text)' }}>
              {item.note}
              {item.unknown_citations.length > 0 && ` (cited ${item.unknown_citations.join(', ')})`}
            </p>
          )}
          {item.saved === false && <p style={{ color: 'var(--warn-text)' }}>{item.save_note}</p>}
          <p className="muted-sm">
            {item.provider} {item.model} · {item.residency} · ${item.cost_usd.toFixed(5)} ({item.cost_source.replaceAll('_', ' ')})
          </p>
          <div className="control-group" style={{ flexWrap: 'wrap' }}>
            <button
              className="btn sm"
              aria-expanded={shown === item.id}
              onClick={() => setShown(shown === item.id ? null : item.id)}
            >
              {shown === item.id ? 'Hide recorded data' : 'Show recorded data'}
            </button>
            <button className="btn sm" onClick={() => addSummary(item)}>
              Add summary to chat
            </button>
          </div>
          {shown === item.id && (
            <ul style={{ paddingLeft: 16 }}>
              {item.snapshot.map((p) => (
                <li key={p.id} style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                  <strong>[{p.id}]</strong> {p.source}, {p.at}
                  <div>{p.text}</div>
                </li>
              ))}
            </ul>
          )}
        </article>
      ))}
      {items.length > 0 && <p className="muted-sm">Showing the last {limit}.</p>}
    </section>
  );
};
