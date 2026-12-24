import React, { useEffect, useRef, useState } from 'react';
import { MAX_QUOTE_CHARS, sanitizeQuoteText } from './logic.ts';
import type { QuoteItem } from './types.ts';
import './quote-side.css';

export interface QuoteChipsBarProps {
  quotes: QuoteItem[];
  onUpdateQuote: (id: string, nextText: string) => void;
  onRemoveQuote: (id: string) => void;
  onJumpToSource: (messageId: string) => void;
  onClearAll?: () => void;
}

export const QuoteChipsBar: React.FC<QuoteChipsBarProps> = ({
  quotes,
  onUpdateQuote,
  onRemoveQuote,
  onJumpToSource,
  onClearAll,
}) => {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draft, setDraft] = useState('');
  const [editError, setEditError] = useState<string | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const editBtnRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const restoreFocusIdRef = useRef<string | null>(null);

  // If the edited quote was removed externally, clear editing state cleanly.
  const activeEditingQuote = editingId ? quotes.find((q) => q.id === editingId) ?? null : null;
  if (editingId !== null && !activeEditingQuote) {
    setEditingId(null);
    setDraft('');
    setEditError(null);
  }

  useEffect(() => {
    if (editingId) {
      textareaRef.current?.focus();
    } else if (restoreFocusIdRef.current) {
      const targetId = restoreFocusIdRef.current;
      restoreFocusIdRef.current = null;
      editBtnRefs.current.get(targetId)?.focus();
    }
  }, [editingId]);

  if (quotes.length === 0) return null;

  const commitDirtyBeforeSwitch = () => {
    if (!activeEditingQuote) return;
    const cleaned = sanitizeQuoteText(draft, MAX_QUOTE_CHARS);
    if (cleaned && cleaned !== activeEditingQuote.text) {
      onUpdateQuote(activeEditingQuote.id, cleaned);
    }
  };

  const startEdit = (quote: QuoteItem) => {
    if (activeEditingQuote && activeEditingQuote.id !== quote.id) {
      commitDirtyBeforeSwitch();
    }
    setEditingId(quote.id);
    setDraft(quote.text);
    setEditError(null);
  };

  const cancelEdit = (restoreId?: string) => {
    if (restoreId) restoreFocusIdRef.current = restoreId;
    setEditingId(null);
    setDraft('');
    setEditError(null);
  };

  const saveEdit = (quote: QuoteItem) => {
    const cleaned = sanitizeQuoteText(draft, MAX_QUOTE_CHARS);
    if (!cleaned) {
      setEditError('Quote text cannot be empty.');
      return;
    }
    onUpdateQuote(quote.id, cleaned);
    cancelEdit(quote.id);
  };

  return (
    <section className="qs-chips-bar" aria-label="Quoted context">
      <div className="qs-chips-header">
        <span className="qs-chips-label">
          {quotes.length === 1 ? '1 quote attached' : `${quotes.length} quotes attached`}
        </span>
        {quotes.length > 1 && onClearAll && (
          <button
            type="button"
            className="qs-btn"
            onClick={() => {
              cancelEdit();
              onClearAll();
            }}
          >
            Clear quotes
          </button>
        )}
      </div>
      <ul className="qs-chips-list">
        {quotes.map((quote) => {
          const isEditing = editingId === quote.id;
          return (
            <li key={quote.id} className="qs-chip">
              <div className="qs-chip-head">
                <div className="qs-chip-source">
                  {quote.messageId ? (
                    <button
                      type="button"
                      className="qs-btn qs-btn-link"
                      aria-label={`Jump to quoted message ${quote.messageLabel}`}
                      onClick={() => onJumpToSource(quote.messageId)}
                    >
                      {quote.messageLabel}
                    </button>
                  ) : (
                    <strong>{quote.messageLabel}</strong>
                  )}
                  {quote.edited && <span className="qs-chip-edited">Edited</span>}
                  {quote.shortened && <span className="qs-chip-edited">Shortened to fit</span>}
                </div>
                <div className="qs-chip-controls">
                  {!isEditing && (
                    <button
                      ref={(el) => {
                        if (el) {
                          editBtnRefs.current.set(quote.id, el);
                        } else {
                          editBtnRefs.current.delete(quote.id);
                        }
                      }}
                      type="button"
                      className="qs-btn"
                      aria-label={`Edit quote from ${quote.messageLabel}`}
                      onClick={() => startEdit(quote)}
                    >
                      Edit
                    </button>
                  )}
                  <button
                    type="button"
                    className="qs-btn"
                    aria-label={`Remove quote from ${quote.messageLabel}`}
                    onClick={() => {
                      if (isEditing) cancelEdit();
                      onRemoveQuote(quote.id);
                    }}
                  >
                    ×
                  </button>
                </div>
              </div>

              {isEditing ? (
                <div>
                  <textarea
                    ref={textareaRef}
                    className="qs-textarea"
                    aria-label={`Edit quote text from ${quote.messageLabel}`}
                    maxLength={MAX_QUOTE_CHARS}
                    rows={3}
                    value={draft}
                    onChange={(e) => {
                      setDraft(e.target.value);
                      if (editError) setEditError(null);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') {
                        e.preventDefault();
                        e.stopPropagation();
                        cancelEdit(quote.id);
                      }
                    }}
                  />
                  {editError && (
                    <p className="qs-error" role="alert">
                      {editError}
                    </p>
                  )}
                  <div className="qs-row" style={{ marginTop: '0.375rem' }}>
                    <button
                      type="button"
                      className="qs-btn qs-btn-primary"
                      onClick={() => saveEdit(quote)}
                    >
                      Save
                    </button>
                    <button
                      type="button"
                      className="qs-btn"
                      onClick={() => cancelEdit(quote.id)}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              ) : (
                <p className="qs-chip-preview">{quote.text}</p>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
};
