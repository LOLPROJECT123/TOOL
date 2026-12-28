// How many requests wait for the owner. One reader, so the Home strip, the More
// tab and the Projects tile show the same number and it is asked for once.

import { useEffect, useSyncExternalStore } from 'react';
import { onShownAgain } from '../../components/shownAgain';
import { parseInboxLanes } from '../home/normalize';
import { GatewayProblem, getJson, messageOf, onPaired, onSignOut } from './reach';

export const EVERY_MS = 20000;
const UNKNOWN = 'Could not check what needs you';

/** `refused`: this device may not read it, so there is nothing to show. */
export type Waiting = null | { waiting: number; working: number } | { problem: string; refused: boolean };

let state: Waiting = null;
/** Only the answer of the latest read counts. */
let turn = 0;
let reading = false;
let refused = false;
/** From a sign-out until a sign-in or a pairing: nothing is asked. */
let away = false;
/** While the shell knows Harness can't be reached: nothing is asked. */
let down = false;
let startedAt = 0;
let timer: number | undefined;
let stopLooking = () => {};
const watchers = new Set<() => void>();

const set = (next: Waiting) => {
  state = next;
  for (const changed of watchers) changed();
};

const stopTimer = () => {
  if (timer !== undefined) window.clearInterval(timer);
  timer = undefined;
};

/** Drops the read on its way: its answer no longer counts. */
const drop = () => {
  turn += 1;
  reading = false;
  startedAt = 0;
};

/** For a new start: nothing read so far holds. */
const forget = () => {
  drop();
  refused = false;
  stopTimer();
};

/** Reads now, unless a read is on its way. `fresh` when that one may be too old. */
async function ask(fresh = false): Promise<void> {
  if (!watchers.size || refused || away || down || (reading && !fresh)) return;
  // The time to the next read starts again from this one.
  stopTimer();
  timer = window.setInterval(() => void ask(), EVERY_MS);
  if (document.visibilityState !== 'visible') return;
  const mine = ++turn;
  reading = true;
  startedAt = Date.now();
  let next: Waiting;
  try {
    const parsed = parseInboxLanes(await getJson<unknown>('/api/inbox/lanes', `${UNKNOWN}.`));
    next = parsed ?? { problem: `${UNKNOWN}.`, refused: false };
  } catch (e) {
    const no = e instanceof GatewayProblem && (e.status === 401 || e.status === 403);
    next = { problem: messageOf(e, `${UNKNOWN}.`), refused: no };
  }
  if (mine !== turn) return;
  reading = false;
  if ('refused' in next && next.refused) {
    refused = true;
    stopTimer();
  }
  set(next);
}

onSignOut(() => {
  forget();
  away = watchers.size > 0;
  set(null);
});
onPaired(() => {
  away = false;
  void ask(true);
});

/** What is on its way may be too old. A hidden page reads when it is back. */
const askAgain = () => {
  drop();
  void ask();
};

export const waiting = {
  get: () => state,
  subscribe(changed: () => void): () => void {
    watchers.add(changed);
    if (watchers.size === 1) {
      stopLooking = onShownAgain(() => {
        if (Date.now() - startedAt >= EVERY_MS) void ask();
      });
      void ask();
    }
    return () => {
      watchers.delete(changed);
      if (watchers.size) return;
      stopLooking();
      forget();
      away = false;
      down = false;
      state = null;
    };
  },
  ask: () => void ask(),
  /** After a change to what waits, such as a decision or an answer. */
  askAgain,
  signedIn: () => {
    away = false;
    refused = false;
    askAgain();
  },
  /**
   * What the shell knows about reaching Harness. Told by all who show the
   * number; the first to say it is back reads afresh.
   */
  reach(reachable: boolean) {
    if (!reachable) {
      down = true;
    } else if (down) {
      down = false;
      askAgain();
    }
  },
};

export interface Badge {
  text: string;
  /** Said as part of the name of the button it is on. */
  said: string;
}

/** What to put on a button, if anything. What is not known is never 0. */
export function badgeOf(now: Waiting, reachable: boolean): Badge | null {
  if (!now || ('refused' in now && now.refused)) return null;
  if ('problem' in now || !reachable) return { text: '?', said: UNKNOWN };
  if (now.waiting === 0) return null;
  return { text: now.waiting > 99 ? '99+' : String(now.waiting), said: `${now.waiting} waiting on you` };
}

/** For the shell. `signedOut`: the sign-in notice is up. */
export function useWaitingBadge(reachable: boolean, signedOut: boolean): Badge | null {
  const now = useSyncExternalStore(waiting.subscribe, waiting.get);
  useEffect(() => waiting.reach(reachable), [reachable]);
  // The number belonged to the owner who was signed in.
  return signedOut ? null : badgeOf(now, reachable);
}
