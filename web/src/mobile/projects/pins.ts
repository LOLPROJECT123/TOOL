// Which projects are pinned, as TOOL keeps them. In memory only, apart from
// the old list of this browser, which is carried over and then removed.

import { GatewayProblem, UNREACHABLE, answerLost, getJson, messageOf, onSignOut, postJson } from '../shell/reach.ts';
import { ANSWER_MS, PINNED_KEY, loadPinnedIds, projectNameFromId, savePinnedIds } from './projects.ts';

const PINS = '/api/projects/pins';
/** The old pins that were sent once: they are never sent by themselves again. */
export const TRIED_KEY = 'harness.mobile.projects.pins.tried.v1';
const COULD_NOT_READ = 'Could not read your pins.';
const COULD_NOT_CHANGE = 'Could not change the pin.';
export const PINS_KEPT = 'Pins are kept in TOOL. You see them wherever you open this page signed in as the owner.';
export const MAY_NOT_PIN = 'This device may not see or change pins. Pin projects on the computer running TOOL.';

export interface Pins {
  /** `null`: not known, which is never the same as none. */
  ids: readonly string[] | null;
  problem: string | null;
  busy: Readonly<Record<string, true>>;
  /** What became of a change that did not go through, by project. */
  failed: Readonly<Record<string, string>>;
  /** This browser still holds pins that are yet to be sent. */
  left: boolean;
  /** Sent once and not in TOOL: the owner decides about these. */
  asked: readonly string[];
}

const NOTHING: Pins = { ids: null, problem: null, busy: {}, failed: {}, left: false, asked: [] };
let now = NOTHING;
// Raised on sign-out, so that an older answer is not kept.
let era = 0;
// Only the answer to the newest read counts.
let reads = 0;
let carrying = false;
/** The old pin on its way: nothing is asked about it yet. */
let sending: string | null = null;
const listeners = new Set<() => void>();

function set(next: Partial<Pins>) {
  now = { ...now, ...next };
  for (const listener of listeners) listener();
}

onSignOut(() => {
  era += 1;
  reads += 1;
  set(NOTHING);
});

export const pinState = {
  get: () => now,
  subscribe: (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  },
};

const without = <V>(all: Readonly<Record<string, V>>, key: string): Record<string, V> => {
  const rest = { ...all };
  delete rest[key];
  return rest;
};

const statusOf = (e: unknown) => (e instanceof GatewayProblem ? e.status : null);

function idsOf(data: unknown): string[] {
  const pins = (data as { pins?: unknown } | null)?.pins;
  if (!Array.isArray(pins) || !pins.every((p) => typeof p?.workspace_id === 'string')) {
    throw new GatewayProblem(200, COULD_NOT_READ);
  }
  return pins.map((p) => p.workspace_id as string);
}

function tried(): string[] {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(TRIED_KEY) ?? '[]');
    return Array.isArray(list) ? list.filter((v): v is string => typeof v === 'string') : [];
  } catch {
    return [];
  }
}

/** Notes that this pin is about to be sent. False when the browser did not keep that. */
function note(id: string): boolean {
  try {
    localStorage.setItem(TRIED_KEY, JSON.stringify([...tried(), id]));
    return tried().includes(id);
  } catch {
    return false;
  }
}

/** Keeps `ids` under `key`, or nothing at all when there are none. */
function keep(key: string, ids: string[]) {
  try {
    if (ids.length === 0) localStorage.removeItem(key);
    else if (key === PINNED_KEY) savePinnedIds(ids);
    else localStorage.setItem(key, JSON.stringify(ids));
  } catch {
    /* storage refused: what was tried stays noted, so nothing is sent again */
  }
}

/** Takes out of the browser's lists what needs no more care; gives what is left. */
function forget(done: readonly string[]): string[] {
  const { ids: held, storageOk } = loadPinnedIds();
  // No old list, so nothing to note about it, also after a page closed halfway.
  if (storageOk && held.length === 0) keep(TRIED_KEY, []);
  const rest = held.filter((id) => !done.includes(id));
  if (rest.length === held.length) return rest;
  keep(PINNED_KEY, rest);
  // Only what is really gone from the list leaves the note: a write may fail.
  const after = loadPinnedIds();
  if (after.storageOk) keep(TRIED_KEY, tried().filter((id) => !done.includes(id) || after.ids.includes(id)));
  return rest;
}

