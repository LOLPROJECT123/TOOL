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
// starts with a space or a brace, and a brace always starts a part of its own
// (`key={id}` is `key=` and `{id}`), so each character can be read in one way
// only. Otherwise a failing match tries every way, which takes forever.
const FENCE_INFO =
  /^[a-zA-Z0-9_+#.-]*(?:[ \t]*\{[^{}`]*\}|[ \t]+[\w.-]+=(?:"[^"`]*"|'[^'`]*'|[^\s`"'{}]+|(?=\{)))*$/;
/** What may stand before a fence that starts its line: indent and a list marker. */
const LINE_START = /^[ \t]*(?:(?:[-*+•]|\d+[.)])[ \t]+)?$/;

interface Opening {
  /** Where the backticks start, within the line. */
  at: number;
  ticks: number;
  /** All that is written after the backticks: the block's label. */
  lang: string;
}

/** The fence a line outside code opens, if it opens one. */
function openingFence(line: string, atLineStart: boolean): Opening | null {
  const runs = [...line.matchAll(/`{3,}/g)];
  if (runs.length === 0) return null;
  const first = runs[0];
  if (atLineStart && LINE_START.test(line.slice(0, first.index))) {
    const rest = line.slice(first.index + first[0].length);
    const info = rest.trim();
    // Right after the backticks, anything that starts like a language and does
    // not end like a sentence; after a space, only a language and attributes.
    const opens = FENCE_INFO.test(info) || (/^[a-zA-Z0-9_+#.{-]/.test(rest) && !/[.!?]$/.test(info));
    if (opens && !rest.includes('`')) return { at: first.index, ticks: first[0].length, lang: info || 'code' };
  }
  // At the end of a line with text before it. An even number of runs before
  // it means it is not the second half of ```a pair``` on this line.
  const last = runs[runs.length - 1];
  if (runs.length % 2 === 0) return null;
  const info = line.slice(last.index + last[0].length).trimEnd();
  if (!FENCE_INFO.test(info) || /^[ \t]/.test(info)) return null;
  return { at: last.index, ticks: last[0].length, lang: info || 'code' };
}

/** A quote opens a string at the start of a word, also after r, b, f or u. */
const BEFORE_STRING = /(?:^|[^\w])(?:[rRbBfFuU]{1,2})?$/;

/** The strings of a line of code, each as the places of its two quotes. */
function strings(line: string): Array<[number, number]> {
  const found: Array<[number, number]> = [];
  let quote = '';
  let from = 0;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote) {
      if (ch === '\\') i++;
      else if (ch === quote) {
        found.push([from, i]);
        quote = '';
      }
    } else if ((ch === '"' || ch === "'") && BEFORE_STRING.test(line.slice(Math.max(0, i - 3), i))) {
      quote = ch;
      from = i;
    }
  }
  return found;
}

interface Mark {
  /** Where the backticks start and end, within the line. */
  at: number;
  end: number;
  /** Nothing follows on the line. */
  bare: boolean;
  /** It reads as the opening of a block inside this one. */
  inner: boolean;
}

/**
 * The fence in a line of code, if it has one: any run at least as long as the
 * opening one that does not stand inside a string. When it is not clear whether
 * text belongs to the code, it is better shown as text.
 */
