import React, { useCallback, useEffect, useRef, useState } from 'react';
import { problemText } from '../../mobile/shell/reach.ts';
import { Sheet } from '../../mobile/shell/Sheet.tsx';
import {
  MAX_BTW_QUESTION,
  MAX_QUOTE_CHARS,
  buildBtwQuestionWithQuote,
  buildPromoteText,
  btwModelKey,
  canPersistBtwHistory,
  extractOwnBtwQuestion,
  formatCostLine,
  isLocalBtwModel,
  isPaidBtwAllowed,
  isRequestCurrent,
  isValidShownLimit,
  normalizeBtwItem,
  parseSavedBtwQuestion,
  sanitizeQuoteText,
  withSentNotice,
} from './logic.ts';
import type {
  BtwModel,
  EphemeralAskResult,
  QuoteItem,
  SideQuestionItem,
} from './types.ts';
import './quote-side.css';

const EPHEMERAL_NO_HANDLER_MESSAGE = "Side questions aren't available in this temporary chat.";

export interface SideQuestionPanelProps {
  sessionId: string;
  /** Asked once when the panel opens from "/btw <question>". */
  initialQuestion?: string;
  /** Called once after `initialQuestion` triggers its auto-ask. */
  onAsked?: () => void;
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

const QUOTE_OMITTED_ERROR = 'Your question is too long to include the selected excerpt.';

export const SideQuestionPanel: React.FC<SideQuestionPanelProps> = ({
  sessionId,
  initialQuestion = '',
  onAsked,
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
  const [contextKey, setContextKey] = useState(`${sessionId}::${String(ephemeral)}`);
  const [draft, setDraft] = useState(initialQuestion);
  const [prevInitialQuote, setPrevInitialQuote] = useState(initialQuote);
  const [anchorQuote, setAnchorQuote] = useState<QuoteItem | null>(initialQuote);
  const [editingQuote, setEditingQuote] = useState(false);
  const [quoteDraft, setQuoteDraft] = useState(initialQuote?.text ?? '');
  const [quoteError, setQuoteError] = useState<string | null>(null);
  const [choice, setChoice] = useState('');
  const [costQuote, setCostQuote] = useState<{ requestKey: string; key: string; label: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [items, setItems] = useState<SideQuestionItem[]>([]);
  const [limit, setLimit] = useState(20);
  const [shownCitationsId, setShownCitationsId] = useState<string | null>(null);

  const inputRef = useRef<HTMLTextAreaElement>(null);
  const quoteTextareaRef = useRef<HTMLTextAreaElement>(null);
  const editQuoteBtnRef = useRef<HTMLButtonElement>(null);
  const restoreQuoteFocusRef = useRef(false);
  const askedInitialRef = useRef(false);
  const activeRef = useRef(true);
  const askSeqRef = useRef(0);
  const historySeqRef = useRef(0);
  const quoteSeqRef = useRef(0);
  const historyAbortRef = useRef<AbortController | null>(null);
  const quoteAbortRef = useRef<AbortController | null>(null);

  const nextContextKey = `${sessionId}::${String(ephemeral)}`;
  if (contextKey !== nextContextKey) {
    setContextKey(nextContextKey);
    setPrevInitialQuote(initialQuote);
    setDraft('');
    setAnchorQuote(null);
    setQuoteDraft('');
    setItems([]);
    setBusy(false);
    setError(null);
    setCostQuote(null);
    setChoice('');
    setShownCitationsId(null);
    setEditingQuote(false);
    setQuoteError(null);
  } else if (prevInitialQuote !== initialQuote) {
    setPrevInitialQuote(initialQuote);
    setAnchorQuote(initialQuote);
    setQuoteDraft(initialQuote?.text ?? '');
    setEditingQuote(false);
    setQuoteError(null);
  }

  const paidAllowed = isPaidBtwAllowed(ephemeral, privacyClass);
  if (!paidAllowed && choice !== '') {
    setChoice('');
  }

  const canPersist = canPersistBtwHistory(ephemeral, sessionId);
  const paidModels = models.filter((m) => !isLocalBtwModel(m) && m.provider !== 'local_builtin');
  const paid = paidAllowed ? paidModels.find((m) => btwModelKey(m) === choice) : undefined;
  const draftQuoteResult = buildBtwQuestionWithQuote(draft, anchorQuote, MAX_BTW_QUESTION);
  const fullQuestion = draftQuoteResult.question;
  const quoteRequestKey = JSON.stringify([
    sessionId,
    privacyClass,
    choice,
    paid?.endpoint ?? '',
    fullQuestion,
  ]);
  const activeCostQuote =
    paid && costQuote?.requestKey === quoteRequestKey ? costQuote : null;

  const invalidateRequests = useCallback(() => {
    // Bump askSeqRef so late answers are ignored in UI state, but do NOT abort
    // in-flight /api/btw/ask so started/paid calls finish and land in history.
    askSeqRef.current++;
    historySeqRef.current++;
    quoteSeqRef.current++;
    historyAbortRef.current?.abort();
    quoteAbortRef.current?.abort();
  }, []);

  const wipeEphemeralState = useCallback(() => {
    setDraft('');
    setAnchorQuote(null);
    setQuoteDraft('');
    setEditingQuote(false);
    setQuoteError(null);
    setError(null);
    setItems([]);
    setCostQuote(null);
    setChoice('');
    setShownCitationsId(null);
    setBusy(false);
  }, []);

  // Invalidate all in-flight requests whenever sessionId or ephemeral changes.
  useEffect(() => {
    return () => {
      invalidateRequests();
    };
  }, [sessionId, ephemeral, invalidateRequests]);

  // True unmount teardown (decoupled from panel/sheet mode switches so crossing
  // the desktop/mobile breakpoint mid-request never locks busy = true).
  useEffect(() => {
    activeRef.current = true;
    return () => {
      activeRef.current = false;
      invalidateRequests();
    };
  }, [invalidateRequests]);

  // Panel-mode focus management only (never invalidates in-flight requests).
  useEffect(() => {
    const before = mode === 'panel' ? (document.activeElement as HTMLElement | null) : null;
    inputRef.current?.focus();
    return () => {
      if (mode === 'panel') {
        before?.focus?.();
      }
    };
  }, [mode]);

  // Clear temporary-chat data on bfcache navigation (pagehide / persisted pageshow).
  useEffect(() => {
    if (!ephemeral) return;
    const onPageHide = () => {
      invalidateRequests();
      wipeEphemeralState();
    };
    const onPageShow = (e: PageTransitionEvent) => {
      if (e.persisted) {
        invalidateRequests();
        wipeEphemeralState();
      }
    };
    window.addEventListener('pagehide', onPageHide);
    window.addEventListener('pageshow', onPageShow);
    return () => {
      window.removeEventListener('pagehide', onPageHide);
      window.removeEventListener('pageshow', onPageShow);
    };
  }, [ephemeral, invalidateRequests, wipeEphemeralState]);

  // Focus edit textarea on open and return focus to Edit button on Save/Cancel.
  useEffect(() => {
    if (editingQuote) {
      quoteTextareaRef.current?.focus();
    } else if (restoreQuoteFocusRef.current) {
      restoreQuoteFocusRef.current = false;
      editQuoteBtnRef.current?.focus();
    }
  }, [editingQuote]);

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
          setError(withSentNotice(problemText(res.status, data, 'Could not load earlier side questions.'), data, false));
          return;
        }
        const loaded: SideQuestionItem[] = Array.isArray(data?.items)
          ? data.items
              .map((raw: unknown) => normalizeBtwItem(raw))
              .filter((item: SideQuestionItem | null): item is SideQuestionItem => item !== null)
              .map((item: SideQuestionItem) => {
                const parsed = parseSavedBtwQuestion(item.question);
                if (!parsed) return item;
                return {
                  ...item,
                  question: parsed.question,
                  quote: {
                    id: `saved-${item.id}`,
                    messageId: '',
                    messageLabel: parsed.quoteLabel,
                    author: 'assistant',
                    text: parsed.quoteText,
                    createdAt: 0,
                  },
                };
              })
          : [];
        if (isValidShownLimit(data?.shown_limit)) {
          setLimit(data.shown_limit);
        }
        setItems((prev) => [
          ...prev,
          ...loaded.filter((item: SideQuestionItem) => !prev.some((existing) => existing.id === item.id)),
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

  // Fetch cost quote before enabling paid Ask (non-ephemeral + api_ok only).
  useEffect(() => {
    quoteAbortRef.current?.abort();
    const seq = ++quoteSeqRef.current;

    if (!paid || !paidAllowed || !canPersist || !draft.trim() || draftQuoteResult.quoteOmitted) {
      return;
    }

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
            setCostQuote(null);
            setError(withSentNotice(problemText(res.status, data, 'No cost estimate'), data, false));
            return;
          }
          const label = typeof data?.cost_label === 'string' ? data.cost_label.trim() : '';
          if (!label) {
            setCostQuote(null);
            setError('No cost estimate available.');
            return;
          }
          setError(null);
          setCostQuote({
            requestKey: quoteRequestKey,
            key: btwModelKey(paid),
            label,
          });
        })
        .catch(() => {
          if (controller.signal.aborted || !isRequestCurrent(seq, quoteSeqRef.current, activeRef.current)) {
            return;
          }
          setCostQuote(null);
          setError('Could not get a cost estimate.');
        });
    }, 400);

    return () => {
      window.clearTimeout(timer);
      quoteAbortRef.current?.abort();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [quoteRequestKey, paidAllowed, canPersist, draft, draftQuoteResult.quoteOmitted]);

  const ask = async (rawQuestion: string, picked: BtwModel | undefined) => {
    const trimmed = rawQuestion.trim();
    if (!trimmed || busy || editingQuote) return;

    const sentQuote = anchorQuote ? { ...anchorQuote } : null;
    const built = buildBtwQuestionWithQuote(trimmed, sentQuote, MAX_BTW_QUESTION);
    if (built.quoteOmitted) {
      setError(QUOTE_OMITTED_ERROR);
      return;
    }

    if (ephemeral) {
      if (!onAskEphemeral) {
        setError(EPHEMERAL_NO_HANDLER_MESSAGE);
        return;
      }
      const seq = ++askSeqRef.current;
      setBusy(true);
      setError(null);
      try {
        const result = await onAskEphemeral(trimmed, sentQuote);
        if (!isRequestCurrent(seq, askSeqRef.current, activeRef.current)) return;
        const item: SideQuestionItem = {
          id: `ephemeral-${Date.now()}-${seq}`,
          question: trimmed,
          answer: result.answer,
          backed: false,
          note: 'Temporary chat answer is not backed by recorded chat history.',
          unknown_citations: [],
          snapshot: [],
          model: result.model ?? '',
          ...(result.provider !== undefined ? { provider: result.provider } : {}),
          ...(result.residency !== undefined ? { residency: result.residency } : {}),
          ...(result.cost_usd !== undefined ? { cost_usd: result.cost_usd } : {}),
          ...(result.cost_source !== undefined ? { cost_source: result.cost_source } : {}),
          saved: false,
          save_note: 'Temporary chat: nothing here is saved.',
          ephemeral: true,
          quote: sentQuote,
          quoteShortened: built.quoteShortened,
        };
        setItems((prev) => [item, ...prev]);
        setDraft((cur) => (cur === rawQuestion ? '' : cur));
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

    const seq = ++askSeqRef.current;

    setBusy(true);
    setError(null);
    // Once it has left, a lost connection does not say what became of it.
    let sent = false;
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

      sent = true;
      const res = await fetch('/api/btw/ask', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          ...buildPayload(built.question, model),
          allow_paid: Boolean(picked),
        }),
      });
      const data = await res.json().catch(() => null);
      if (!isRequestCurrent(seq, askSeqRef.current, activeRef.current)) return;
      if (!res.ok || !data) {
        setError(withSentNotice(problemText(res.status, data, 'The question was not answered'), data, Boolean(picked)));
        return;
      }
      const normalized = normalizeBtwItem(data);
      if (!normalized) {
        setError('Received an unexpected answer format from the server.');
        return;
      }
      const nextItem: SideQuestionItem = {
        ...normalized,
        question: normalized.question ? extractOwnBtwQuestion(normalized.question) : trimmed,
        quote: sentQuote,
        quoteShortened: built.quoteShortened,
      };
      setItems((prev) => [nextItem, ...prev.filter((i) => i.id !== nextItem.id)].slice(0, limit));
      setDraft((cur) => (cur === rawQuestion ? '' : cur));
      // A paid model is picked for one question only.
      setChoice('');
    } catch {
      if (!isRequestCurrent(seq, askSeqRef.current, activeRef.current)) {
        return;
      }
      setError(
        sent
          ? "Could not reach the gateway, so TOOL can't tell whether the question was answered. A paid model may still bill it."
          : "Can't reach Harness. The question was not answered.",
      );
    } finally {
      if (isRequestCurrent(seq, askSeqRef.current, activeRef.current)) {
        setBusy(false);
      }
    }
  };

  // Match BtwPanel: when opened from "/btw <question>", ask once on mount.
  // Schedule via setTimeout(0) so React StrictMode's immediate dev cleanup
  // cancels the first mount cleanly before dispatching the fetch.
  useEffect(() => {
    if (!initialQuestion || askedInitialRef.current) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      if (cancelled || askedInitialRef.current) return;
      askedInitialRef.current = true;
      onAsked?.();
      void ask(initialQuestion, undefined);
    }, 0);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
    // Runs once for the question the panel was opened with.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const canAsk =
    !busy &&
    !editingQuote &&
    draft.trim() !== '' &&
    !draftQuoteResult.quoteOmitted &&
    (ephemeral ? Boolean(onAskEphemeral) : canPersist && (!paid || activeCostQuote?.key === choice));

  const cancelQuoteEdit = () => {
    restoreQuoteFocusRef.current = true;
    setEditingQuote(false);
    setQuoteError(null);
  };

  const saveQuoteEdit = () => {
    if (!anchorQuote) return;
    const cleaned = sanitizeQuoteText(quoteDraft, MAX_QUOTE_CHARS);
    if (!cleaned) {
      setQuoteError('Excerpt cannot be empty.');
      return;
    }
    setAnchorQuote({ ...anchorQuote, text: cleaned, edited: true });
    restoreQuoteFocusRef.current = true;
    setEditingQuote(false);
    setQuoteError(null);
  };

  const handleClose = () => {
    invalidateRequests();
    if (ephemeral) {
      wipeEphemeralState();
    }
    onClose();
  };

  const renderItemMeta = (item: SideQuestionItem) => {
    const parts: string[] = [];
    const modelLabel = [item.provider, item.model].filter(Boolean).join(' ');
    if (modelLabel) parts.push(modelLabel);
    if (item.residency) parts.push(item.residency);
    const costLine = formatCostLine(item.cost_usd, item.cost_source);
    if (costLine) parts.push(costLine);
    if (parts.length === 0) return null;
    return <p className="qs-panel-note">{parts.join(' · ')}</p>;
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
        <section className="qs-quote-card" aria-label="Selected excerpt">
          <div className="qs-panel-head">
            <div className="qs-row">
              {anchorQuote.messageId && onJumpToSource ? (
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
              {(anchorQuote.shortened || draftQuoteResult.quoteShortened) && (
                <span className="qs-chip-edited">Shortened to fit</span>
              )}
            </div>
            <div className="qs-row">
              {!editingQuote && (
                <button
                  ref={editQuoteBtnRef}
                  type="button"
                  className="qs-btn"
                  onClick={() => {
                    setQuoteDraft(anchorQuote.text);
                    setQuoteError(null);
                    setEditingQuote(true);
                  }}
                >
                  Edit
                </button>
              )}
              <button
                type="button"
                className="qs-btn"
                onClick={() => {
                  setEditingQuote(false);
                  setQuoteError(null);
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
                ref={quoteTextareaRef}
                className="qs-textarea"
                aria-label="Edit selected excerpt"
                maxLength={MAX_QUOTE_CHARS}
                rows={3}
                autoComplete={ephemeral ? 'off' : undefined}
                autoCorrect={ephemeral ? 'off' : undefined}
                spellCheck={ephemeral ? false : undefined}
                value={quoteDraft}
                onChange={(e) => {
                  setQuoteDraft(e.target.value);
                  if (quoteError) setQuoteError(null);
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    e.stopPropagation();
                    cancelQuoteEdit();
                  }
                }}
              />
              {quoteError && (
                <p className="qs-error" role="alert">
                  {quoteError}
                </p>
              )}
              <div className="qs-row" style={{ marginTop: '0.375rem' }}>
                <button type="button" className="qs-btn qs-btn-primary" onClick={saveQuoteEdit}>
                  Save excerpt
                </button>
                <button type="button" className="qs-btn" onClick={cancelQuoteEdit}>
                  Cancel
                </button>
              </div>
            </div>
          ) : (
            <p className="qs-quote-card-text">{anchorQuote.text}</p>
          )}
        </section>
      )}

      <textarea
        ref={inputRef}
        className="qs-textarea"
        aria-label="Your side question"
        placeholder="Ask about this selection or chat"
        maxLength={MAX_BTW_QUESTION}
        rows={2}
        autoComplete={ephemeral ? 'off' : undefined}
        autoCorrect={ephemeral ? 'off' : undefined}
        spellCheck={ephemeral ? false : undefined}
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
                disabled={!paidAllowed}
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
        {draftQuoteResult.quoteOmitted && (
          <p className="qs-error">{QUOTE_OMITTED_ERROR}</p>
        )}
        {error && <p className="qs-error">{error}</p>}
      </div>

      {items.map((item) => {
        const shortQuestion = extractOwnBtwQuestion(item.question).trim().slice(0, 60);
        const questionContext = shortQuestion ? ` for: ${shortQuestion}` : '';
        const citationsId = `qs-citations-${item.id}`;
        const isCitationsOpen = shownCitationsId === item.id;
        return (
          <article key={item.id} className="qs-answer-card">
            <strong className="qs-answer-q">{extractOwnBtwQuestion(item.question)}</strong>
            {item.quote && (
              <blockquote className="qs-quote-card-text">
                <strong>{item.quote.messageLabel}</strong>
                {item.quoteShortened && <span className="qs-chip-edited"> Shortened to fit</span>}
                <div>{item.quote.text}</div>
              </blockquote>
            )}
            <div className="qs-answer-body">{item.answer}</div>
            {item.cut_off === true && (
              <p className="qs-warn">This answer was cut off.</p>
            )}
            {!item.backed && (
              <p className="qs-warn">
                {item.note ?? 'Not backed by recorded data'}
                {item.unknown_citations.length > 0 && ` (cited ${item.unknown_citations.join(', ')})`}
              </p>
            )}
            {item.saved === false && item.save_note && <p className="qs-warn">{item.save_note}</p>}
            {renderItemMeta(item)}
            <div className="qs-row">
              {item.snapshot.length > 0 && (
                <button
                  type="button"
                  className="qs-btn"
                  aria-expanded={isCitationsOpen}
                  aria-controls={citationsId}
                  aria-label={`${isCitationsOpen ? 'Hide recorded data' : 'Show recorded data'}${questionContext}`}
                  onClick={() => setShownCitationsId(isCitationsOpen ? null : item.id)}
                >
                  {isCitationsOpen ? 'Hide recorded data' : 'Show recorded data'}
                </button>
              )}
              <button
                type="button"
                className="qs-btn"
                aria-label={`Add answer to composer${questionContext}`}
                onClick={() =>
                  onPromoteToMain(buildPromoteText('answer', item, null), null)
                }
              >
                Add answer to composer
              </button>
              {item.quote && (
                <button
                  type="button"
                  className="qs-btn"
                  aria-label={`Add quote and answer to composer${questionContext}`}
                  onClick={() =>
                    onPromoteToMain(
                      buildPromoteText('quote_and_answer', item, item.quote),
                      item.quote ?? null,
                    )
                  }
                >
                  Add quote + answer
                </button>
              )}
            </div>
            {isCitationsOpen && item.snapshot.length > 0 && (
              <ul id={citationsId} className="qs-citations">
                {item.snapshot.map((piece) => (
                  <li key={piece.id}>
                    <strong>[{piece.id}]</strong> {piece.source}, {piece.at}
                    <div>{piece.text}</div>
                  </li>
                ))}
              </ul>
            )}
          </article>
        );
      })}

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
