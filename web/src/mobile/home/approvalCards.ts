/** Pure parser and payload builder for phone approval cards (`gateway/src/api/phone.rs`). */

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
