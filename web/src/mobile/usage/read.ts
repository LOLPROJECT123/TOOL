// Checks on the answers this screen reads, and the words the desktop does not
// export. No React. An answer that does not fit is `null`, never a shorter one.

import { bounded } from '../../components/provider-balances/logic';
import { formatCurrencyAmount, formatMoney, parseUsageHistoryResponse } from '../../components/usage-meter/format';
import type { MeterValue, UsageHistoryResponse } from '../../components/usage-meter/types';

const record = (v: unknown): Record<string, unknown> | null =>
  typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;

const whole = (v: unknown) => typeof v === 'number' && Number.isInteger(v) && v >= 0;

/** An amount the gateway gave: a number, or said to be unknown. */
function amount(v: unknown): boolean {
  const a = record(v);
  if (!a || typeof a.unit !== 'string') return false;
  if (a.kind === 'unknown') return true;
  return (a.kind === 'exact' || a.kind === 'estimated') && typeof a.value === 'number' && Number.isFinite(a.value) && a.value >= 0;
}

const DAY = /^\d{4}-\d{2}-\d{2}$/;

/**
 * The 30-day history. The desktop's reader lets a missing figure or count pass
 * as "not there", which would show less than is known, so those are checked
 * first.
 */
export function historyOf(raw: unknown): UsageHistoryResponse | null {
  const h = record(raw);
  if (!h || typeof h.currency !== 'string' || !h.currency.trim() || !Array.isArray(h.rows)) return null;
  if (typeof h.from !== 'string' || !DAY.test(h.from) || typeof h.to !== 'string' || !DAY.test(h.to)) return null;
  const fits = h.rows.every((v) => {
    const row = record(v);
    if (!row || typeof row.no_cost !== 'boolean') return false;
    if (row.no_cost) return true;
    return (
      amount(row.spent) &&
      amount(row.reserved) &&
      amount(row.unconfirmed) &&
      (row.unconfirmed_calls === null || whole(row.unconfirmed_calls))
    );
  });
  return fits ? parseUsageHistoryResponse(raw) : null;
}

/** An amount of the history, saying when it is an estimate. */
export function money(value: MeterValue | undefined, currency: string): string {
  const words = formatMoney(value, currency);
  return value?.kind === 'estimated' ? `${words} (estimated)` : words;
}

export interface AccountNote {
  provider: string;
  note: string;
  ends_on: string | null;
  days_left: number | null;
}

export function notesOf(raw: unknown): AccountNote[] | null {
  const list = record(raw)?.notes;
  if (!Array.isArray(list)) return null;
  const fits = list.every((v) => {
    const n = record(v);
    return (
      !!n &&
      typeof n.provider === 'string' &&
      typeof n.note === 'string' &&
      (n.ends_on === null || typeof n.ends_on === 'string') &&
      (n.days_left === null || (typeof n.days_left === 'number' && Number.isInteger(n.days_left)))
    );
  });
  return fits ? (list as AccountNote[]) : null;
}

/** The words of the desktop's notes list, and one for a date it can't count to. */
export function endWords(n: AccountNote): string {
  if (n.ends_on === null) return 'no end date';
  if (n.days_left === null) return `ends on ${n.ends_on}, days left not known`;
  if (n.days_left < 0) return `ended (${n.ends_on})`;
  if (n.days_left === 0) return `ends on ${n.ends_on}, today`;
  return `ends on ${n.ends_on}, ${n.days_left} day${n.days_left === 1 ? '' : 's'} left`;
}

/** A dollar figure of a cap. A tiny one is not shown as zero. */
export const capAmount = (v: number | null): string => (v === null ? 'Unreadable' : formatCurrencyAmount(v));

/** What is left, rounded down, so that it never reads as more than there is. */
export function leftAmount(v: number | null): string {
  if (v === null || v < 0.0001) return capAmount(v);
  const scale = v < 0.01 ? 10_000 : 100;
  // The margin absorbs rounding in binary fractions.
  return capAmount(Math.floor(v * scale * (1 + 1e-12)) / scale);
}

const CAP_STATES: Record<string, string> = {
  ok: '',
  off: 'Paid calls are off.',
  cap_reached: 'Cap reached.',
  refusing: 'Paid calls are refused.',
};

/** What to say under a cap: the gateway's note, or words for its state. */
export const capWords = (state: string, note: string): string =>
  bounded(note) ||(state in CAP_STATES ? CAP_STATES[state] : 'State not known.');
