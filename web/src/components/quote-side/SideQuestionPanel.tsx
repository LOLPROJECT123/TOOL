import React, { useEffect, useRef, useState } from 'react';
import { problemText } from '../../mobile/shell/reach.ts';
import { Sheet } from '../../mobile/shell/Sheet.tsx';
import {
  MAX_BTW_QUESTION,
  MAX_QUOTE_CHARS,
  buildBtwQuestionWithQuote,
  buildPromoteText,
  btwModelKey,
  canPersistBtwHistory,
  isLocalBtwModel,
  isRequestCurrent,
  sanitizeQuoteText,
} from './logic.ts';
import type { BtwItem, BtwModel, EphemeralAskResult, QuoteItem } from './types.ts';
import './quote-side.css';

const EPHEMERAL_NO_HANDLER_MESSAGE =
  "Side questions in a temporary chat aren't saved and need a temporary-chat model handler.";

export interface SideQuestionPanelProps {
  sessionId: string;
  initialQuestion?: string;
  initialQuote?: QuoteItem | null;
  models: BtwModel[];
  current: BtwModel;
  checkCurrent: (sessionId: string) => Promise<{ model: BtwModel } | { error: string }>;
  privacyClass: string;
  onClose: () => void;
  /** Prefills the main chat composer without auto-sending. */
  onPromoteToMain: (text: string, quote: QuoteItem | null) => void;
  onJumpToSource?: (messageId: string) => void;
  /** Dockable desktop panel (default) or mobile Sheet. */
  mode?: 'panel' | 'sheet';
  /** When true, no /api/btw/history or /api/btw/ask persistence calls are made. */
  ephemeral?: boolean;
  /** Optional in-memory model handler for temporary chats. */
  onAskEphemeral?: (question: string, quote: QuoteItem | null) => Promise<EphemeralAskResult>;
}

