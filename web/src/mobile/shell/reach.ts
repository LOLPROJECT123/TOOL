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
    if (res.status === 401) signedOut();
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
  /** For a new thing: what tells it apart from the others under this key. */
  same?: string;
}

/** The text of the changes whose sheet was closed, for one status area. */
export const statusText = (changes: Changes): string =>
  Object.values(changes.running)
    .filter((change) => change.left)
    .map((change) => change.text)
    .join(' ');

/** The failures of a thing: under its key, or for new things under `key#…`. */
export const failuresFor = (changes: Changes, key: string): [string, string][] =>
  Object.entries(changes.failed).filter(([k]) => k === key || k.startsWith(`${key}#`));

const boards = new Set<() => void>();

/** Empties every board: what is in them belonged to the owner who signed in. */
export function signedOut() {
  for (const clear of boards) clear();
}

const without = <V>(all: Readonly<Record<string, V>>, key: string): Record<string, V> => {
  const rest = { ...all };
  delete rest[key];
  return rest;
};

/**
 * Changes that are running or have failed, kept apart from any sheet or
 * screen: closing or leaving one does not stop a change, start it again or
 * hide how it ended. In memory only; a new page starts empty. `D` is what was
 * typed for a change, kept when it fails unseen.
 */
export function changeBoard<D = never>() {
  let now = NO_CHANGES;
  // Raised on sign-out, so that an answer to an older change is not kept.
  let era = 0;
  const drafts = new Map<string, D>();
  // Running changes whose screen is gone.
  const gone = new Set<string>();
  const listeners = new Set<() => void>();
  const watchers = new Set<() => void>();
  const listen = (all: Set<() => void>) => (listener: () => void) => {
    all.add(listener);
    return () => {
      all.delete(listener);
    };
  };
  const set = (next: Changes) => {
    now = next;
    for (const listener of listeners) listener();
  };
  boards.add(() => {
    era += 1;
    drafts.clear();
    gone.clear();
    set(NO_CHANGES);
  });
  const leave = (key: string) => {
    const change = now.running[key];
    if (change) set({ ...now, running: { ...now.running, [key]: { ...change, left: true } } });
  };
  // A function, so that the answer is read anew after the wait.
  const isLeft = (key: string) => now.running[key]?.left === true;
  /** The key of the last draft kept for a thing or, for new things, under it. */
  const draftKey = (key: string) =>
    [...drafts.keys()].reverse().find((k) => k === key || k.startsWith(`${key}#`));
  return {
    get: () => now,
    subscribe: listen(listeners),
    /** Told when a change succeeds after its screen was left, to read again. */
    watch: listen(watchers),
    /** The sheet of this thing was closed. */
    leave,
    /** The screen was left, with all its sheets. */
    leaveScreen() {
      for (const key of Object.keys(now.running)) {
        gone.add(key);
        leave(key);
      }
    },
    dismiss(key: string) {
      set({ ...now, failed: without(now.failed, key) });
    },
    draft(key: string): D | undefined {
      const found = draftKey(key);
      return found === undefined ? undefined : drafts.get(found);
    },
    /** The owner threw the kept words away. */
    forget(key: string) {
      const found = draftKey(key);
      if (found !== undefined) drafts.delete(found);
    },
    /**
     * Sends, unless a change of this thing is running. `send` throws when it
     * fails. `sheet` gives the sheet that asked, if it is still open; else the
     * failure stays on the page, and `draft` is kept. True after a success.
     */
    async run(
      key: string,
      words: ChangeWords,
      send: () => Promise<void>,
      sheet?: () => ((text: string) => void) | null,
      draft?: D,
    ): Promise<boolean> {
      if (now.running[key]) return false;
      const mine = era;
      const failedKey = words.same === undefined ? key : `${key}#${words.same}`;
      set({ ...now, running: { ...now.running, [key]: { text: words.running, left: false } } });
      try {
        await send();
        if (mine !== era) return true;
        if (draft !== undefined) drafts.delete(failedKey);
        set({ running: without(now.running, key), failed: without(now.failed, failedKey) });
        if (gone.delete(key)) for (const watcher of watchers) watcher();
        return true;
      } catch (e) {
        const text = namedProblem(e, words.failed);
        const show = isLeft(key) ? null : sheet?.();
        // After a sign-out nothing older is kept, except that this change did
        // not happen because nobody is signed in.
        if (mine !== era) {
          if (!show && e instanceof GatewayProblem && e.status === 401) {
            set({ ...now, failed: { ...now.failed, [failedKey]: text } });
          }
        } else {
          gone.delete(key);
          if (!show && draft !== undefined) {
            drafts.delete(failedKey);
            drafts.set(failedKey, draft);
          }
          set({
            running: without(now.running, key),
            failed: show ? without(now.failed, failedKey) : { ...now.failed, [failedKey]: text },
          });
        }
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
