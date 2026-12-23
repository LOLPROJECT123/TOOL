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

/** JSON from the gateway, or a `GatewayProblem` with a plain message. */
export async function getJson<T>(url: string, otherwise: string, init?: RequestInit): Promise<T> {
  let res: Response;
  try {
    res = await fetch(url, init);
  } catch {
    throw new GatewayProblem(0, UNREACHABLE);
  }
  const data = await res.json().catch(() => null);
  if (!res.ok || data === null) throw new GatewayProblem(res.status, problemText(res.status, data, otherwise));
  return data as T;
}

export const postJson = (body: unknown, method = 'POST'): RequestInit => ({
  method,
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

export const messageOf = (e: unknown, otherwise: string) => (e instanceof GatewayProblem ? e.message : otherwise);
