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
  /** A lost answer turned out fine: said until the next change starts. */
  done?: string;
}

export const NO_CHANGES: Changes = { running: {}, failed: {} };

export interface ChangeWords {
  running: string;
  failed: string;
  /** What is done to the thing: a success clears only this one's failure. */
  action: string;
  /** For a new thing: what tells it apart from the others under this key. */
  same?: string;
  /**
   * For a change that makes something: said when the answer was lost, so it
   * may have been made. `lost` then closes the form, so one more tap does not
   * make it twice; its words are kept like after any failure.
   */
  unsure?: string;
  lost?: () => void;
  /** For a create: how to find out from the list whether it was saved. */
  check?: ListCheck;
}

export interface Listed {
  id: string;
  /** Title and content, comparable with what was sent. */
  content: string;
}

export interface ListCheck {
  /** What is sent. */
  content: string;
  read: (readMs?: number) => Promise<Listed[]>;
  /** Said when the list has `count` new items with this content. */
  found: (count: number) => string;
  /** The list has it, but what it held before was never read. */
  present: string;
  missing: string;
  /** The list could not be read after a lost answer. */
  unread: string;
  /** It could not be read on the next Save either: asked once. */
  ask: string;
}

/** The words of a `ListCheck` for a new thing. `where` names the list. */
export const listCheck = (
  name: string,
  where: string,
  content: string,
  read: ListCheck['read'],
): ListCheck => ({
  content,
  read,
  found: (count) =>
    count === 1
      ? `“${name}” is in ${where} now, so it was saved.`
      : `${count} new items named “${name}” are in ${where} now.`,
  present: `“${name}” is already in ${where}.`,
  missing: `“${name}” is not in ${where}. You can try again.`,
  unread: `Could not confirm that “${name}” was created. Check ${where} before you try again.`,
  ask: `Save anyway? ${where.replace(/^./, (c) => c.toUpperCase())} could not be read, so “${name}” may be there twice. Press the button again to send it.`,
});

/** The content of a chat, as it is sent and as the list gives it back. */
const chatContent = (title: unknown, privacy: unknown, model: unknown) => JSON.stringify([title, privacy, model]);

/** A new chat is looked for among the gateway's chats. */
export const chatCheck = (name: string, title: string): ListCheck =>
  listCheck(name, 'your recent chats', chatContent(title, 'local_only', 'qwen3-4b-local'), async (readMs) => {
    const chats = await getJson<unknown>('/api/sessions', 'Could not read your chats.', undefined, readMs);
    if (!Array.isArray(chats) || !chats.every((c) => typeof c?.id === 'string')) throw new Error('unreadable chats');
    return chats.map((c) => ({ id: c.id, content: chatContent(c.title, c.privacy_class, c.model_id) }));
  });

/** The read before a create gives up sooner: the create waits for it. */
export const FIRST_READ_MS = 2000;

/** Not sent: the owner is asked first. */
class Held extends Error {}

/** The text of the changes whose sheet was closed, for one status area. */
export const statusText = (changes: Changes): string =>
  Object.values(changes.running)
    .filter((change) => change.left)
    .map((change) => change.text)
    .concat(changes.done ?? [])
    .join(' ');

/** The failures of a thing: under its key, or for new things under `key#…`. */
export const failuresFor = (changes: Changes, key: string): [string, string][] =>
  Object.entries(changes.failed).filter(([k]) => k === key || k.startsWith(`${key}#`));

const boards = new Set<() => void>();

/** Calls `clear` on every sign-out and new pairing, until the result is called. */
export function onSignOut(clear: () => void): () => void {
  boards.add(clear);
  return () => {
    boards.delete(clear);
  };
}

/**
 * Empties what belonged to the owner who was signed in: every board, and
 * whatever else asked with `onSignOut`.
 */
export function signedOut() {
  for (const clear of boards) clear();
}

const pairings = new Set<() => void>();

