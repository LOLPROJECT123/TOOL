import type {
  BtwModel,
  KeyboardShortcutLike,
  PromoteMode,
  QuoteItem,
  QuoteShortcutAction,
  SelectionRect,
  ToolbarPosition,
  ToolbarSize,
  ViewportSize,
} from './types.ts';

export const MAX_QUOTE_CHARS = 1200;
export const MAX_QUOTES = 6;
export const MAX_BTW_QUESTION = 2000;
export const DEFAULT_TOOLBAR_MARGIN = 8;
export const DEFAULT_TOOLBAR_GAP = 8;

export const LOCAL_ENGINES = [
  'ollama',
  'llamacpp',
  'lmstudio',
  'vllm',
  'basalt',
  'magnitude',
] as const;

// Characters that hide, reorder, or spoof text (matches gateway hides_text).
// Applied AFTER capping length so work is strictly bounded.
const HIDDEN_TEXT_RE =
  /[\u00AD\u061C\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF\u{E0000}-\u{E0FFF}]/gu;

function stripControlChars(input: string): string {
  let out = '';
  for (let i = 0; i < input.length; i++) {
    const code = input.charCodeAt(i);
    // Strip ASCII C0 controls (except \t=9, \n=10, \r=13) and DEL (127).
    if ((code <= 0x1f && code !== 0x09 && code !== 0x0a && code !== 0x0d) || code === 0x7f) {
      continue;
    }
    out += input[i];
  }
  return out;
}

/**
 * Trim and cap quote length FIRST, then strip hidden/bidi/Unicode-tag and
 * non-newline/tab control characters. Returns '' if nothing remains.
 */
export function sanitizeQuoteText(raw: string, maxChars = MAX_QUOTE_CHARS): string {
  if (typeof raw !== 'string' || maxChars <= 0) return '';
  const bounded = raw.trim().slice(0, maxChars);
  if (!bounded) return '';
  const cleaned = stripControlChars(bounded.replace(HIDDEN_TEXT_RE, ''));
  return cleaned.trim();
}

/**
 * Parse Quote (`Ctrl+L` / `Cmd+L`) and Side Question (`Ctrl+E` / `Cmd+E`).
 * Ignores events with Alt, Shift, or active IME composition.
 */
export function parseQuoteShortcut(event: KeyboardShortcutLike): QuoteShortcutAction | null {
  if (event.isComposing) return null;
  if (event.altKey || event.shiftKey) return null;
  const hasPrimaryModifier = Boolean(event.ctrlKey || event.metaKey);
  if (!hasPrimaryModifier) return null;
  const key = event.key.toLowerCase();
  if (key === 'l') return 'quote';
  if (key === 'e') return 'side_question';
  return null;
}

/**
 * Clamp a floating toolbar centered above `rect` (flipping below if near the
 * top edge), keeping it fully inside the viewport with `margin` clearance.
 */
export function clampToolbarPosition(
  rect: SelectionRect,
  toolbarSize: ToolbarSize,
  viewportSize: ViewportSize,
  margin = DEFAULT_TOOLBAR_MARGIN,
  gap = DEFAULT_TOOLBAR_GAP,
): ToolbarPosition {
  const safeMargin = Math.max(0, margin);
  const maxLeft = Math.max(safeMargin, viewportSize.width - toolbarSize.width - safeMargin);
  const maxTop = Math.max(safeMargin, viewportSize.height - toolbarSize.height - safeMargin);

  const idealLeft = rect.left + rect.width / 2 - toolbarSize.width / 2;
  const left = Math.min(Math.max(idealLeft, safeMargin), maxLeft);

  const aboveTop = rect.top - toolbarSize.height - gap;
  const belowTop = rect.top + rect.height + gap;

  const fitsAbove = aboveTop >= safeMargin;
  const placement: 'above' | 'below' = fitsAbove ? 'above' : 'below';
  const rawTop = fitsAbove ? aboveTop : belowTop;
  const top = Math.min(Math.max(rawTop, safeMargin), maxTop);

  return {
    top: Math.round(top),
    left: Math.round(left),
    placement,
  };
}

/**
 * Add a quote chip, sanitizing its text, deduplicating identical
 * `(messageId, text)` pairs, and enforcing `maxQuotes`.
 */
export function addQuote(
  quotes: readonly QuoteItem[],
  item: QuoteItem,
  maxQuotes = MAX_QUOTES,
): QuoteItem[] {
  const text = sanitizeQuoteText(item.text);
  if (!text) return [...quotes];
  if (quotes.some((q) => q.messageId === item.messageId && q.text === text)) {
    return [...quotes];
  }
  if (quotes.length >= maxQuotes) {
    return [...quotes];
  }
  return [...quotes, { ...item, text }];
}

/**
 * Update a quote chip's text, sanitizing it and marking `edited: true`.
 * Empty edits after sanitization are rejected and leave the array unchanged.
 */
