// The presses on Start, for every screen: a press outlives the screen that made
// it. Only the press itself, or a read that names its start id, changes an
// entry. A start that succeeded, or that a read found, is no longer held.

import { onSignOut } from '../shell/reach';

/** How long a run started here may last: sent with the start, and said. */
export const RUN_MINUTES = 60;
const LATE_MINUTES = 5;

export interface Press {
  id: string;
  /** `sending`: under way. `unknown`: may still be running. */
  state: 'sending' | 'refused' | 'unknown';
  /** The start has left the page. */
  sent: boolean;
  paid: boolean;
  /** A refusal, in the gateway's words, until a screen has shown it. */
  words: string;
  /** When it became unknown, by `performance.now()`. */
  since: number;
}

let presses: readonly Press[] = [];
// From a sign-out to the next read that only the owner may make.
let hidden = false;
let signOuts = 0;
/** `ended`: a press came to an end, so the run is worth reading again. */
const listeners = new Set<(ended: boolean) => void>();

function put(next: readonly Press[], ended = false) {
  presses = next;
  for (const listener of listeners) listener(ended);
}
const change = (id: string, patch: Partial<Press>, ended = false) =>
  put(presses.map((p) => (p.id === id ? { ...p, ...patch } : p)), ended);
const without = (id: string) => presses.filter((p) => p.id !== id);

export const allPresses = () => presses;
export const signOutCount = () => signOuts;
export const unsettled = () => presses.filter((p) => p.state !== 'refused');
/** The starts to say "may still be running" about. */
export const unknownStarts = () => (hidden ? [] : presses.filter((p) => p.state === 'unknown'));
export function watchPresses(listener: (ended: boolean) => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export const begin = (id: string, paid: boolean) =>
  put([...presses, { id, paid, state: 'sending', sent: false, words: '', since: 0 }]);
export const markSent = (id: string) => change(id, { sent: true });
/** Started, or certainly not started with nothing to say. */
export const settle = (id: string) => put(without(id), true);
/** A read that named the start found its run. */
export const found = (id: string) => put(without(id));
export const lose = (id: string) => change(id, { state: 'unknown', since: performance.now() }, true);
/**
 * For a read that named the start and found nothing. A start that became unknown
 * longer ago than its run may last, and a little more since a start can arrive
 * late, is dropped.
 */
export function expire(id: string) {
  const p = presses.find((q) => q.id === id);
  if (p?.state !== 'unknown') return;
  if (performance.now() - p.since > (RUN_MINUTES + LATE_MINUTES) * 60_000) found(id);
}
export const refuse = (id: string, words: string) => change(id, { state: 'refused', words }, true);
/** The refusals not yet shown, which the caller now shows. */
export function takeRefusals(): string {
  const refused = presses.filter((p) => p.state === 'refused');
  if (!refused.length) return '';
  put(unsettled());
  return refused.map((p) => p.words).join(' ');
}
export function ownerRead() {
  if (!hidden) return;
  hidden = false;
  put([...presses]);
}
/** For tests. */
export function forgetPresses() {
  hidden = false;
  put([]);
}

// What had not left is not sent any more; the rest may still be running.
onSignOut(() => {
  signOuts += 1;
  hidden = true;
  const now = performance.now();
  put(
    presses
      .filter((p) => p.sent && p.state !== 'refused')
      .map((p) => ({ ...p, state: 'unknown', since: p.state === 'unknown' ? p.since : now })),
  );
});
