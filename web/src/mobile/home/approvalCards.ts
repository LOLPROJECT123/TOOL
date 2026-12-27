/** Parser, payload builder and decision state for phone approval cards (`gateway/src/api/phone.rs`). */
import { onSignOut } from '../shell/reach.ts';

export interface PhoneSession {
  id: string;
  /** The chat's title, or `null` when the id is not a chat. */
  title: string | null;
}

/** One pending approval card from `GET /api/phone/approvals`. Deliberately has no `code` field. */
export interface PhoneApprovalCard {
  id: string;
  summary: string;
  risk: string;
  expires_at: string;
  payload_hash: string;
  session: PhoneSession;
  workspace: string | null;
  requested_by: string | null;
  can_approve_here: boolean;
  note: string | null;
  /** Git HEAD-only binding caveat; omitted when no git state is recorded. */
  binding_note?: string | null;
}

export type ApprovalDecision = 'approved' | 'denied';

export interface DecidePayload {
  payload_hash: string;
  code: string;
  decision: ApprovalDecision;
}

export type DecidePayloadResult =
  | { ok: true; payload: DecidePayload }
  | { ok: false; error: string };

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

export const UNKNOWN_OUTCOME = 'It is not known whether the decision went through. Look at the list before you try again.';

/** Each request has its own code, and no screen shows it. */
export const CODE_WHERE =
  "Each request has its own code, used once. Only the owner can read it, in the approvals list of the computer that runs TOOL (GET /api/approvals). That address needs the owner's token (see README) and lists only the newest 50 requests; no screen of TOOL shows it yet.";

export const NO_LONGER_WAITS =
  'This request no longer waits: it was decided, used or has expired. This says nothing about an earlier press.';

export type DecideResult = { kind: 'done' } | { kind: 'refused' | 'unknown' | 'gone'; message: string };

/** A decision with no answer for this long is given up: the cards are free again. */
export const DECIDE_MS = 60000;

/**
 * Sends a decision. "Refused" only where the gateway said it did not take it.
 * A code is taken once, so trying again after giving up cannot decide twice.
 */
export async function sendDecision(id: string, payload: DecidePayload, fetchImpl: typeof fetch = fetch): Promise<DecideResult> {
  const stop = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const tooLong = new Promise<DecideResult>((resolve) => {
    timer = setTimeout(() => {
      resolve({ kind: 'unknown', message: UNKNOWN_OUTCOME });
      stop.abort();
    }, DECIDE_MS);
  });
  try {
    return await Promise.race([answerTo(id, payload, fetchImpl, stop.signal), tooLong]);
  } finally {
    clearTimeout(timer);
  }
}

async function answerTo(id: string, payload: DecidePayload, fetchImpl: typeof fetch, signal: AbortSignal): Promise<DecideResult> {
  let res: Response;
  try {
    res = await fetchImpl(`/api/phone/approvals/${encodeURIComponent(id)}/decide`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal,
    });
  } catch {
    return { kind: 'unknown', message: UNKNOWN_OUTCOME };
  }
  const data: unknown = await res.json().catch(() => null);
  const answer = isRecord(data) ? data : {};
  if (res.ok && answer.ok === true) return { kind: 'done' };
  // Also what a second press gets after the first one went through.
  if (res.status === 404) return { kind: 'gone', message: NO_LONGER_WAITS };
  const said = !res.ok && isNonEmptyString(answer.error) ? answer.error : '';
  if (said && (answer.decided === false || res.status < 500)) return { kind: 'refused', message: said };
  return { kind: 'unknown', message: said ? `${said} ${UNKNOWN_OUTCOME}` : UNKNOWN_OUTCOME };
}

