// Curated memory on the phone layout: reading the list, the choices for a
// waiting note, and the decisions, which outlive the page that made them.

import type { ChangeTarget } from '../../../components/noteDiff';
import { answerLost, GatewayProblem, getJson, onPaired, onSignOut, postJson, shortName } from '../../shell/reach';

export const LIST_URL = '/api/memory/curated';
/** The most notes the gateway lists: waiting ones first, then the newest. */
export const LIST_CAP = 500;

const WAITING = ['candidate', 'review', 'blocked'] as const;
const STATES = [...WAITING, 'approved', 'rejected', 'quarantined', 'superseded'] as const;

export type NoteState = (typeof STATES)[number];

export interface Note {
  id: string;
  title: string;
  content: string;
  tier: 'personal' | 'accepted';
  state: NoteState;
  proposed_by: string;
  source_session_id: string;
  rationale: string;
  created_at: number;
  expires_at: number | null;
  /** How long an approval lasts. */
  ttl_secs: number;
  block_reason: string | null;
  supersedes: string | null;
  origin_privacy: string;
  origin_local_only: boolean;
  conflicts_with: string[];
  /** Approving removes the note `supersedes` names. */
  removes?: boolean;
  /** That note, for a waiting change; null when it is gone. */
  target?: ChangeTarget | null;
}

/** False for a waiting change whose note is no longer as it was. */
export const stillFits = (n: Note) => !n.supersedes || n.target === undefined || n.target?.unchanged === true;

const isTarget = (v: unknown): boolean => {
  if (v === undefined || v === null) return true;
  const t = v as Record<string, unknown>;
  return text(t.content) && (t.tier === 'personal' || t.tier === 'accepted') && typeof t.unchanged === 'boolean';
};

export interface NoteList {
  notes: Note[];
  /** The gateway's time, in seconds. */
  now: number;
}

const text = (v: unknown) => typeof v === 'string';
const textOrNull = (v: unknown) => v === null || text(v);

const isNote = (v: unknown): boolean => {
  const n = v as Record<string, unknown> | null;
  return (
    !!n &&
    text(n.id) &&
    n.id !== '' &&
    [n.title, n.content, n.proposed_by, n.source_session_id, n.rationale, n.origin_privacy].every(text) &&
    (n.tier === 'personal' || n.tier === 'accepted') &&
    (STATES as readonly unknown[]).includes(n.state) &&
    typeof n.created_at === 'number' &&
    typeof n.ttl_secs === 'number' &&
    (n.expires_at === null || typeof n.expires_at === 'number') &&
    textOrNull(n.block_reason) &&
    textOrNull(n.supersedes) &&
    typeof n.origin_local_only === 'boolean' &&
    (n.removes === undefined || typeof n.removes === 'boolean') &&
    isTarget(n.target) &&
    Array.isArray(n.conflicts_with) &&
    n.conflicts_with.every(text)
  );
};

/** `null` when any part cannot be read: a list is never shown short. */
export function parseNotes(raw: unknown): NoteList | null {
  const body = raw as { notes?: unknown; now?: unknown } | null;
  if (!body || !Array.isArray(body.notes) || typeof body.now !== 'number') return null;
  return body.notes.every(isNote) ? { notes: body.notes as Note[], now: body.now } : null;
}

export const isWaiting = (n: Note) => (WAITING as readonly string[]).includes(n.state);
const ranOut = (n: Note, now: number) => n.expires_at !== null && n.expires_at <= now;
export const isInUse = (n: Note, now: number) => n.state === 'approved' && !ranOut(n, now);
export const isExpired = (n: Note, now: number) => n.state === 'quarantined' || (n.state === 'approved' && ranOut(n, now));

/** A note written outside any chat carries the owner's id as its source. */
const fromChat = (n: Note) => n.source_session_id !== 'owner';

export function cameFrom(n: Note): string {
  const who =
    n.proposed_by === 'owner' || n.proposed_by.startsWith('owner:')
      ? 'you'
      : n.proposed_by.startsWith('agent:')
        ? `the agent ${n.proposed_by.slice('agent:'.length)}`
        : n.proposed_by.startsWith('suggested:')
          ? 'a local model you asked'
          : n.proposed_by;
  return `From ${who}, ${fromChat(n) ? `in chat ${n.source_session_id.slice(0, 8)}` : 'not in a chat'}`;
}

/** Where it was written, and where it is sent or used. */
const PRIVACY: Record<string, [string, string]> = {
  local_only: ['a Local Only chat (or while Local Only was on)', 'sent to models on this computer'],
  fleet: ['a Linked devices chat', 'sent to models on this computer until devices can be linked'],
  self_hosted: ['a My own computers chat', 'sent where My own computers (or a stricter setting) allows'],
};

export function privacyWords(n: Note): string {
  // A removal has no text of its own that goes anywhere.
  if (!n.origin_local_only || n.removes) return '';
  const known = PRIVACY[n.origin_privacy];
  const written = known ? `in ${known[0]}` : 'under a stricter privacy setting';
  const only = known ? known[1] : 'used when that setting (or a stricter one) applies';
  // A note from outside any chat has no chat to stay in.
  return `Written ${written}: it ${fromChat(n) ? 'stays in that chat and ' : ''}is only ${only}.`;
}

export interface Choice {
  label: string;
  body: { approve: boolean; scope?: 'this_chat' | 'all_chats' };
}

