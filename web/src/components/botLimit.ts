// A bot's monthly limit on the team page: the figures, the words and what the
// gateway's answer to a change means.

export const MAX_LIMIT_USD = 100000;
export const NO_LIMIT = 'No monthly limit';
export const ZERO_NOTE = '0 means no paid calls.';
export const UNCONFIRMED_LIMIT = 'Could not confirm that the limit was changed.';
export const BAD_LIMIT = 'Enter a number of dollars from 0 to 100000.';

export const usedText = (usd: number | null | undefined): string =>
  typeof usd === 'number' ? `$${usd.toFixed(4)}` : 'spend could not be read';

export const limitText = (usd: number | null | undefined): string =>
  typeof usd === 'number' ? `$${usd.toFixed(2)}` : 'limit could not be read';

/** Settled and unconfirmed amounts are told apart, never silently added up. */
export const unconfirmedText = (usd: number | null | undefined): string =>
  typeof usd === 'number' && usd > 0 ? `includes up to $${usd.toFixed(4)} not confirmed yet` : '';

/** The typed limit, or null when it is not one the gateway takes. */
export function readLimit(text: string): number | null {
  if (!text.trim()) return null;
  const n = Number(text);
  return Number.isFinite(n) && n >= 0 && n <= MAX_LIMIT_USD ? n : null;
}

export interface LimitOutcome {
  saved: boolean;
  said: string;
  /** The stored figure, when saved. */
  limit?: number;
}

/** `status` is 0 when no answer arrived. Only the gateway's figure counts as saved. */
export function limitOutcome(status: number, data: any): LimitOutcome {
  if (status === 200 && typeof data?.monthly_limit_usd === 'number') {
    return { saved: true, said: `Saved: $${data.monthly_limit_usd.toFixed(2)} a month.`, limit: data.monthly_limit_usd };
  }
  if (status >= 400 && status < 500 && typeof data?.error === 'string') {
    return { saved: false, said: `The limit was not changed: ${data.error}` };
  }
  return { saved: false, said: UNCONFIRMED_LIMIT };
}

export async function saveLimit(botId: string, limit: number): Promise<LimitOutcome> {
  try {
    const res = await fetch(`/api/workspace/bots/${encodeURIComponent(botId)}/monthly-limit`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ monthly_limit_usd: limit }),
    });
    return limitOutcome(res.status, await res.json().catch(() => null));
  } catch {
    return limitOutcome(0, null);
  }
}
