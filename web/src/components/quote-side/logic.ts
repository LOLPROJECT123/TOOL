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

/**
 * Whether a Unicode scalar value hides, reorders, or spoofs text (matches
 * gateway `hides_text`) or is a non-newline/tab control character.
 */
function isHiddenOrControlCodePoint(cp: number): boolean {
  // ASCII C0 controls (except \t=9, \n=10, \r=13), DEL (0x7F), and C1 controls (0x80..0x9F).
  if ((cp <= 0x1f && cp !== 0x09 && cp !== 0x0a && cp !== 0x0d) || (cp >= 0x7f && cp <= 0x9f)) {
    return true;
  }
  return (
    cp === 0x00ad || // soft hyphen
    cp === 0x034f || // combining grapheme joiner
    cp === 0x061c || // Arabic letter mark
    cp === 0x115f || // Hangul choseong filler
    cp === 0x1160 || // Hangul jungseong filler
    cp === 0x17b4 || // Khmer vowel inherent Aq
    cp === 0x17b5 || // Khmer vowel inherent Aa
    (cp >= 0x180b && cp <= 0x180f) || // Mongolian free variation selectors / vowel sep
    (cp >= 0x200b && cp <= 0x200f) || // zero-width & directional marks
    (cp >= 0x2028 && cp <= 0x202e) || // line/paragraph separators & bidi overrides
    (cp >= 0x2060 && cp <= 0x206f) || // word joiner, invisible ops, bidi isolates
    cp === 0x3164 || // Hangul filler
    cp === 0xfeff || // BOM / ZWNBSP
    cp === 0xffa0 || // halfwidth Hangul filler
    (cp >= 0xfff9 && cp <= 0xfffc) || // interlinear annotation / object replacement
    (cp >= 0x1d173 && cp <= 0x1d17a) || // musical symbol formatting
    (cp >= 0xe0000 && cp <= 0xe0fff) // Unicode tags
  );
}

/**
 * Count Unicode scalar values (codepoints), skipping lone UTF-16 surrogates.
 * Matches Rust `str::chars().count()`.
 */
export function codePointLength(input: string): number {
  let count = 0;
  for (let i = 0; i < input.length; i++) {
    const code = input.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = input.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        count++;
        i++;
      }
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) {
      continue;
    }
    count++;
  }
  return count;
}

/**
 * Slice a string to at most `maxCodePoints` valid Unicode scalar values,
 * never splitting a surrogate pair and skipping lone surrogates.
 */
export function sliceCodePoints(input: string, maxCodePoints: number): string {
  if (maxCodePoints <= 0) return '';
  let out = '';
  let count = 0;
  for (let i = 0; i < input.length && count < maxCodePoints; i++) {
    const code = input.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = input.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += input.slice(i, i + 2);
        count++;
        i++;
      }
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) {
      continue;
    }
    out += input[i];
    count++;
  }
  return out;
}

function stripHiddenAndControl(input: string): string {
  let out = '';
  for (let i = 0; i < input.length; i++) {
    const code = input.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = input.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        const cp = 0x10000 + ((code - 0xd800) << 10) + (next - 0xdc00);
        if (!isHiddenOrControlCodePoint(cp)) {
          out += input.slice(i, i + 2);
        }
        i++;
      }
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) {
      continue;
    }
    if (!isHiddenOrControlCodePoint(code)) {
      out += input[i];
    }
  }
  return out;
}

/**
 * Trim and cap quote length FIRST (by Unicode codepoints, never splitting
 * surrogate pairs), then strip hidden/bidi/Unicode-tag/filler and control
 * characters. Returns '' if nothing remains.
 */
export function sanitizeQuoteText(raw: string, maxChars = MAX_QUOTE_CHARS): string {
  if (typeof raw !== 'string' || maxChars <= 0) return '';
  const bounded = sliceCodePoints(raw.trim(), maxChars);
  if (!bounded) return '';
  return stripHiddenAndControl(bounded).trim();
}

/**
 * Parse Quote (`Ctrl+L` / `Cmd+L`) and Side Question (`Ctrl+E` / `Cmd+E`).
 * Requires exactly one of Ctrl or Meta (not both), and ignores events with
 * Alt, Shift, or active IME composition.
 */
export function parseQuoteShortcut(event: KeyboardShortcutLike): QuoteShortcutAction | null {
  if (event.isComposing) return null;
  if (event.altKey || event.shiftKey) return null;
  const hasPrimaryModifier = Boolean(event.ctrlKey) !== Boolean(event.metaKey);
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
  if (!quote) return sliceCodePoints(cleanQuestion, maxChars);

  const cleanQuote = sanitizeQuoteText(quote.text, maxChars);
  if (!cleanQuote) return sliceCodePoints(cleanQuestion, maxChars);

  const label = sanitizeQuoteText(quote.messageLabel || 'chat message', 120) || 'chat message';
  const header = `Excerpt from ${label}:\n"""\n`;
  const footer = `\n"""\n\nQuestion: `;
  const overhead = codePointLength(header) + codePointLength(footer);

  // If the question alone leaves no room for the excerpt, keep the question intact.
  const availableForQuote = maxChars - overhead - codePointLength(cleanQuestion);
  if (availableForQuote <= 0) {
    return sliceCodePoints(cleanQuestion, maxChars);
  }

  let excerpt = cleanQuote;
  if (codePointLength(excerpt) > availableForQuote) {
    excerpt =
      availableForQuote > 1
        ? `${sliceCodePoints(excerpt, availableForQuote - 1)}…`
        : sliceCodePoints(excerpt, availableForQuote);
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
  const answer = sliceCodePoints(item.answer, 1500);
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
 * Fail-closed check: paid/third-party side-question models are allowed only in
 * non-ephemeral chats whose effective privacy class is explicitly `'api_ok'`.
 */
export function isPaidBtwAllowed(
  ephemeral: boolean,
  privacyClass: string | null | undefined,
): boolean {
  return !ephemeral && privacyClass === 'api_ok';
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