function fenceInCode(line: string, ticks: number): Mark | null {
  const quoted = strings(line);
  let next = 0;
  for (const run of line.matchAll(/`{3,}/g)) {
    if (run[0].length < ticks) continue;
    const at = run.index;
    while (next < quoted.length && quoted[next][1] < at) next++;
    if (next < quoted.length && quoted[next][0] < at) continue;
    const end = at + run[0].length;
    const rest = line.slice(end).trimEnd();
    const inner =
      /^[a-z]/.test(rest) &&
      !/[.!?:,]$/.test(rest) &&
      (FENCE_INFO.test(rest) || /^[\w+#.-]+:\S*$/.test(rest)) &&
      LINE_START.test(line.slice(0, at));
    return { at, end, bare: rest === '', inner };
  }
  return null;
}

/**
 * Split markdown into plain text and fenced code segments. A fence may share
 * its line with text or code. An unclosed fence (a reply still being written)
 * is code to the end.
 *
 * Blocks opened inside a block are counted, so that a bare fence closes the
 * inner one first. If the outer block then never closes, it ends at the first
 * such fence instead, and counting stops for the rest of the text.
 */
export function splitMarkdownFences(text: string): MarkdownSegment[] {
  if (!text) return [];
  const segments: MarkdownSegment[] = [];
  let textStart = 0;
  type Closing = { from: number; mark: Mark; next: number };
  let code: { ticks: number; lang: string; start: number; depth: number; fallback?: Closing } | null = null;
  let counting = true;
  let pos = 0;

  // Ends the block at the fence in the line that starts at `from`.
  const close = ({ from, mark, next }: Closing) => {
    const ownLine = text.slice(from, from + mark.at).trim() === '';
    let body = text.slice(code!.start, ownLine ? from : from + mark.at);
    if (ownLine) body = body.replace(/\r?\n$/, '');
    segments.push({ type: 'code', lang: code!.lang, body });
    code = null;
    // What follows the fence on its line is text, and may open a block again.
    pos = mark.bare ? next : from + mark.end;
    textStart = pos;
  };

  while (pos < text.length || code?.fallback) {
    if (pos >= text.length) {
      // The outer block never closed. One more pass over what follows, without
      // counting, so this happens once at most.
      counting = false;
      close(code!.fallback!);
      continue;
    }
    const newline = text.indexOf('\n', pos);
    const next = newline < 0 ? text.length : newline + 1;
    const end = newline < 0 ? text.length : text[newline - 1] === '\r' ? newline - 1 : newline;
    const line = text.slice(pos, Math.max(pos, end));
    const atLineStart = pos === 0 || text[pos - 1] === '\n';

    if (code) {
      const mark = fenceInCode(line, code.ticks);
      if (!mark) {
        pos = next;
      } else if (counting && mark.inner) {
        code.depth++;
        pos = next;
      } else if (mark.bare && code.depth > 0) {
        code.depth--;
        code.fallback ??= { from: pos, mark, next };
        pos = next;
      } else {
        close({ from: pos, mark, next });
      }
      continue;
    }

    // Only a finished line opens a block: its language may still be arriving.
    const open = newline < 0 ? null : openingFence(line, atLineStart);
    if (open) {
      const before = text.slice(textStart, pos + open.at);
      // Words and list markers before the fence stay; indent and blank lines go.
      if (before.trim() !== '') segments.push({ type: 'text', body: before });
      code = { ticks: open.ticks, lang: open.lang, start: next, depth: 0 };
    }
    pos = next;
  }

  if (code) {
    const body = text.slice(code.start).replace(/\r?\n$/, '');
    segments.push({ type: 'code', lang: code.lang, body, unclosed: true });
  } else if (textStart < text.length) {
    segments.push({ type: 'text', body: text.slice(textStart) });
  }
  return segments;
}

/** Copy is offered only for a whole block with something in it. */
export const canCopy = (block: { body: string; unclosed?: boolean }): boolean => !block.unclosed && block.body !== '';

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
 * Which button's choice is being checked. The newest press wins: `show` is told
 * where it was pressed, and null once it is answered or dropped. An older press
 * that ends late changes nothing.
 */
export function checks(show: (at: string | null) => void) {
  const press = pressCounter();
  return {
    start(at: string) {
      const newest = press();
      show(at);
      return {
        newest,
        done: () => {
          if (newest()) show(null);
        },
      };
    },
    /** A press still being checked no longer counts. */
    drop() {
      press();
      show(null);
    },
  };
}

/**
 * What a screen reader is told while a choice is being checked: the changed
 * words of a button alone are not read out. `at` is the chat and button that
 * `checks` shows; another chat's check is not said.
 */
export const checkingStatus = (at: string | null, chat: string | null): string =>
  at?.startsWith(`${chat}|`) ? 'Checking…' : '';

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

/** The model that `/api/model-picker/use` says the chat may use. */
export function isPickedModel(data: unknown): boolean {
  return (
    isObject(data) &&
    hasStrings(data, ['provider', 'model_id', 'name']) &&
    data.provider !== '' &&
    data.model_id !== '' &&
    (data.hosted === undefined || typeof data.hosted === 'boolean') &&
    (data.endpoint === undefined || isStringOrNull(data.endpoint))
  );
}

const isStringOrNull = (value: unknown) => value === null || typeof value === 'string';
const isNumberOrNull = (value: unknown) => value === null || typeof value === 'number';
const isInUse = (value: unknown) => value === 'no' || value === 'maybe' || value === 'yes';

/** What an engine is doing and what it said last. */
const isEngineWork = (value: unknown): value is Record<string, unknown> =>
  isObject(value) &&
  (value.busy === null || (isObject(value.busy) && hasStrings(value.busy, ['model', 'action']))) &&
  (value.last === null || (isObject(value.last) && hasStrings(value.last, ['model', 'message'])));

/** What is loaded, with everything the panel reads from it. */
export function isLoadsView(data: unknown): boolean {
  if (!isObject(data) || typeof data.predictive !== 'boolean') return false;
  const { ollama, llamacpp } = data;
  if (!isEngineWork(ollama) || !isEngineWork(llamacpp)) return false;
  const server = llamacpp.server;
  return (
    isObject(server) &&
    typeof server.state === 'string' &&
    isStringOrNull(server.model) &&
    isStringOrNull(server.reason) &&
    isInUse(server.in_use) &&
    // Null means Ollama did not answer; an empty list means nothing is loaded.
    (ollama.loaded === null ||
      (Array.isArray(ollama.loaded) &&
        ollama.loaded.every(
          (m) =>
            isObject(m) &&
            typeof m.model === 'string' &&
            isNumberOrNull(m.memory_gb) &&
            isNumberOrNull(m.gpu_memory_gb) &&
            isStringOrNull(m.until) &&
            isInUse(m.in_use),
        )))
  );
}

/**
 * Read what is loaded. Either `view` is a whole answer and `problem` is empty,
 * or there is no view and `problem` says why.
 */
export async function readLoads(
  ask: () => Promise<{ ok: boolean; status: number; json(): Promise<unknown> }>,
): Promise<{ view: unknown; problem: string }> {
  const failed = (why: string) => ({ view: null, problem: `TOOL could not tell what is loaded. ${why}` });
  let answered = false;
  try {
    const res = await ask();
    answered = true;
    if (!res.ok) {
      const d = await res.json().catch(() => null);
      return failed(isObject(d) && typeof d.error === 'string' ? d.error : `Request failed (HTTP ${res.status}).`);
    }
    const view = await res.json();
    return isLoadsView(view) ? { view, problem: '' } : failed('TOOL could not read the answer.');
  } catch {
    return failed(answered ? 'TOOL could not read the answer.' : 'The gateway could not be reached.');
  }
}

/**
 * What to say when a request failed. `answered` is true when the gateway did
 * reply and its answer could not be read.
 */
export function listFailureText(signal: { aborted: boolean } | undefined, answered = false): string {
  if (signal?.aborted) return 'The list of models took too long. Press Refresh to try again.';
  return answered ? 'TOOL could not read the answer.' : 'The gateway could not be reached.';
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

/** For a queued message whose answer was lost or unreadable: it may be queued. */
export const UNCONFIRMED_ADD =
  'Could not confirm that the message was queued. Sending the same words again adds it once, as long as the reply is still being written and nothing else was queued since.';