/** Calls `clear` on every new pairing, but not on a mere sign-out. */
export function onPaired(clear: () => void): () => void {
  pairings.add(clear);
  return () => {
    pairings.delete(clear);
  };
}

// How often this page was paired, to notice it in the middle of a create.
let pairs = 0;

/** A new pairing: the page may now be another owner's. */
export function paired() {
  pairs += 1;
  signedOut();
  for (const clear of pairings) clear();
}

/**
 * The words for a "new" form as it opens. `typed` is what the form still holds:
 * it stays, and `fromKept` says whether it is the words of a failed request.
 */
export function openKept(board: { draft(key: string): string | undefined }, key: string, typed: string) {
  // Asked also when `typed` is filled: what this form makes then forgets them.
  const kept = board.draft(key);
  const words = typed || (kept ?? '');
  return { words, fromKept: kept !== undefined && words.trim() === kept };
}

/** Dismissing a failure also empties the form that still holds its words. */
export const afterDismiss = (typed: string, failureKey: string) =>
  typed.trim() !== '' && failureKey.endsWith(`#${typed.trim()}`) ? '' : typed;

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
  // The draft last handed to a form, by thing.
  const lent = new Map<string, string>();
  // Creates whose answer was lost, by failure: what was sent, and what was in
  // the list before (`null`: not known).
  const doubts = new Map<string, { content: string; before: Set<string> | null; asked: boolean }>();
  // Running changes whose screen is gone.
  const gone = new Set<string>();
  // Whether the sheet of a running change was closed. Each change holds its
  // own, so that emptying the board does not make a closed form look open.
  const flights = new Map<string, { left: boolean }>();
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
  // Failures a screen reader has had, by key: they are not announced again.
  const heard = new Map<string, string>();
  const markHeard = (thing?: string) => {
    for (const [key, text] of Object.entries(now.failed)) {
      if (thing === undefined || key === thing || key.startsWith(`${thing}#`)) heard.set(key, text);
    }
  };
  boards.add(() => {
    era += 1;
    drafts.clear();
    lent.clear();
    doubts.clear();
    gone.clear();
    heard.clear();
    // What is on its way stays busy until it ends, so it is not sent twice.
    set({ running: now.running, failed: {} });
  });
  const leave = (key: string) => {
    markHeard(key);
    const change = now.running[key];
    if (!change) return;
    const flight = flights.get(key);
    if (flight) flight.left = true;
    set({ ...now, running: { ...now.running, [key]: { ...change, left: true } } });
  };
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
      markHeard();
      for (const key of Object.keys(now.running)) {
        gone.add(key);
        leave(key);
      }
    },
    /** For a failure's text: an alert until it has been on a left screen or sheet. */
    role: (key: string): 'alert' | undefined => (heard.get(key) === now.failed[key] ? undefined : 'alert'),
    /** The owner has seen this failure and wants its words no more. */
    dismiss(key: string) {
      drafts.delete(key);
      doubts.delete(key);
      set({ ...now, failed: without(now.failed, key) });
    },
    /** A sheet for this thing opens: what the page already said is not news. */
    seen: markHeard,
    /** The words kept for a form that is about to show them. */
    draft(key: string): D | undefined {
      markHeard(key);
      const found = draftKey(key);
      if (found === undefined) return undefined;
      lent.set(key, found);
      return drafts.get(found);
    },
    /** The owner threw away the kept words the form showed. */
    forget(key: string) {
      const shown = lent.get(key);
      if (shown !== undefined) drafts.delete(shown);
      lent.delete(key);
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
      const failedKey = [key, words.action, words.same].filter((part) => part !== undefined).join('#');
      const flight = { left: false };
      flights.set(key, flight);
      // The kept words this form was filled with, if this change is from a form.
      const shown = draft === undefined ? undefined : lent.get(key);
      const spendShown = () => {
        if (shown === undefined) return;
        drafts.delete(shown);
        lent.delete(key);
      };
      // A new attempt's failure is new, also with the same words.
      heard.delete(failedKey);
      set({ running: { ...now.running, [key]: { text: words.running, left: false } }, failed: now.failed });
      /** For an answer from before a sign-out: only the busy state ends. */
      const ended = () => set({ ...now, running: without(now.running, key) });
      const check = words.check;
      const pairedAt = pairs;
      let before: Set<string> | null = null;
      const newInList = (list: Listed[] | null, than: Set<string> | null) =>
        than === null ? 0 : (list?.filter((item) => item.content === check?.content && !than.has(item.id)).length ?? 0);
      // Done, whether the answer said so or the list did.
      const finished = (done?: string) => {
        if (draft !== undefined) drafts.delete(failedKey);
        doubts.delete(failedKey);
        spendShown();
        set({ running: without(now.running, key), failed: without(now.failed, failedKey), ...(done && { done }) });
        const left = gone.delete(key);
        if (left || done) for (const watcher of watchers) watcher();
      };
      try {
        if (check) {
          const list = await check.read(FIRST_READ_MS).catch(() => null);
          // Another pairing came meanwhile: it is not for this one to send.
          if (pairedAt !== pairs) {
            ended();
            return false;
          }
          const doubt = doubts.get(failedKey);
          if (mine === era && doubt?.content === check.content) {
            const added = newInList(list, doubt.before);
            if (added) {
              words.lost?.();
              finished(check.found(added));
              return true;
            }
            // Not known whether it is there: ask once instead of sending.
            const same = list?.some((item) => item.content === check.content);

            if (!doubt.asked && (list === null || (doubt.before === null && same))) {
              doubt.asked = true;
              throw new Held(check.ask);
            }
          }
          before = list && new Set(list.map((item) => item.id));
        }
        await send();
        if (mine !== era) {
          ended();
          return true;
        }
        finished();
        return true;
      } catch (e) {
        const held = e instanceof Held;
        const unsure = !held && (check !== undefined || words.unsure !== undefined) && answerLost(e instanceof GatewayProblem ? e.status : null);
        const unreachable = e instanceof GatewayProblem && e.status === 0;
        let text = held ? e.message : namedProblem(e, words.failed);
        if (unsure && check) {
          const list = mine === era ? await check.read().catch(() => null) : null;
          const added = mine === era ? newInList(list, before) : 0;
          if (added) {
            words.lost?.();
            finished(check.found(added));
            return true;
          }
          if (mine === era) doubts.set(failedKey, { content: check.content, before, asked: false });
          const absent = list !== null && (before !== null || !list.some((item) => item.content === check.content));
          text = absent ? check.missing : list ? check.present : check.unread;
        } else if (unsure) {
          text = `${words.unsure}.${unreachable ? ` ${UNREACHABLE}` : ''}`;
        }
        // Also after a lost answer: the words are not lost with it.
        const kept = draft;
        // A sheet that was closed or left takes no message, also when the
        // board was emptied since. A lost answer goes to the page.
        const open = flight.left ? null : sheet?.();
        const show = unsure ? null : open;
        const keep = () => {
          if (show || kept === undefined) return;
          spendShown();
          drafts.delete(failedKey);
          drafts.set(failedKey, kept);
        };
        // After a sign-out nothing older is kept, except that this change did
        // not happen because nobody is signed in, and its words.
        if (mine !== era) {
          ended();
          // Signed out by another request, and then this answer was lost: the
          // change may have been made, so that is said, in the form if it is
          // still open. A new pairing leaves nothing of before.
          const lostSince = unsure && pairedAt === pairs;
          if (lostSince && open) open(text);
          else if (!show && (lostSince || (e instanceof GatewayProblem && e.status === 401))) {
            keep();
            set({ ...now, failed: { ...now.failed, [failedKey]: text } });
          }
        } else {
          gone.delete(key);
          keep();
          set({
            running: without(now.running, key),
            failed: show ? without(now.failed, failedKey) : { ...now.failed, [failedKey]: text },
          });
          if (unsure) {
            words.lost?.();
            // The list may have changed: show it as it is.
            for (const watcher of watchers) watcher();
          }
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
