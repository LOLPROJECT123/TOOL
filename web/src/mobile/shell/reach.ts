// What to say when the gateway refuses or does not answer. Plain functions.

export const FORBIDDEN = 'This device may not do this.';
export const UNREACHABLE = "Can't reach Harness.";
export const SIGNED_OUT = 'Not signed in.';

/** The message for a refused request: a 403 is always the same sentence. */
export const problemText = (status: number, data: unknown, otherwise: string): string => {
  if (status === 401) return SIGNED_OUT;
  if (status === 403) return FORBIDDEN;
  const error = (data as { error?: unknown } | null)?.error;
  return typeof error === 'string' && error ? error : `${otherwise} (${status})`;
};

/** The statuses with which the gateway refuses before anything is saved. */
const REFUSED = [400, 401, 403, 404, 409, 413, 415, 422];

/**
 * Whether a change may or may not have happened: so it is with every answer
 * that does not prove a refusal. `null`: not an answer of the gateway at all.
 */
export const answerLost = (status: number | null): boolean => status === null || !REFUSED.includes(status);

export class GatewayProblem extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/** A read that takes longer than this is given up. */
export const READ_MS = 8000;

/**
 * JSON from the gateway, or a `GatewayProblem` with a plain message. Reads
 * have a time limit of `readMs`. Changes don't: giving one up would not undo
 * it.
 */
export async function getJson<T>(url: string, otherwise: string, init?: RequestInit, readMs = READ_MS): Promise<T> {
  const limit = init?.method ? undefined : AbortSignal.timeout(readMs);
  const callerSignal = init?.signal ?? undefined;
  let onCallerAbort: (() => void) | undefined;
  let onLimitAbort: (() => void) | undefined;
  let signal: AbortSignal | undefined;

  if (callerSignal && limit) {
    if (typeof AbortSignal.any === 'function') {
      signal = AbortSignal.any([callerSignal, limit]);
    } else {
      const combined = new AbortController();
      if (callerSignal.aborted) {
        combined.abort(callerSignal.reason);
      } else if (limit.aborted) {
        combined.abort(limit.reason);
      } else {
        onCallerAbort = () => combined.abort(callerSignal.reason);
        onLimitAbort = () => combined.abort(limit.reason);
        callerSignal.addEventListener('abort', onCallerAbort, { once: true });
        limit.addEventListener('abort', onLimitAbort, { once: true });
      }
      signal = combined.signal;
    }
  } else {
    signal = callerSignal ?? limit;
  }

  try {
    let res: Response;
    try {
      res = await fetch(url, signal ? { ...init, signal } : init);
    } catch (e) {
      if (callerSignal?.aborted && !limit?.aborted) throw e;
      throw new GatewayProblem(0, UNREACHABLE);
    }
    const data = await res.json().catch(() => null);
    if (callerSignal?.aborted && !limit?.aborted) {
      throw callerSignal.reason ?? new DOMException('The operation was aborted.', 'AbortError');
    }
    if (limit?.aborted) throw new GatewayProblem(0, UNREACHABLE);
    if (!res.ok || data === null) throw new GatewayProblem(res.status, problemText(res.status, data, otherwise));
    return data as T;
  } finally {
    if (callerSignal && onCallerAbort) callerSignal.removeEventListener('abort', onCallerAbort);
    if (limit && onLimitAbort) limit.removeEventListener('abort', onLimitAbort);
  }
}

export const postJson = (body: unknown, method = 'POST'): RequestInit => ({
  method,
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

export const messageOf = (e: unknown, otherwise: string) => (e instanceof GatewayProblem ? e.message : otherwise);

/** What failed (with the name of the thing), then what the gateway said. */
export const namedProblem = (e: unknown, what: string): string => {
  const said = messageOf(e, '');
  if (!said) return `${what}.`;
  return said.startsWith(what) ? said : `${what}. ${said}`;
};

/** Long words cut short, to name a thing in a message. */
export const shortName = (words: string): string => {
  const letters = Array.from(words.trim());
  return letters.length > 60 ? `${letters.slice(0, 60).join('')}…` : letters.join('');
};

/** Said about a change whose sheet was closed before the gateway answered. */
export const stillRunning = (doing: string, name: string): string =>
  `Still ${doing} "${name}". Check the list before trying again.`;

export interface Changes {
  /** By the thing being changed. `left`: its sheet was closed meanwhile. */
  running: Readonly<Record<string, { text: string; left: boolean }>>;
  failed: Readonly<Record<string, string>>;
}

export const NO_CHANGES: Changes = { running: {}, failed: {} };

export interface ChangeWords {
  running: string;
  failed: string;
  /** A new thing each time: an older failure under the same key stays. */
  fresh?: boolean;
}

const without = <V>(all: Readonly<Record<string, V>>, key: string): Record<string, V> => {
  const rest = { ...all };
  delete rest[key];
  return rest;
};

/**
 * Changes that are running or have failed, kept apart from any sheet: closing
 * a sheet does not stop a change, start it again or hide how it ended.
 */
export function changeBoard(onChange: (now: Changes) => void) {
  let now = NO_CHANGES;
  let attempt = 0;
  const set = (next: Changes) => {
    now = next;
    onChange(next);
  };
  return {
    /** The sheet of this thing was closed. */
    leave(key: string) {
      const change = now.running[key];
      if (change) set({ ...now, running: { ...now.running, [key]: { ...change, left: true } } });
    },
    dismiss(key: string) {
      set({ ...now, failed: without(now.failed, key) });
    },
    /**
     * Sends, unless a change of this thing is running. `send` throws when it
     * fails. `sheet` gives the sheet that asked, if it is still open; else the
     * failure stays on the page. True after a success.
     */
    async run(
      key: string,
      words: ChangeWords,
      send: () => Promise<void>,
      sheet?: () => ((text: string) => void) | null,
    ): Promise<boolean> {
      if (now.running[key]) return false;
      set({ ...now, running: { ...now.running, [key]: { text: words.running, left: false } } });
      try {
        await send();
        set({ running: without(now.running, key), failed: without(now.failed, key) });
        return true;
      } catch (e) {
        const text = namedProblem(e, words.failed);
        const show = sheet?.();
        const failedKey = words.fresh ? `${key}#${(attempt += 1)}` : key;
        set({
          running: without(now.running, key),
          failed: show ? without(now.failed, key) : { ...now.failed, [failedKey]: text },
        });
        show?.(text);
        return false;
      }
    },
  };
}

/**
 * The words in a form after the saved thing changed: what was typed since the
 * form was filled stays.
 */
export const followDraft = <T extends object>(draft: T, filled: T | null, saved: T): T =>
  filled && JSON.stringify(draft) !== JSON.stringify(filled) ? draft : saved;