export function choices(n: Note): Choice[] {
  const reject: Choice = { label: 'Reject', body: { approve: false } };
  if (n.state === 'blocked' || !stillFits(n)) return [reject];
  if (n.removes) return [{ label: 'Approve removal', body: { approve: true } }, reject];
  // A note from outside any chat is used in all of them once approved.
  if (!fromChat(n)) return [{ label: 'Approve for all chats', body: { approve: true } }, reject];
  const here: Choice = { label: 'Approve for that chat', body: { approve: true, scope: 'this_chat' } };
  const all: Choice = { label: 'Approve for all chats', body: { approve: true, scope: 'all_chats' } };
  if (n.origin_local_only) return [here, reject];
  // A new text for an all-chats note is used in all chats or not at all.
  return n.target?.tier === 'accepted' ? [all, reject] : [here, all, reject];
}

/** How far an approval of this note can reach, and how long it lasts. */
export function ifApproved(n: Note): string {
  if (n.removes) {
    return n.target ? `If approved, it is removed from ${n.target.tier === 'personal' ? 'that chat' : 'all chats'}.` : '';
  }
  const where = !fromChat(n) ? 'all chats' : n.origin_local_only ? 'that chat only' : 'the chats you choose';
  const days = Math.round(n.ttl_secs / 86_400);
  return `If approved, it is used in ${where}, for ${days} ${days === 1 ? 'day' : 'days'}.`;
}

export interface Decisions {
  /** By note id: what is on its way. */
  running: Readonly<Record<string, string>>;
  /** By note id: how a decision ended. */
  outcomes: Readonly<Record<string, { text: string; failed: boolean }>>;
  /** Notes the gateway said are decided. They never wait again. */
  decided: ReadonlySet<string>;
}

let now: Decisions = { running: {}, outcomes: {}, decided: new Set() };
// Raised on sign-out, so that an answer to an older decision is not kept.
let era = 0;
// How often this page was paired: nothing of before is said after a new one.
let pairs = 0;
onPaired(() => {
  pairs += 1;
});
/** Said without the note's name: whoever reads it may not be who decided. */
const MAY_BE_LOST = 'Your last decision may not have been saved.';
const watching = new Set<() => void>();
const ended = new Set<() => void>();

const add = (all: Set<() => void>) => (listener: () => void) => {
  all.add(listener);
  return () => {
    all.delete(listener);
  };
};
const set = (next: Decisions) => {
  now = next;
  for (const listener of watching) listener();
};
const without = <V>(all: Readonly<Record<string, V>>, id: string) =>
  Object.fromEntries(Object.entries(all).filter(([key]) => key !== id));

onSignOut(() => {
  era += 1;
  // What is on its way stays busy until it ends, so it is not sent twice. Its
  // words name a note, so they go.
  const running = Object.fromEntries(Object.keys(now.running).map((id) => [id, '']));
  set({ running, outcomes: {}, decided: new Set() });
});

export const decisions = () => now;
export const watchDecisions = add(watching);
/** Told when a decision has ended, however it ended, to read the list again. */
export const whenDecided = add(ended);
export const dismiss = (id: string) => set({ ...now, outcomes: without(now.outcomes, id) });

/** Sends one decision, unless one for this note is on its way. */
export async function decide(note: Note, choice: Choice): Promise<void> {
  const { id } = note;
  if (now.running[id] !== undefined) return;
  const mine = era;
  const pairedAt = pairs;
  // The session had expired, or the answer was lost over a sign-out.
  let mayBeLost = false;
  const name = `“${shortName(note.title || note.content)}”`;
  const { approve } = choice.body;
  const state = approve ? 'approved' : 'rejected';
  // Earlier successes have been read; failures stay until dismissed.
  const kept = Object.fromEntries(Object.entries(without(now.outcomes, id)).filter(([, o]) => o.failed));
  set({ ...now, outcomes: kept, running: { ...now.running, [id]: `${approve ? 'Approving' : 'Rejecting'} ${name}…` } });
  let outcome: { text: string; failed: boolean };
  try {
    const answer = await getJson<{ id?: unknown; state?: unknown }>(
      `${LIST_URL}/${encodeURIComponent(id)}/decide`,
      'The gateway refused',
      postJson(choice.body),
    );
    if (answer.id !== id || answer.state !== state) throw new GatewayProblem(200, '');
    const done = !note.removes
      ? `${approve ? 'Approved' : 'Rejected'} ${name}.`
      : approve
        ? `Removed ${name}: the AI is no longer given it.`
        : `Rejected the removal of ${name}. The note stays in use.`;
    outcome = { text: done, failed: false };
  } catch (e) {
    const unsure = !(e instanceof GatewayProblem) || answerLost(e.status);
    const expired = e instanceof GatewayProblem && e.status === 401;
    mayBeLost = expired || (mine !== era && unsure && pairedAt === pairs);
    outcome = {
      text: unsure
        ? `Couldn’t confirm that ${name} was ${state}. Check the list before you try again.`
        : `${name} was not ${state}. ${e.message}`,
      failed: true,
    };
  }
  const running = without(now.running, id);
  if (mayBeLost) {
    set({ ...now, running, outcomes: { ...now.outcomes, lost: { text: MAY_BE_LOST, failed: true } } });
  } else if (mine !== era) set({ ...now, running });
  else {
    const decided = outcome.failed ? now.decided : new Set(now.decided).add(id);
    set({ running, decided, outcomes: { ...now.outcomes, [id]: outcome } });
  }
  for (const listener of ended) listener();
}