export function updateQuoteText(
  quotes: readonly QuoteItem[],
  id: string,
  rawText: string,
): QuoteItem[] {
  const text = sanitizeQuoteText(rawText);
  if (!text) return [...quotes];
  let changed = false;
  const next = quotes.map((q) => {
    if (q.id !== id) return q;
    changed = true;
    return { ...q, text, edited: true };
  });
  return changed ? next : [...quotes];
}

export function removeQuote(quotes: readonly QuoteItem[], id: string): QuoteItem[] {
  return quotes.filter((q) => q.id !== id);
}

/**
 * Format quotes as plain-text blockquotes prepended to the user's message.
 */
export function formatPromptWithQuotes(quotes: readonly QuoteItem[], prompt: string): string {
  const cleanPrompt = prompt.trim();
  const validQuotes = quotes
    .map((q) => ({ label: q.messageLabel || 'message', text: sanitizeQuoteText(q.text), edited: q.edited }))
    .filter((q) => q.text.length > 0);

  if (validQuotes.length === 0) return prompt;

  const blocks = validQuotes.map((q) => {
    const editedTag = q.edited ? ' (edited)' : '';
    const quotedLines = q.text
      .split(/\r?\n/)
      .map((line) => `> ${line}`)
      .join('\n');
    return `> Quoted from ${q.label}${editedTag}:\n${quotedLines}`;
  });

  const prefix = blocks.join('\n\n');
  return cleanPrompt ? `${prefix}\n\n${cleanPrompt}` : prefix;
}

/**
 * Build a `/btw` question combining the user's question and an optional quoted
 * excerpt, guaranteeing total length <= `maxChars` (default 2000) by capping
 * the quoted excerpt first so the user's question is never silently truncated.
 */
export function buildBtwQuestionWithQuote(
  question: string,
  quote: Pick<QuoteItem, 'messageLabel' | 'text'> | null | undefined,
  maxChars = MAX_BTW_QUESTION,
): string {
  const cleanQuestion = question.trim();
  if (!cleanQuestion) return '';
  if (!quote) return cleanQuestion.slice(0, maxChars);

  const cleanQuote = sanitizeQuoteText(quote.text, maxChars);
  if (!cleanQuote) return cleanQuestion.slice(0, maxChars);

  const label = sanitizeQuoteText(quote.messageLabel || 'chat message', 120) || 'chat message';
  const header = `Excerpt from ${label}:\n"""\n`;
  const footer = `\n"""\n\nQuestion: `;
  const overhead = header.length + footer.length;

  // If the question alone leaves no room for the excerpt, keep the question intact.
  const availableForQuote = maxChars - overhead - cleanQuestion.length;
  if (availableForQuote <= 0) {
    return cleanQuestion.slice(0, maxChars);
  }

  let excerpt = cleanQuote;
  if (excerpt.length > availableForQuote) {
    excerpt = availableForQuote > 1 ? `${excerpt.slice(0, availableForQuote - 1)}…` : excerpt.slice(0, availableForQuote);
  }

  return `${header}${excerpt}${footer}${cleanQuestion}`;
}

/**
 * Format a side-question answer (and optionally its quote) as plain text for
 * composer prefill. Never auto-sends. Marks unbacked answers honestly.
 */
export function buildPromoteText(
  mode: PromoteMode,
  item: { question: string; answer: string; model: string; backed: boolean },
  quote?: Pick<QuoteItem, 'messageLabel' | 'text'> | null,
): string {
  const mark = item.backed ? '' : ' (not backed by recorded data)';
  const answer = item.answer.slice(0, 1500);
  const answerBlock = `Side question: ${item.question}\nAnswer (${item.model}${mark}): ${answer}`;

  if (mode === 'quote_and_answer' && quote) {
    const cleanQuote = sanitizeQuoteText(quote.text);
    if (cleanQuote) {
      const label = quote.messageLabel || 'message';
      const quotedLines = cleanQuote
        .split(/\r?\n/)
        .map((line) => `> ${line}`)
        .join('\n');
      return `> Quoted from ${label}:\n${quotedLines}\n\n${answerBlock}`;
    }
  }

  return answerBlock;
}

/**
 * Whether side-question history may be loaded from or persisted to the gateway.
 * Always false in temporary/ephemeral chats or when sessionId is missing.
 */
export function canPersistBtwHistory(
  ephemeral: boolean,
  sessionId: string | null | undefined,
): boolean {
  if (ephemeral) return false;
  if (!sessionId || !sessionId.trim()) return false;
  return true;
}

/**
 * Stale-request guard: returns true only when the panel is still active and
 * the completed request matches the latest issued request sequence id.
 */
export function isRequestCurrent(
  requestId: number,
  currentId: number,
  active: boolean,
): boolean {
  return active && requestId === currentId;
}

export function isLocalBtwModel(model: BtwModel): boolean {
  return (
    (LOCAL_ENGINES as readonly string[]).includes(model.provider) &&
    (model.residency === 'Local' || model.residency === '')
  );
}

export function btwModelKey(model: BtwModel): string {
  return `${model.provider}::${model.model_id}`;
}
