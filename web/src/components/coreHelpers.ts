// Pure, zero-DOM helpers shared by core web components.
// Keep this module strictly erasable TypeScript so Node 22 can import it directly.

export type MarkdownSegment =
  | { type: 'text'; body: string }
  | { type: 'code'; lang: string; body: string; unclosed?: boolean };

export type ModelPickerNeeds = 'confirm_too_large' | 'replace' | 'confirm_in_use' | 'program';

const MODEL_PICKER_NEEDS = new Set<string>([
  'confirm_too_large',
  'replace',
  'confirm_in_use',
  'program',
]);

/**
 * Reorder a waiting queue item (excluding items currently in `'sending'` state).
 * Returns the full reordered list of IDs, or `null` if the move is out of bounds.
 */
export function reorderWaitingItems<T extends { id: string; state: string }>(
  items: readonly T[],
  waitingIndex: number,
  step: -1 | 1,
): string[] | null {
  const waiting = items.filter((item) => item.state !== 'sending');
  if (!Number.isInteger(waitingIndex) || waitingIndex < 0 || waitingIndex >= waiting.length) {
    return null;
  }
  const targetWaitingIndex = waitingIndex + step;
  if (targetWaitingIndex < 0 || targetWaitingIndex >= waiting.length) {
    return null;
  }
  const fromItem = waiting[waitingIndex];
  const toItem = waiting[targetWaitingIndex];
  const fromIndex = items.indexOf(fromItem);
  const toIndex = items.indexOf(toItem);
  if (fromIndex < 0 || toIndex < 0 || fromIndex === toIndex) {
    return null;
  }
  const ids = items.map((item) => item.id);
  const tmp = ids[fromIndex];
  ids[fromIndex] = ids[toIndex];
  ids[toIndex] = tmp;
  return ids;
}