export const SideQuestionPanel: React.FC<SideQuestionPanelProps> = ({
  sessionId,
  initialQuestion = '',
  initialQuote = null,
  models,
  current,
  checkCurrent,
  privacyClass,
  onClose,
  onPromoteToMain,
  onJumpToSource,
  mode = 'panel',
  ephemeral = false,
  onAskEphemeral,
}) => {
  const [draft, setDraft] = useState(initialQuestion);
  const [prevInitialQuote, setPrevInitialQuote] = useState(initialQuote);
  const [anchorQuote, setAnchorQuote] = useState<QuoteItem | null>(initialQuote);
  const [editingQuote, setEditingQuote] = useState(false);
  const [quoteDraft, setQuoteDraft] = useState(initialQuote?.text ?? '');
  const [choice, setChoice] = useState('');
  const [costQuote, setCostQuote] = useState<{ requestKey: string; key: string; label: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [items, setItems] = useState<BtwItem[]>([]);
  const [limit, setLimit] = useState(20);
  const [shownCitationsId, setShownCitationsId] = useState<string | null>(null);

  if (prevInitialQuote !== initialQuote) {
    setPrevInitialQuote(initialQuote);
    setAnchorQuote(initialQuote);
    setQuoteDraft(initialQuote?.text ?? '');
    setEditingQuote(false);
  }

  const inputRef = useRef<HTMLTextAreaElement>(null);
  const activeRef = useRef(true);
  const askSeqRef = useRef(0);
  const historySeqRef = useRef(0);
  const quoteSeqRef = useRef(0);
  const askAbortRef = useRef<AbortController | null>(null);
  const historyAbortRef = useRef<AbortController | null>(null);
  const quoteAbortRef = useRef<AbortController | null>(null);

  const canPersist = canPersistBtwHistory(ephemeral, sessionId);
  const paidModels = models.filter((m) => !isLocalBtwModel(m) && m.provider !== 'local_builtin');
  const paid = paidModels.find((m) => btwModelKey(m) === choice);
  const quoteRequestKey = `${sessionId}|${privacyClass}|${choice}|${draft}|${anchorQuote?.text ?? ''}`;
  const activeCostQuote =
    paid && costQuote?.requestKey === quoteRequestKey ? costQuote : null;

  useEffect(() => {
    activeRef.current = true;
    inputRef.current?.focus();
    return () => {
      activeRef.current = false;
      askAbortRef.current?.abort();
      historyAbortRef.current?.abort();
      quoteAbortRef.current?.abort();
      if (ephemeral) {
        setItems([]);
      }
    };
  }, [ephemeral]);

  // Load persisted history only for non-ephemeral chats with a sessionId.
  useEffect(() => {
    historyAbortRef.current?.abort();
    const seq = ++historySeqRef.current;

    if (!canPersist) {
      return;
    }

    const controller = new AbortController();
    historyAbortRef.current = controller;

    fetch(`/api/btw/history/${encodeURIComponent(sessionId)}`, { signal: controller.signal })
      .then(async (res) => {
        const data = await res.json().catch(() => null);
        if (!isRequestCurrent(seq, historySeqRef.current, activeRef.current)) return;
        if (!res.ok) {
          setError(problemText(res.status, data, 'Could not load earlier side questions.'));
          return;
        }
        const loaded = Array.isArray(data?.items) ? (data.items as BtwItem[]) : [];
        setLimit(typeof data?.shown_limit === 'number' ? data.shown_limit : 20);
        setItems((prev) => [
          ...prev,
          ...loaded.filter((item) => !prev.some((existing) => existing.id === item.id)),
        ]);
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted || !isRequestCurrent(seq, historySeqRef.current, activeRef.current)) {
          return;
        }
        if (err instanceof Error && err.name === 'AbortError') return;
        setError('Could not load earlier side questions.');
      });

    return () => {
      controller.abort();
    };
  }, [canPersist, sessionId]);

  const buildPayload = (questionText: string, model: BtwModel | undefined) => ({
    session_id: sessionId,
    question: questionText,
    privacy_class: privacyClass,
    ...(model
      ? { provider: model.provider, model_id: model.model_id, endpoint: model.endpoint }
      : {}),
  });

  // Fetch cost quote before enabling paid Ask (non-ephemeral only).
  useEffect(() => {
    quoteAbortRef.current?.abort();
    const seq = ++quoteSeqRef.current;

    if (!paid || !canPersist) return;

    const fullQuestion = buildBtwQuestionWithQuote(draft, anchorQuote, MAX_BTW_QUESTION);
    const timer = window.setTimeout(() => {
      const controller = new AbortController();
      quoteAbortRef.current = controller;

      fetch('/api/btw/quote', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(buildPayload(fullQuestion || draft.trim(), paid)),
        signal: controller.signal,
      })
        .then(async (res) => {
          const data = await res.json().catch(() => null);
          if (!isRequestCurrent(seq, quoteSeqRef.current, activeRef.current)) return;
          if (!res.ok) {
            setError(problemText(res.status, data, 'No cost estimate'));
            return;
          }
          setError(null);
          setCostQuote({
            requestKey: quoteRequestKey,
            key: btwModelKey(paid),
            label: typeof data?.cost_label === 'string' ? data.cost_label : 'cost unavailable',
          });
        })
        .catch(() => {
          if (controller.signal.aborted || !isRequestCurrent(seq, quoteSeqRef.current, activeRef.current)) {
            return;
          }
          setError('Could not get a cost estimate.');
        });
    }, 400);

    return () => {
      window.clearTimeout(timer);
      quoteAbortRef.current?.abort();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [quoteRequestKey, canPersist]);

  const ask = async (rawQuestion: string, picked: BtwModel | undefined) => {
    const trimmed = rawQuestion.trim();
    if (!trimmed || busy) return;

    if (ephemeral) {
      if (!onAskEphemeral) {
        setError(EPHEMERAL_NO_HANDLER_MESSAGE);
        return;
      }
      const seq = ++askSeqRef.current;
      setBusy(true);
      setError(null);
      try {
        const result = await onAskEphemeral(trimmed, anchorQuote);
        if (!isRequestCurrent(seq, askSeqRef.current, activeRef.current)) return;
        const item: BtwItem = {
          id: `ephemeral-${Date.now()}-${seq}`,
          question: trimmed,
          answer: result.answer,
          backed: false,
          note: 'Temporary chat answer is not backed by recorded chat history.',
          unknown_citations: [],
          snapshot: [],
          provider: 'temporary',
          model: result.model ?? current.model_id,
          residency: 'Local',
          cost_usd: 0,
          cost_source: 'temporary_chat',
          saved: false,
          save_note: 'Temporary chat: nothing here is saved.',
          ephemeral: true,
        };
        setItems((prev) => [item, ...prev]);
        setDraft('');
        setChoice('');
      } catch {
        if (isRequestCurrent(seq, askSeqRef.current, activeRef.current)) {
          setError('Could not answer this temporary side question.');
        }
      } finally {
        if (isRequestCurrent(seq, askSeqRef.current, activeRef.current)) {
          setBusy(false);
        }
      }
      return;
    }

    if (!canPersist) {
      setError('No active chat is selected for side questions.');
      return;
    }

    askAbortRef.current?.abort();
    const controller = new AbortController();
    askAbortRef.current = controller;
    const seq = ++askSeqRef.current;

    setBusy(true);
    setError(null);
    try {
      let model = picked;
      if (!model) {
        const checked = await checkCurrent(sessionId);
        if (!isRequestCurrent(seq, askSeqRef.current, activeRef.current)) return;
        if ('error' in checked) {
          setError(checked.error);
          return;
        }
        if (isLocalBtwModel(checked.model)) model = checked.model;
      }

      const combinedQuestion = buildBtwQuestionWithQuote(trimmed, anchorQuote, MAX_BTW_QUESTION);
      const res = await fetch('/api/btw/ask', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          ...buildPayload(combinedQuestion, model),
          allow_paid: Boolean(picked),
        }),
        signal: controller.signal,
      });
      const data = await res.json().catch(() => null);
      if (!isRequestCurrent(seq, askSeqRef.current, activeRef.current)) return;
      if (!res.ok || !data) {
        setError(problemText(res.status, data, 'The question was not answered'));
        return;
      }
      const nextItem = data as BtwItem;
      setItems((prev) => [nextItem, ...prev.filter((i) => i.id !== nextItem.id)].slice(0, limit));
      setDraft('');
      // A paid model is picked for one question only.
      setChoice('');
    } catch {
      if (controller.signal.aborted || !isRequestCurrent(seq, askSeqRef.current, activeRef.current)) {
        return;
      }
      setError('Could not reach the gateway. The question was not answered.');
    } finally {
      if (isRequestCurrent(seq, askSeqRef.current, activeRef.current)) {
        setBusy(false);
      }
    }
  };

  const canAsk =
    !busy &&
    draft.trim() !== '' &&
    (ephemeral ? Boolean(onAskEphemeral) : canPersist && (!paid || activeCostQuote?.key === choice));

  const saveQuoteEdit = () => {
    if (!anchorQuote) return;
    const cleaned = sanitizeQuoteText(quoteDraft, MAX_QUOTE_CHARS);
    if (!cleaned) return;
    setAnchorQuote({ ...anchorQuote, text: cleaned, edited: true });
    setEditingQuote(false);
  };

  const handleClose = () => {
    askAbortRef.current?.abort();
    historyAbortRef.current?.abort();
    quoteAbortRef.current?.abort();
    if (ephemeral) {
      setItems([]);
    }
    onClose();
  };

  const bodyContent = (
    <div
      className={mode === 'sheet' ? 'qs-panel qs-panel-sheet' : 'qs-panel'}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && mode === 'panel') {
          e.preventDefault();
          handleClose();
        }
      }}
    >
      {mode === 'panel' && (
        <div className="qs-panel-head">
          <h3 className="qs-panel-title">Side question</h3>
          <button type="button" className="qs-btn" onClick={handleClose}>
            Close
          </button>
        </div>
      )}

      <p className="qs-panel-note">
        Main chat history isn&apos;t changed. The model has no tools.
        {ephemeral ? ' Temporary chat: nothing here is saved.' : ''}
      </p>

      {ephemeral && !onAskEphemeral && (
        <p className="qs-warn" role="status">
          {EPHEMERAL_NO_HANDLER_MESSAGE}
        </p>
      )}

      {anchorQuote && (
        <div className="qs-quote-card" aria-label="Selected excerpt">
          <div className="qs-panel-head">
            <div className="qs-row">
              {onJumpToSource ? (
                <button
                  type="button"
                  className="qs-btn qs-btn-link"
                  aria-label={`Jump to quoted message ${anchorQuote.messageLabel}`}
                  onClick={() => onJumpToSource(anchorQuote.messageId)}
                >
                  {anchorQuote.messageLabel}
                </button>
              ) : (
                <strong>{anchorQuote.messageLabel}</strong>
              )}
              {anchorQuote.edited && <span className="qs-chip-edited">Edited</span>}
            </div>
            <div className="qs-row">
              {!editingQuote && (
                <button
                  type="button"
                  className="qs-btn"
                  onClick={() => {
                    setQuoteDraft(anchorQuote.text);
                    setEditingQuote(true);
                  }}
                >
                  Edit
                </button>
              )}
              <button
                type="button"
                className="qs-btn"
                aria-label="Clear selected excerpt"
                onClick={() => {
                  setEditingQuote(false);
                  setAnchorQuote(null);
                }}
              >
                Clear selection
              </button>
            </div>
          </div>

          {editingQuote ? (
            <div>
              <textarea
                className="qs-textarea"
                aria-label="Edit selected excerpt"
                maxLength={MAX_QUOTE_CHARS}
                rows={3}
                value={quoteDraft}
                onChange={(e) => setQuoteDraft(e.target.value)}
              />
              <div className="qs-row" style={{ marginTop: '0.375rem' }}>
                <button type="button" className="qs-btn qs-btn-primary" onClick={saveQuoteEdit}>
                  Save excerpt
                </button>
                <button type="button" className="qs-btn" onClick={() => setEditingQuote(false)}>
                  Cancel
                </button>
              </div>
            </div>
          ) : (
            <p className="qs-quote-card-text">{anchorQuote.text}</p>
          )}
        </div>
      )}

      <textarea
        ref={inputRef}
        className="qs-textarea"
        aria-label="Your side question"
        placeholder="Ask about this selection or chat"
        maxLength={MAX_BTW_QUESTION}
        rows={2}
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault();
            if (canAsk) void ask(draft, paid);
          }
        }}
      />

      <div className="qs-row">
        {!ephemeral && (
          <select
            className="qs-select"
            aria-label="Model for this side question"
            value={choice}
            onChange={(e) => {
              setError(null);
              setChoice(e.target.value);
            }}
          >
            <option value="">
              {isLocalBtwModel(current) ? `Local: ${current.label}` : 'My local model'}
            </option>
            {paidModels.map((m) => (
              <option
                key={btwModelKey(m)}
                value={btwModelKey(m)}
                disabled={privacyClass === 'local_only'}
              >
                Paid: {m.label}
              </option>
            ))}
          </select>
        )}
        <button
          type="button"
          className="qs-btn qs-btn-primary"
          disabled={!canAsk}
          onClick={() => void ask(draft, paid)}
        >
          {paid ? `Ask ${paid.model_id} for this question` : 'Ask'}
        </button>
      </div>

      {!ephemeral && paid && (
        <p className="qs-panel-note">
          {paid.provider} {paid.model_id}:{' '}
          {activeCostQuote?.key === choice ? activeCostQuote.label : 'getting the cost…'}
        </p>
      )}

      <div role="status" aria-live="polite">
        {busy && <p className="qs-panel-note">Answering…</p>}
        {error && <p className="qs-error">{error}</p>}
      </div>

      {items.map((item) => (
        <article key={item.id} className="qs-answer-card">
          <strong className="qs-answer-q">{item.question}</strong>
          <div className="qs-answer-body">{item.answer}</div>
          {!item.backed && (
            <p className="qs-warn">
              {item.note ?? 'Not backed by recorded data'}
              {item.unknown_citations.length > 0 && ` (cited ${item.unknown_citations.join(', ')})`}
            </p>
          )}
          {item.saved === false && item.save_note && <p className="qs-warn">{item.save_note}</p>}
          <p className="qs-panel-note">
            {item.provider} {item.model} · {item.residency} · ${item.cost_usd.toFixed(5)} (
            {item.cost_source.replaceAll('_', ' ')})
          </p>
          <div className="qs-row">
            {item.snapshot.length > 0 && (
              <button
                type="button"
                className="qs-btn"
                aria-expanded={shownCitationsId === item.id}
                onClick={() => setShownCitationsId(shownCitationsId === item.id ? null : item.id)}
              >
                {shownCitationsId === item.id ? 'Hide recorded data' : 'Show recorded data'}
              </button>
            )}
            <button
              type="button"
              className="qs-btn"
              onClick={() =>
                onPromoteToMain(buildPromoteText('answer', item, anchorQuote), anchorQuote)
              }
            >
              Add answer to composer
            </button>
            {anchorQuote && (
              <button
                type="button"
                className="qs-btn"
                onClick={() =>
                  onPromoteToMain(
                    buildPromoteText('quote_and_answer', item, anchorQuote),
                    anchorQuote,
                  )
                }
              >
                Add quote + answer
              </button>
            )}
          </div>
          {shownCitationsId === item.id && item.snapshot.length > 0 && (
            <ul className="qs-citations">
              {item.snapshot.map((piece) => (
                <li key={piece.id}>
                  <strong>[{piece.id}]</strong> {piece.source}, {piece.at}
                  <div>{piece.text}</div>
                </li>
              ))}
            </ul>
          )}
        </article>
      ))}

      {!ephemeral && items.length > 0 && (
        <p className="qs-panel-note">Showing the last {limit}.</p>
      )}
    </div>
  );

  if (mode === 'sheet') {
    return (
      <Sheet title="Side question" onClose={handleClose} side>
        {bodyContent}
      </Sheet>
    );
  }

  return (
    <section aria-label="Side question">
      {bodyContent}
    </section>
  );
};
