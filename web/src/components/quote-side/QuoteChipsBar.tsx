import React, { useState } from 'react';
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

  if (quotes.length === 0) return null;

  const startEdit = (quote: QuoteItem) => {
    setEditingId(quote.id);
    setDraft(quote.text);
    setEditError(null);
  };

  const cancelEdit = () => {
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
    cancelEdit();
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
            aria-label="Clear all quotes"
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
                  <button
                    type="button"
                    className="qs-btn qs-btn-link"
                    aria-label={`Jump to quoted message ${quote.messageLabel}`}
                    onClick={() => onJumpToSource(quote.messageId)}
                  >
                    {quote.messageLabel}
                  </button>
                  {quote.edited && <span className="qs-chip-edited">Edited</span>}
                </div>
                <div className="qs-chip-controls">
                  {!isEditing && (
                    <button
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
                        cancelEdit();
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
                    <button type="button" className="qs-btn" onClick={cancelEdit}>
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
