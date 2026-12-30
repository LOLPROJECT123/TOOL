// Pure erasable TypeScript helpers for editing a compaction summary (#145).
// Imported directly by Node's `--test` runner and by ContextTuckChip.tsx.

export const MAX_SUMMARY_EDIT_BYTES = 16384;
export const MAX_SUMMARY_EDIT_BODY_BYTES = 32 * 1024;
const SUMMARY_EDIT_TIMEOUT_MS = 30_000;

const utf8Encoder = new TextEncoder();

export interface EditSummaryResponse {
  ok: true;
  snapshot_id: string;
  session_id: string;
  summary_event_id: string;
  text: string;
  redacted: boolean;
  edited: true;
}

export type SummaryValidationResult =
  | { ok: true; text: string; bytes: number }
  | { ok: false; error: string; bytes: number };

export function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).byteLength;
}

export function validateSummaryEdit(text: string, sessionId?: string): SummaryValidationResult {
  const bytes = utf8ByteLength(text);
  if (text.trim().length === 0) {
    return { ok: false, error: 'Summary cannot be empty.', bytes };
  }
  if (bytes > MAX_SUMMARY_EDIT_BYTES) {
    return {
      ok: false,
      error: `Summary exceeds the ${MAX_SUMMARY_EDIT_BYTES} byte limit (${bytes} bytes).`,
      bytes,
    };
  }
  const payload = sessionId ? { summary: text, session_id: sessionId } : { summary: text };
  const bodyBytes = utf8ByteLength(JSON.stringify(payload));
  if (bodyBytes > MAX_SUMMARY_EDIT_BODY_BYTES) {
    return {
      ok: false,
      error: `Encoded summary request exceeds the ${MAX_SUMMARY_EDIT_BODY_BYTES} byte limit (${bodyBytes} bytes).`,
      bytes,
    };
  }
  return { ok: true, text, bytes };
}

export function parseEditSummaryResponse(data: unknown): EditSummaryResponse | null {
  if (typeof data !== 'object' || data === null) return null;
  const d = data as Record<string, unknown>;
  if (
    d.ok !== true ||
    typeof d.snapshot_id !== 'string' ||
    d.snapshot_id.length === 0 ||
    typeof d.session_id !== 'string' ||
    d.session_id.length === 0 ||
    typeof d.summary_event_id !== 'string' ||
    d.summary_event_id.length === 0 ||
    typeof d.text !== 'string' ||
    typeof d.redacted !== 'boolean' ||
    d.edited !== true
  ) {
    return null;
  }
  return {
    ok: true,
    snapshot_id: d.snapshot_id,
    session_id: d.session_id,
    summary_event_id: d.summary_event_id,
    text: d.text,
    redacted: d.redacted,
    edited: true,
  };
}

export function savedSummaryMessage(redacted: boolean): string {
  return redacted
    ? 'Saved. Secrets found in the text were redacted before saving.'
    : 'Summary saved.';
}

function mapEditError(status: number, body: Record<string, unknown>): string {
  const serverError = typeof body.error === 'string' && body.error.trim() ? body.error : undefined;
  const code = typeof body.code === 'string' ? body.code : undefined;

  if (status === 409) {
    if (code === 'working') {
      return serverError ?? 'This chat is still working on a reply. Wait for it, or press Stop first.';
    }
    if (code === 'already_undone') {
      return serverError ?? 'These messages were already put back, so the summary can no longer be edited.';
    }
    if (code === 'session_mismatch') {
      return serverError ?? 'These messages were tucked away in a different chat. Open that chat to edit the summary.';
    }
    if (code === 'summary_not_active') {
      return serverError ?? 'This summary is no longer active and cannot be edited.';
    }
    return serverError ?? 'Could not save summary because the chat state changed (409).';
  }
  if (status === 403) {
    return serverError ?? 'Only the owner can edit a compaction summary.';
  }
  if (status === 413) {
    return serverError ?? 'Request body exceeds the 32 KiB limit.';
  }
  if (status === 400) {
    return serverError ?? 'Summary could not be saved (invalid request).';
  }
  if (status === 404) {
    return serverError ?? 'No tucked-away messages with that id.';
  }
  return serverError ?? `Could not save summary (${status}).`;
}

export async function submitSummaryEdit(
  snapshotId: string,
  summary: string,
  sessionId?: string,
  signal?: AbortSignal,
): Promise<EditSummaryResponse> {
  if (!snapshotId.trim()) {
    throw new Error('Missing snapshot id.');
  }
  const validated = validateSummaryEdit(summary, sessionId);
  if (!validated.ok) {
    throw new Error(validated.error);
  }

  const controller = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, SUMMARY_EDIT_TIMEOUT_MS);

  const onCallerAbort = () => controller.abort();
  if (signal) {
    if (signal.aborted) {
      clearTimeout(timer);
      throw new Error('Save cancelled.');
    }
    signal.addEventListener('abort', onCallerAbort, { once: true });
  }

  try {
    const payload = sessionId ? { summary: validated.text, session_id: sessionId } : { summary: validated.text };
    const res = await fetch(`/api/compaction/${encodeURIComponent(snapshotId)}/summary`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal: controller.signal,
    });

    const rawText = await res.text();
    let parsed: unknown = null;
    if (rawText.length > 0) {
      try {
        parsed = JSON.parse(rawText);
      } catch {
        if (!res.ok) {
          throw new Error(mapEditError(res.status, {}));
        }
        throw new Error('Gateway returned malformed JSON while saving summary.');
      }
    }

    if (!res.ok) {
      const body = typeof parsed === 'object' && parsed !== null ? (parsed as Record<string, unknown>) : {};
      throw new Error(mapEditError(res.status, body));
    }

    const ok = parseEditSummaryResponse(parsed);
    if (!ok) {
      throw new Error('Gateway returned an unexpected response while saving summary.');
    }
    return ok;
  } catch (err) {
    if (timedOut) {
      throw new Error('Timed out while saving summary. Please try again.');
    }
    if (signal?.aborted) {
      throw new Error('Save cancelled.');
    }
    if (err instanceof TypeError) {
      throw new Error('Could not reach the gateway to save the summary.');
    }
    throw err instanceof Error ? err : new Error(String(err));
  } finally {
    clearTimeout(timer);
    if (signal) {
      signal.removeEventListener('abort', onCallerAbort);
    }
  }
}