/** The expiry time as this device writes dates, or as it came if it is not one. */
export function expiryText(iso: string): string {
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? iso : at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

// What outlives the sheet: the request whose decision is on its way, and how
// decisions ended when their sheet was no longer open. No code is kept here.
export interface Outcome {
  id: number;
  text: string;
}
let sendingId: string | null = null;
// Which send holds the slot, so that an older one's end does not free a newer.
let sends = 0;
let left: readonly Outcome[] = [];
let said = 0;
let signOuts = 0;
const watchers = new Set<() => void>();
const tell = () => watchers.forEach((watcher) => watcher());
const subscribe = (watcher: () => void) => {
  watchers.add(watcher);
  return () => void watchers.delete(watcher);
};

export const sending = {
  get: () => sendingId,
  /** Takes the slot; `end` with the number given back frees it. */
  start(id: string): number {
    sendingId = id;
    tell();
    return ++sends;
  },
  end(send: number) {
    if (send !== sends) return;
    sendingId = null;
    tell();
  },
  subscribe,
};

export const outcome = {
  get: () => left,
  say(text: string) {
    left = [...left, { id: ++said, text }];
    tell();
  },
  dismiss(id: number) {
    left = left.filter((one) => one.id !== id);
    tell();
  },
  subscribe,
};

/** Goes up at every sign-out and new pairing: an older answer is then dropped. */
export const signOutCount = () => signOuts;

onSignOut(() => {
  signOuts += 1;
  sendingId = null;
  left = [];
  tell();
});

const isNonEmptyString = (value: unknown): value is string =>
  typeof value === 'string' && value.trim().length > 0;

/**
 * Validates `GET /api/phone/approvals` (`{ approvals: [...] }`).
 * Returns `null` when the payload or any card is malformed so an unreadable
 * response is never shown as "0 approvals".
 */
export function parsePhoneApprovals(raw: unknown): PhoneApprovalCard[] | null {
  if (!isRecord(raw) || !Array.isArray(raw.approvals)) return null;
  const out: PhoneApprovalCard[] = [];
  for (const item of raw.approvals) {
    if (!isRecord(item)) return null;
    if (!isNonEmptyString(item.id)) return null;
    if (typeof item.summary !== 'string') return null;
    if (!isNonEmptyString(item.risk)) return null;
    if (!isNonEmptyString(item.expires_at)) return null;
    if (!isNonEmptyString(item.payload_hash)) return null;
    if (!isRecord(item.session) || !isNonEmptyString(item.session.id)) return null;
    if (item.session.title !== null && item.session.title !== undefined && typeof item.session.title !== 'string') {
      return null;
    }
    if (typeof item.can_approve_here !== 'boolean') return null;
    if (item.workspace !== null && item.workspace !== undefined && typeof item.workspace !== 'string') return null;
    if (item.requested_by !== null && item.requested_by !== undefined && typeof item.requested_by !== 'string') {
      return null;
    }
    if (item.note !== null && item.note !== undefined && typeof item.note !== 'string') return null;
    if (item.binding_note !== null && item.binding_note !== undefined && typeof item.binding_note !== 'string') {
      return null;
    }
    const card: PhoneApprovalCard = {
      id: item.id,
      summary: item.summary,
      risk: item.risk,
      expires_at: item.expires_at,
      payload_hash: item.payload_hash,
      session: {
        id: item.session.id,
        title: typeof item.session.title === 'string' ? item.session.title : null,
      },
      workspace: typeof item.workspace === 'string' ? item.workspace : null,
      requested_by: typeof item.requested_by === 'string' ? item.requested_by : null,
      can_approve_here: item.can_approve_here,
      note: typeof item.note === 'string' ? item.note : null,
    };
    if (typeof item.binding_note === 'string') card.binding_note = item.binding_note;
    out.push(card);
  }
  return out;
}

/**
 * Validates and builds the body for `POST /api/phone/approvals/{id}/decide`.
 * Strictly refuses `'approved'` when `!card.can_approve_here`.
 */
export function buildDecidePayload(
  card: PhoneApprovalCard,
  code: string,
  decision: string,
): DecidePayloadResult {
  if (decision !== 'approved' && decision !== 'denied') {
    return { ok: false, error: 'Decision must be "approved" or "denied". Nothing was decided.' };
  }
  const trimmed = typeof code === 'string' ? code.trim() : '';
  if (!trimmed) {
    return { ok: false, error: 'Enter the single-use approval code.' };
  }
  if (decision === 'approved' && !card.can_approve_here) {
    return { ok: false, error: card.note || 'Approve this request on the computer.' };
  }
  return {
    ok: true,
    payload: {
      payload_hash: card.payload_hash,
      code: trimmed,
      decision,
    },
  };
}
