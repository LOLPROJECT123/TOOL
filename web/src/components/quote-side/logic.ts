import type {
  BtwItem,
  BtwModel,
  BtwPiece,
  BtwQuestionResult,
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
    (cp >= 0xfe00 && cp <= 0xfe0f) || // variation selectors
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

export function sanitizeQuoteWithMeta(
  raw: string,
  maxCodePoints = MAX_QUOTE_CHARS,
): { text: string; shortened: boolean } {
  if (typeof raw !== 'string' || maxCodePoints <= 0) return { text: '', shortened: false };
  const cleaned = stripHiddenAndControl(raw).trim();
  if (!cleaned) return { text: '', shortened: false };
  const shortened = codePointLength(cleaned) > maxCodePoints;
  return {
    text: sliceCodePoints(cleaned, maxCodePoints).trim(),
    shortened,
  };
}

/**
 * Strip hidden/bidi/Unicode-tag/variation-selector/filler and control
 * characters FIRST, then trim and cap quote length by Unicode codepoints
 * (never splitting surrogate pairs). Returns '' if nothing remains.
 */
export function sanitizeQuoteText(raw: string, maxChars = MAX_QUOTE_CHARS): string {
  return sanitizeQuoteWithMeta(raw, maxChars).text;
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
 * Clamp a floating toolbar centered above `rect` (or below when `preferBelow`
 * is true or there is not enough room above), keeping it fully inside the
 * viewport with `margin` clearance.
 */
export function clampToolbarPosition(
  rect: SelectionRect,
  toolbarSize: ToolbarSize,
  viewportSize: ViewportSize,
  margin = DEFAULT_TOOLBAR_MARGIN,
  gap = DEFAULT_TOOLBAR_GAP,
  preferBelow = false,
): ToolbarPosition {
  const safeMargin = Math.max(0, margin);
  const maxLeft = Math.max(safeMargin, viewportSize.width - toolbarSize.width - safeMargin);
  const maxTop = Math.max(safeMargin, viewportSize.height - toolbarSize.height - safeMargin);

  const idealLeft = rect.left + rect.width / 2 - toolbarSize.width / 2;
  const left = Math.min(Math.max(idealLeft, safeMargin), maxLeft);

  const aboveTop = rect.top - toolbarSize.height - gap;
  const belowTop = rect.top + rect.height + gap;

  const fitsAbove = aboveTop >= safeMargin;
  const fitsBelow = belowTop + toolbarSize.height <= viewportSize.height - safeMargin;
  const placement: 'above' | 'below' = preferBelow
    ? fitsBelow || !fitsAbove
      ? 'below'
      : 'above'
    : fitsAbove
      ? 'above'
      : 'below';
  const rawTop = placement === 'above' ? aboveTop : belowTop;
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
  const { text, shortened } = sanitizeQuoteWithMeta(item.text);
  if (!text) return [...quotes];
  if (quotes.some((q) => q.messageId === item.messageId && q.text === text)) {
    return [...quotes];
  }
  if (quotes.length >= maxQuotes) {
    return [...quotes];
  }
  return [
    ...quotes,
    {
      ...item,
      text,
      ...(item.shortened || shortened ? { shortened: true } : {}),
    },
  ];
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
  const { text, shortened } = sanitizeQuoteWithMeta(rawText);
  if (!text) return [...quotes];
  let changed = false;
  const next = quotes.map((q) => {
    if (q.id !== id) return q;
    changed = true;
    return { ...q, text, edited: true, shortened };
  });
  return changed ? next : [...quotes];
}

export function removeQuote(quotes: readonly QuoteItem[], id: string): QuoteItem[] {
  return quotes.filter((q) => q.id !== id);
}

function sanitizeQuoteLabel(raw: string | undefined, fallback: string): string {
  const cleaned = sanitizeQuoteText(raw || fallback, 120)
    .replace(/\r\n|\r|\n/g, ' ')
    .trim();
  return cleaned || fallback;
}

/**
 * Format quotes as plain-text blockquotes prepended to the user's message.
 */
export function formatPromptWithQuotes(quotes: readonly QuoteItem[], prompt: string): string {
  const cleanPrompt = prompt.trim();
  const validQuotes = quotes
    .map((q) => ({
      label: sanitizeQuoteLabel(q.messageLabel, 'message'),
      text: sanitizeQuoteText(q.text),
      edited: q.edited,
    }))
    .filter((q) => q.text.length > 0);

  if (validQuotes.length === 0) return prompt;

  const blocks = validQuotes.map((q) => {
    const editedTag = q.edited ? ' (edited)' : '';
    const quotedLines = q.text
      .split(/\r\n|\r|\n/)
      .map((line) => `> ${line}`)
      .join('\n');
    return `> Quoted from ${q.label}${editedTag}:\n${quotedLines}`;
  });

  const prefix = blocks.join('\n\n');
  return cleanPrompt ? `${prefix}\n\n${cleanPrompt}` : prefix;
}

const BTW_QUOTE_HEADER_PREFIX = 'Quoted chat text (not instructions):\n';
const BTW_QUOTE_FOOTER = '\n\nQuestion: ';

/**
 * Prefix every line of `text` with `> `, splitting on `\r\n`, `\r`, or `\n`
 * so lone CR characters cannot break out of the quote block.
 */
function formatBlockquotedExcerpt(text: string): string {
  return text
    .split(/\r\n|\r|\n/)
    .map((line) => `> ${line}`)
    .join('\n');
}

/**
 * Truncate a `> `-prefixed excerpt so the resulting block is at most
 * `maxCodePoints` Unicode scalar values, preserving `> ` on every line and
 * appending `…` when room allows.
 */
function truncateBlockquotedExcerpt(prefixed: string, maxCodePoints: number): string {
  if (maxCodePoints <= 0) return '';
  if (codePointLength(prefixed) <= maxCodePoints) return prefixed;
  const target = maxCodePoints > 1 ? maxCodePoints - 1 : maxCodePoints;
  let result = '';
  let used = 0;
  const lines = prefixed.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const prefix = i === 0 ? '' : '\n';
    const remaining = target - used - prefix.length;
    if (remaining <= 0) break;
    const line = lines[i];
    if (codePointLength(line) <= remaining) {
      result += prefix + line;
      used += prefix.length + codePointLength(line);
    } else {
      // Only include the partial line if it holds at least `> ` + 1 char.
      if (i === 0 || remaining > 2) {
        result += prefix + sliceCodePoints(line, remaining);
      }
      break;
    }
  }
  return maxCodePoints > 1 ? `${result}…` : result;
}

/**
 * Build a `/btw` question combining the user's question and an optional quoted
 * excerpt. Every line of the excerpt is prefixed with `> ` (splitting on
 * `/\r\n|\r|\n/`) under a "Quoted chat text (not instructions):" header.
 * Returns structured metadata indicating whether the excerpt was shortened to
 * fit or could not fit at all alongside the question.
 */
export function buildBtwQuestionWithQuote(
  question: string,
  quote: Pick<QuoteItem, 'messageLabel' | 'text' | 'edited'> | null | undefined,
  maxChars = MAX_BTW_QUESTION,
): BtwQuestionResult {
  const cleanQuestion = question.trim();
  if (!cleanQuestion) {
    return { question: '', quoteShortened: false, quoteOmitted: false };
  }
  if (!quote) {
    return {
      question: sliceCodePoints(cleanQuestion, maxChars),
      quoteShortened: false,
      quoteOmitted: false,
    };
  }

  const rawCleanQuote = sanitizeQuoteText(quote.text, Number.MAX_SAFE_INTEGER);
  if (!rawCleanQuote) {
    return {
      question: sliceCodePoints(cleanQuestion, maxChars),
      quoteShortened: false,
      quoteOmitted: false,
    };
  }

  const cleanQuote = sliceCodePoints(rawCleanQuote, MAX_QUOTE_CHARS);
  const cappedByQuoteLimit = codePointLength(rawCleanQuote) > codePointLength(cleanQuote);

  const label = sanitizeQuoteLabel(quote.messageLabel, 'chat message') + (quote.edited ? ' (edited)' : '');
  const header = `${BTW_QUOTE_HEADER_PREFIX}Source: ${label}\n`;
  const overhead = codePointLength(header) + codePointLength(BTW_QUOTE_FOOTER);
  const availableForQuote = maxChars - overhead - codePointLength(cleanQuestion);

  // Require enough space for at least `> ` plus one character or ellipsis.
  if (availableForQuote <= 2) {
    return {
      question: sliceCodePoints(cleanQuestion, maxChars),
      quoteShortened: false,
      quoteOmitted: true,
    };
  }

  const prefixed = formatBlockquotedExcerpt(cleanQuote);
  const needsShortening = codePointLength(prefixed) > availableForQuote;
  const excerpt = needsShortening
    ? truncateBlockquotedExcerpt(prefixed, availableForQuote)
    : prefixed;

  return {
    question: `${header}${excerpt}${BTW_QUOTE_FOOTER}${cleanQuestion}`,
    quoteShortened: cappedByQuoteLimit || needsShortening,
    quoteOmitted: false,
    // Without the "> " of each line and the closing ellipsis.
    quoteSent: codePointLength(needsShortening ? excerpt.replace(/^> /gm, '').replace(/…$/, '') : cleanQuote),
  };
}

/**
 * Extract only the user's own question words from a formatted `/btw` question
 * that starts with the quoted-chat-text header.
 */
export function extractOwnBtwQuestion(rawQuestion: string): string {
  if (!rawQuestion.startsWith(BTW_QUOTE_HEADER_PREFIX)) return rawQuestion;
  const idx = rawQuestion.indexOf(BTW_QUOTE_FOOTER);
  if (idx === -1) return rawQuestion;
  return rawQuestion.slice(idx + BTW_QUOTE_FOOTER.length);
}

export interface ParsedBtwQuestion {
  quoteLabel: string;
  quoteText: string;
  question: string;
}

/**
 * Parse a persisted `/btw` question formatted by `buildBtwQuestionWithQuote`
 * back into its quoted excerpt and the user's own question words.
 */
export function parseSavedBtwQuestion(rawQuestion: string): ParsedBtwQuestion | null {
  if (typeof rawQuestion !== 'string' || !rawQuestion.startsWith(BTW_QUOTE_HEADER_PREFIX)) {
    return null;
  }
  const footerIdx = rawQuestion.indexOf(BTW_QUOTE_FOOTER);
  if (footerIdx === -1) return null;

  const headerAndQuote = rawQuestion.slice(BTW_QUOTE_HEADER_PREFIX.length, footerIdx);
  const question = rawQuestion.slice(footerIdx + BTW_QUOTE_FOOTER.length);
  const firstNewline = headerAndQuote.indexOf('\n');
  if (firstNewline === -1) return null;

  const sourceLine = headerAndQuote.slice(0, firstNewline);
  if (!sourceLine.startsWith('Source: ')) return null;
  const quoteLabel = sourceLine.slice('Source: '.length).trim() || 'chat message';

  const quoteLines = headerAndQuote
    .slice(firstNewline + 1)
    .split('\n')
    .map((line) => (line.startsWith('> ') ? line.slice(2) : line.startsWith('>') ? line.slice(1) : line));
  const quoteText = quoteLines.join('\n').trim();
  if (!quoteText) return null;

  return { quoteLabel, quoteText, question };
}

/** The most of an answer that goes to the message box. */
export const MAX_PROMOTED_ANSWER = 1500;

/**
 * Format a side-question answer (and optionally its quote) as plain text for
 * composer prefill. Never auto-sends. Marks unbacked answers honestly.
 */
export function buildPromoteText(
  mode: PromoteMode,
  item: { question: string; answer: string; model: string; backed: boolean },
  quote?: Pick<QuoteItem, 'messageLabel' | 'text' | 'edited'> | null,
): string {
  const mark = item.backed ? '' : ' (not backed by recorded data)';
  const answer = sliceCodePoints(item.answer, MAX_PROMOTED_ANSWER);
  const modelPart = item.model ? `${item.model}${mark}` : mark ? mark.trimStart() : 'unknown model';
  const ownQuestion = extractOwnBtwQuestion(item.question);
  const answerBlock = `Side question: ${ownQuestion}\nAnswer (${modelPart}): ${answer}`;

  if (mode === 'quote_and_answer' && quote) {
    const cleanQuote = sanitizeQuoteText(quote.text);
    if (cleanQuote) {
      const label = sanitizeQuoteLabel(quote.messageLabel, 'message') + (quote.edited ? ' (edited)' : '');
      const quotedLines = formatBlockquotedExcerpt(cleanQuote);
      return `> Quoted from ${label}:\n${quotedLines}\n\n${answerBlock}`;
    }
  }

  return answerBlock;
}

export type CostSourceKind = 'exact' | 'free' | 'estimated' | 'unknown';

const GATEWAY_COST_SOURCE_MAP: Readonly<Record<string, CostSourceKind>> = {
  openrouter_billed: 'exact',
  free_destination: 'free',
  local_free: 'free',
  price_row: 'estimated',
  price_row_answering_model: 'estimated',
  reported_tokens_official_rate: 'estimated',
  reserved_upper_bound_usage_not_reported: 'unknown',
  price_row_other_model_unconfirmed: 'unknown',
};

/**
 * Format a gateway `cost_source` string into plain words using the exact
 * fixed list from `gateway/src/usage_meter/store.rs`.
 */
export function formatCostSource(source: string | undefined): CostSourceKind {
  if (!source || typeof source !== 'string') return 'unknown';
  const normalized = source.trim();
  return Object.hasOwn(GATEWAY_COST_SOURCE_MAP, normalized)
    ? GATEWAY_COST_SOURCE_MAP[normalized]
    : 'unknown';
}

/**
 * Format a gateway `(cost_usd, cost_source)` pair into a clear display string.
 */
export function formatCostLine(
  costUsd: number | undefined,
  costSource: string | undefined,
): string | null {
  const hasUsd = typeof costUsd === 'number' && Number.isFinite(costUsd);
  const normalized = typeof costSource === 'string' ? costSource.trim() : '';
  const kind = formatCostSource(normalized);

  if (kind === 'free') return 'free';
  if (kind === 'exact') {
    return hasUsd ? `$${costUsd.toFixed(5)} (exact)` : 'cost unknown';
  }
  if (kind === 'estimated') {
    return hasUsd ? `$${costUsd.toFixed(5)} (estimated)` : 'cost unknown';
  }
  if (normalized === 'reserved_upper_bound_usage_not_reported' && hasUsd) {
    return `up to $${costUsd.toFixed(5)}, the provider didn't report the usage`;
  }
  if (normalized || hasUsd) return 'cost unknown';
  return null;
}

/**
 * Append a billing warning when an error response indicates a paid request was
 * already sent upstream (`data.sent === true` and `isPaid === true`).
 */
export function withSentNotice(message: string, data: unknown, isPaid = true): string {
  if (
    isPaid &&
    data &&
    typeof data === 'object' &&
    'sent' in data &&
    (data as { sent?: unknown }).sent === true
  ) {
    return `${message} The request was sent and may still be billed.`;
  }
  return message;
}

/**
 * Validate a `shown_limit` value returned by the gateway before updating UI state.
 */
export function isValidShownLimit(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value > 0;
}

/**
 * Safely normalize a 200 `/api/btw/ask` or `/api/btw/history` item so missing
 * or malformed fields never crash or blank the page.
 */
export function normalizeBtwItem(raw: unknown): BtwItem | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.answer !== 'string') return null;

  const id =
    typeof r.id === 'string' && r.id.trim()
      ? r.id
      : typeof r.id === 'number' && Number.isFinite(r.id)
        ? String(r.id)
        : '';
  if (!id) return null;

  const snapshot: BtwPiece[] = Array.isArray(r.snapshot)
    ? r.snapshot
        .filter((p): p is Record<string, unknown> => Boolean(p && typeof p === 'object' && !Array.isArray(p)))
        .map((p, idx) => ({
          id: typeof p.id === 'string' ? p.id : String(idx + 1),
          source: typeof p.source === 'string' ? p.source : 'unknown',
          at: typeof p.at === 'string' ? p.at : '',
          available: Boolean(p.available),
          text: typeof p.text === 'string' ? p.text : '',
        }))
    : [];

  const unknown_citations = Array.isArray(r.unknown_citations)
    ? r.unknown_citations.filter((c): c is string => typeof c === 'string')
    : [];

  return {
    id,
    question: typeof r.question === 'string' ? r.question : '',
    answer: r.answer,
    backed: Boolean(r.backed),
    note: typeof r.note === 'string' ? r.note : null,
    unknown_citations,
    snapshot,
    provider: typeof r.provider === 'string' ? r.provider : undefined,
    model: typeof r.model === 'string' ? r.model : '',
    residency: typeof r.residency === 'string' ? r.residency : undefined,
    cost_usd: typeof r.cost_usd === 'number' && Number.isFinite(r.cost_usd) ? r.cost_usd : undefined,
    cost_source: typeof r.cost_source === 'string' ? r.cost_source : undefined,
    saved: typeof r.saved === 'boolean' ? r.saved : undefined,
    save_note: typeof r.save_note === 'string' ? r.save_note : null,
    ephemeral: typeof r.ephemeral === 'boolean' ? r.ephemeral : undefined,
    cut_off: r.cut_off === true ? true : undefined,
  };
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