/** What is left in the browser, told apart for the page. */
function browserPins(rest: readonly string[]): Pick<Pins, 'left' | 'asked'> {
  const sent = tried();
  return {
    left: rest.some((id) => !sent.includes(id)),
    asked: rest.filter((id) => sent.includes(id) && id !== sending),
  };
}

/** One change of one project, given up after `ANSWER_MS`. Throws unless TOOL shows it done. */
async function send(id: string, pinned: boolean) {
  const stop = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const tooLong = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      reject(new GatewayProblem(0, UNREACHABLE));
      stop.abort();
    }, ANSWER_MS);
  });
  try {
    const data = await Promise.race([
      getJson<unknown>(PINS, COULD_NOT_CHANGE, { ...postJson({ workspace_id: id, pinned }), signal: stop.signal }),
      tooLong,
    ]);
    if (idsOf(data).includes(id) !== pinned) throw new GatewayProblem(200, COULD_NOT_CHANGE);
  } finally {
    clearTimeout(timer);
  }
}

/** Sends this browser's old pins, each once ever, then reads what TOOL has. */
async function carryOver() {
  if (carrying) return;
  carrying = true;
  const mine = era;
  try {
    for (const id of loadPinnedIds().ids) {
      if (mine !== era) return;
      // Noted before sending: TOOL may get it and the answer never arrive.
      if (!loadPinnedIds().ids.includes(id) || tried().includes(id) || !note(id)) continue;
      sending = id;
      try {
        await send(id, true);
        forget([id]);
      } catch (e) {
        const status = statusOf(e);
        // What TOOL has is read before anything more is sent.
        if (answerLost(status)) break;
        if (mine !== era) return;
        const why = status === 403 ? MAY_NOT_PIN : messageOf(e, COULD_NOT_CHANGE);
        set({ failed: { ...now.failed, [id]: `“${projectNameFromId(id)}” was not pinned. ${why}` } });
        if (status === 403) break;
      }
    }
  } finally {
    sending = null;
    carrying = false;
  }
  if (mine === era) await readPins(false);
}

export async function readPins(carry = true): Promise<void> {
  const read = ++reads;
  let ids: string[];
  try {
    ids = idsOf(await getJson<unknown>(PINS, COULD_NOT_READ));
  } catch (e) {
    // What TOOL lacks is not known either, so nothing is asked.
    if (read === reads) set({ ids: null, left: false, asked: [], problem: statusOf(e) === 403 ? MAY_NOT_PIN : messageOf(e, COULD_NOT_READ) });
    return;
  }
  if (read !== reads) return;
  set({ ids, problem: null, ...browserPins(forget(ids)) });
  if (carry && now.left) await carryOver();
}

/** Pins or unpins one project, once, and ends with what TOOL says. */
export async function setPin(id: string, pinned: boolean, name: string): Promise<void> {
  // Pins that are not known are not written over.
  if (now.busy[id] || now.ids === null) return;
  // An old pin is noted before anything about it is sent, as in the carry-over.
  if (loadPinnedIds().ids.includes(id) && !tried().includes(id) && !note(id)) {
    set({ failed: { ...now.failed, [id]: `Nothing was sent for “${name}”: this browser could not note its old pin.` } });
    return;
  }
  const mine = era;
  set({ busy: { ...now.busy, [id]: true }, failed: without(now.failed, id) });
  let problem: string | null = null;
  try {
    await send(id, pinned);
    forget([id]);
  } catch (e) {
    const status = statusOf(e);
    if (status === 403) problem = MAY_NOT_PIN;
    else if (answerLost(status)) problem = `Could not confirm that “${name}” was ${pinned ? 'pinned' : 'unpinned'}.`;
    else problem = messageOf(e, COULD_NOT_CHANGE);
  }
  if (mine !== era) return;
  await readPins(false);
  if (mine !== era) return;
  set({ busy: without(now.busy, id), failed: problem === null ? now.failed : { ...now.failed, [id]: problem } });
}

/** The owner gives up a pin that only this browser holds. Nothing is sent. */
export function forgetPin(id: string) {
  set({ failed: without(now.failed, id), ...browserPins(forget([id])) });
}

export function dismissPinProblem(id: string) {
  set({ failed: without(now.failed, id) });
}
