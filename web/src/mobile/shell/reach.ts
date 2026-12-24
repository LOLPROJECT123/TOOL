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
