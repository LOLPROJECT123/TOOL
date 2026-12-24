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

/**
 * Split markdown into plain text and fenced code segments.
 * Handles LF, CRLF, trailing spaces on fence lines, and unclosed trailing streaming fences.
 */
export function splitMarkdownFences(text: string): MarkdownSegment[] {
  if (!text) return [];
  const segments: MarkdownSegment[] = [];
  const openFenceRegex = /^[ \t]*```([a-zA-Z0-9_+-]*)[ \t]*\r?\n/gm;
  const closeFenceRegex = /^[ \t]*```[ \t]*(?=\r?\n|$)/gm;

  let cursor = 0;
  let openMatch: RegExpExecArray | null;

  while (cursor < text.length) {
    openFenceRegex.lastIndex = cursor;
    openMatch = openFenceRegex.exec(text);
    if (!openMatch) {
      segments.push({ type: 'text', body: text.slice(cursor) });
      break;
    }

    if (openMatch.index > cursor) {
      segments.push({ type: 'text', body: text.slice(cursor, openMatch.index) });
    }

    const lang = openMatch[1] || 'code';
    const bodyStart = openFenceRegex.lastIndex;

    closeFenceRegex.lastIndex = bodyStart;
    const closeMatch = closeFenceRegex.exec(text);

    if (!closeMatch) {
      // Unclosed trailing fence (e.g., streaming response in progress).
      segments.push({
        type: 'code',
        lang,
        body: text.slice(bodyStart).replace(/\r?\n$/, ''),
        unclosed: true,
      });
      break;
    }

    const body = text.slice(bodyStart, closeMatch.index).replace(/\r?\n$/, '');
    segments.push({ type: 'code', lang, body });
    cursor = closeMatch.index + closeMatch[0].length;
    // Consume the newline right after a closing fence line when present.
    if (text.startsWith('\r\n', cursor)) cursor += 2;
    else if (text[cursor] === '\n') cursor += 1;
  }

  return segments;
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
