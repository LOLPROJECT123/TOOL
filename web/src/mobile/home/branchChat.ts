import type { SessionRecord } from '../../types';

export type BranchChatResponse =
  | { ok: true; session: SessionRecord; branchId: string; notes: string[] }
  /** `mayExist`: the copy may have been made, so the chat list is read again. */
  | { ok: false; problem: string; mayExist?: true };

const MISSING_CHAT_PROBLEM = 'Open or start a chat first.';
const NETWORK_PROBLEM =
  'Could not reach the gateway, so the chat may not have been copied. Look at your chat list.';
const UNREAD_PROBLEM = 'The chat may have been copied, but the answer could not be read. Look at your chat list.';

/**
 * Ask the gateway to copy `fromSessionId` into a new branched chat.
 * Pure helper so the request/response validation can be tested without React.
 */
export async function requestBranchChat(
  fromSessionId: string | null | undefined,
  name: string,
  fetchImpl: typeof fetch = fetch,
): Promise<BranchChatResponse> {
  if (!fromSessionId?.trim()) {
    return { ok: false, problem: MISSING_CHAT_PROBLEM };
  }

  const trimmed = name.trim();
  const body = JSON.stringify(trimmed ? { label: trimmed } : {});

  let res: Response;
  try {
    res = await fetchImpl(`/api/sessions/${encodeURIComponent(fromSessionId)}/branch`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body,
    });
  } catch {
    return { ok: false, problem: NETWORK_PROBLEM, mayExist: true };
  }

  const raw = await res.json().catch(() => null);
  const data = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const errorMessage =
    typeof data.error === 'string' && data.error.trim()
      ? data.error
      : `The chat could not be copied (${res.status}).`;

  const session = data.session;
  const sessionId =
    session !== null && typeof session === 'object'
      ? (session as Record<string, unknown>).id
      : undefined;
  const hasValidSessionId = typeof sessionId === 'string' && sessionId.trim().length > 0;
  const branchId = data.branch_id;
  const hasValidBranchId = typeof branchId === 'string' && branchId.trim().length > 0;

  // A server error the gateway did not word does not say that nothing was made.
  if (res.status >= 500 && !(typeof data.error === 'string' && data.error.trim())) {
    return {
      ok: false,
      problem: `The chat may have been copied: the server failed (${res.status}). Look at your chat list.`,
      mayExist: true,
    };
  }
  if (!res.ok) return { ok: false, problem: errorMessage };
  if (!hasValidSessionId || !hasValidBranchId || sessionId !== branchId) {
    return { ok: false, problem: UNREAD_PROBLEM, mayExist: true };
  }

  const notes = Array.isArray(data.notes)
    ? data.notes.filter((n): n is string => typeof n === 'string' && n.trim().length > 0)
    : [];

  return {
    ok: true,
    session: session as SessionRecord,
    branchId,
    notes,
  };
}