// Attributes after a language, as in `js title="a"` or `js {1,3}`. Every part
// starts with a space or a brace, so a long line is still read in one pass.
const FENCE_INFO =
  /^[a-zA-Z0-9_+#.-]*(?:[ \t]*\{[^{}`]*\}|[ \t]+[\w.-]+=(?:"[^"`]*"|'[^'`]*'|[^\s`"']+))*$/;
const FENCE_LANG = /^[a-zA-Z0-9_+#.-]*/;
/** What may stand before a fence that starts its line: indent and a list marker. */
const LINE_START = /^[ \t]*(?:(?:[-*+•]|\d+[.)])[ \t]+)?$/;

interface Opening {
  /** Where the backticks start, within the line. */
  at: number;
  ticks: number;
  lang: string;
  /** Words after the language that are not attributes: shown, never dropped. */
  extra?: string;
}

/** The fence a line outside code opens, if it opens one. */
function openingFence(line: string, atLineStart: boolean): Opening | null {
  const runs = [...line.matchAll(/`{3,}/g)];
  if (runs.length === 0) return null;
  const langOf = (info: string) => FENCE_LANG.exec(info)![0] || 'code';
  const first = runs[0];
  if (atLineStart && LINE_START.test(line.slice(0, first.index))) {
    const rest = line.slice(first.index + first[0].length);
    const info = rest.trim();
    // A language right after the backticks may be followed by anything;
    // after a space, only a language and attributes, so that a sentence
    // about ``` stays a sentence.
    if (!rest.includes('`') && (/^[a-zA-Z0-9_+#.-]+($|[ \t{])/.test(rest) || FENCE_INFO.test(info))) {
      const words = info.slice(FENCE_LANG.exec(info)![0].length).trim();
      // A file name is a label; a command written there is code.
      const extra = FENCE_INFO.test(info) || /^\S*[./]\S*$/.test(words) ? undefined : words || undefined;
      return { at: first.index, ticks: first[0].length, lang: langOf(info), extra };
    }
  }
  // At the end of a line with text before it. An even number of runs before
  // it means it is not the second half of ```a pair``` on this line.
  const last = runs[runs.length - 1];
  if (runs.length % 2 === 0) return null;
  const info = line.slice(last.index + last[0].length).trimEnd();
  if (!FENCE_INFO.test(info) || /^[ \t]/.test(info)) return null;
  return { at: last.index, ticks: last[0].length, lang: langOf(info) };
}

/** Where in a line of code the fence that closes it stands, if it does. */
function closingFence(line: string, ticks: number): { at: number; end: number; ownLine: boolean } | null {
  const lastInk = line.trimEnd().length;
  for (const run of line.matchAll(/`{3,}/g)) {
    if (run[0].length < ticks) continue;
    const at = run.index;
    const end = at + run[0].length;
    const before = line.slice(Math.max(0, at - 1), at);
    const after = line.charAt(end);
    const spaceAfter = after === ' ' || after === '\t';
    const atEnd = end >= lastInk;
    if (line.slice(0, at).trim() === '') {
      // ```bash inside a block is part of it; ```Then run. ends it.
      const rest = line.slice(end);
      const opensAnother = !atEnd && !spaceAfter && !/[.!?:,]\s*$/.test(rest) && FENCE_INFO.test(rest.trimEnd());
      if (!opensAnother) return { at, end, ownLine: true };
      return null;
    }
    // Backticks in quotes are part of the code. A quote just before them
    // counts only if it opens a string, so `echo "hi"` can still be closed.
    const opensString = (before === '"' || before === "'") && line.slice(0, at).split(before).length % 2 === 0;
    if (opensString || before === '\\' || after === '"' || after === "'") continue;
    // Before the end of the line it closes only when it is stuck to the code
    // and followed by something that reads as a sentence.
    const glued = before !== ' ' && before !== '\t';
    if (atEnd || (glued && (spaceAfter || /^(\p{Lu}|[.!?:,]+$)/u.test(line.slice(end).trimEnd())))) {
      return { at, end, ownLine: false };
    }
  }
  return null;
}

/**
 * Split markdown into plain text and fenced code segments. A fence may share
 * its line with text or code. An unclosed fence (a reply still being written)
 * is code to the end. Each line is read once.
 */
export function splitMarkdownFences(text: string): MarkdownSegment[] {
  if (!text) return [];
  const segments: MarkdownSegment[] = [];
  let textStart = 0;
  let code: { ticks: number; lang: string; extra?: string; start: number } | null = null;
  const withExtra = (extra: string | undefined, body: string) =>
    extra === undefined ? body : body ? `${extra}\n${body}` : extra;
  let pos = 0;

  while (pos < text.length) {
    const newline = text.indexOf('\n', pos);
    const next = newline < 0 ? text.length : newline + 1;
    const end = newline < 0 ? text.length : text[newline - 1] === '\r' ? newline - 1 : newline;
    const line = text.slice(pos, Math.max(pos, end));
    const atLineStart = pos === 0 || text[pos - 1] === '\n';

    if (code) {
      const close = closingFence(line, code.ticks);
      if (!close) {
        pos = next;
        continue;
      }
      let body = text.slice(code.start, close.ownLine ? pos : pos + close.at);
      if (close.ownLine) body = body.replace(/\r?\n$/, '');
      segments.push({ type: 'code', lang: code.lang, body: withExtra(code.extra, body) });
      code = null;
      // What follows the fence on its line is text, and may open a block again.
      pos = line.slice(close.end).trim() === '' ? next : pos + close.end;
      textStart = pos;
      continue;
    }

    // Only a finished line opens a block: its language may still be arriving.
    const open = newline < 0 ? null : openingFence(line, atLineStart);
    if (open) {
      const fenceAt = pos + open.at;
      const before = text.slice(textStart, fenceAt);
      // Words and list markers before the fence stay; indent and blank lines go.
      if (before.trim() !== '') segments.push({ type: 'text', body: before });
      code = { ticks: open.ticks, lang: open.lang, extra: open.extra, start: next };
    }
    pos = next;
  }

  if (code) {
    const body = withExtra(code.extra, text.slice(code.start).replace(/\r?\n$/, ''));
    segments.push({ type: 'code', lang: code.lang, body, unclosed: true });
  } else if (textStart < text.length) {
    segments.push({ type: 'text', body: text.slice(textStart) });
  }
  return segments;
}

/**
 * For a button where the last press counts. Each call is a press; what it
 * returns says whether that press is still the newest, so an answer that comes
 * back late for an earlier one is left alone.
 */
export function pressCounter(): () => () => boolean {
  let newest = 0;
  return () => {
    const mine = ++newest;
    return () => mine === newest;
  };
}

/**
 * Holds back a request only while the very same one is on its way, and only for
 * a load: everything else, above all Cancel and Unload, is always sent.
 * Returns what to call when the request is over, or null when it is held back.
 */
export function sendGate(): (url: string, body: unknown) => (() => void) | null {
  const onTheWay = new Set<string>();
  return (url, body) => {
    if (url !== '/api/model-picker/load') return () => {};
    const key = JSON.stringify(body);
    if (onTheWay.has(key)) return null;
    onTheWay.add(key);
    return () => void onTheWay.delete(key);
  };
}

/**
 * One change with its control disabled. The control is free again before
 * `after` (reloading the list, say) starts, however long that takes.
 */
export async function withControlHeld(
  hold: (held: boolean) => void,
  change: () => Promise<boolean>,
  after: () => Promise<unknown>,
): Promise<void> {
  let changed = false;
  hold(true);
  try {
    changed = await change();
  } finally {
    hold(false);
  }
  if (changed) await after();
}

/**
 * Bring an element into view. Returns nothing on purpose: `scrollIntoView` is a
 * Promise in some browsers, and an effect that returns it has it called as a
 * clean-up, which empties the page.
 */
export function bringIntoView(element: { scrollIntoView(options: { block: 'nearest' }): unknown } | null): void {
  element?.scrollIntoView({ block: 'nearest' });
}

const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const hasStrings = (value: Record<string, unknown>, keys: string[]) => keys.every((k) => typeof value[k] === 'string');

/** The figures of a model, each with where it comes from. */
const MODEL_FIELDS = [
  'disk_gb',
  'memory_gb',
  'quant',
  'declared_ctx',
  'loaded_ctx',
  'loaded',
  'licence',
  'tok_per_sec',
  'capabilities',
];

/** A model list with what the picker reads from it. An empty list is one. */
export function isModelList(data: unknown): boolean {
  if (!isObject(data) || !Array.isArray(data.entries) || !Array.isArray(data.notes) || !isObject(data.choice)) {
    return false;
  }
  if (!Array.isArray(data.choice.reasons) || !Array.isArray(data.choice.runners_up)) return false;
  return data.entries.every(
    (entry) =>
      isObject(entry) &&
      hasStrings(entry, ['provider', 'model_id', 'name']) &&
      isObject(entry.fit) &&
      MODEL_FIELDS.every((field) => isObject(entry[field])),
  );
}

/** The queue of waiting messages. */
export function isQueueList(data: unknown): boolean {
  return (
    isObject(data) &&
    typeof data.running === 'boolean' &&
    Array.isArray(data.items) &&
    data.items.every((item) => isObject(item) && hasStrings(item, ['id', 'state', 'text']))
  );
}

/** One answered side question. */
export function isSideAnswer(data: unknown): boolean {
  return isObject(data) && hasStrings(data, ['id', 'question', 'answer']) && typeof data.backed === 'boolean';
}

/** What to say when a request for the model list failed without an answer. */
export function listFailureText(signal: { aborted: boolean } | undefined): string {
  return signal?.aborted ? 'The list of models took too long. Press Refresh to try again.' : 'The gateway could not be reached.';
}

/**
 * Parse an optional non-negative finite number from a filter input string.
 * Whitespace-only strings return `null` instead of coercing to `0`.
 */
export function parseOptionalPositiveInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (trimmed === '') return null;
  const n = Number(trimmed);
  if (!Number.isFinite(n) || n < 0) return null;
  return n;
}

/**
 * Type guard verifying a gateway `needs` confirmation kind before indexing `ANSWER`.
 */
export function isValidModelPickerNeeds(needs: unknown): needs is ModelPickerNeeds {
  return typeof needs === 'string' && MODEL_PICKER_NEEDS.has(needs);
}

/**
 * Format offloaded byte counts for the context tuck chip.
 * Returns `'Unknown size'` for `NaN`, negative, non-finite, or non-numeric values.
 */
export function formatTuckBytes(bytes: unknown): string {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) {
    return 'Unknown size';
  }
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

/**
 * Format a `/btw` cost_usd value to 5 decimal places, or `null` if unavailable/invalid.
 */
export function formatBtwCost(costUsd: unknown): string | null {
  if (typeof costUsd !== 'number' || !Number.isFinite(costUsd) || costUsd < 0) {
    return null;
  }
  return costUsd.toFixed(5);
}
