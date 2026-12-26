// Reading the gateway's answers about provider balances, and the words shown
// for them. Plain functions, no React.

import { envOnly } from '../airplane.ts';

export interface Amount {
  label: string;
  kind: 'exact' | 'unknown';
  value?: string;
  unit: string;
  reason?: string;
}

export interface Entry {
  provider: string;
  name: string;
  enabled: boolean;
  key_stored: boolean;
  what_on_means: string;
  state: string;
  old: boolean;
  amounts: Amount[];
  measured_at?: string;
  age_seconds?: number;
  note?: string;
  /** Set when `state` is a refusal: what holds it. */
  held?: string;
}

export const LOCAL_ONLY_WORDS =
  'Local Only is on, so nothing is sent. Turn it off in Settings → Privacy → Local Only lock (on a phone: Home, the privacy button) to ask for balances.';
export const ENV_OFF_WORDS = envOnly('ask for balances', 'nothing is sent');
export const UNSURE_OFF_WORDS =
  'TOOL could not tell whether Local Only or Airplane Mode is on, so it is treated as on and nothing is asked. Open the balances again to check.';
export const AIRPLANE_OFF_WORDS = 'Airplane Mode is on, so nothing is sent. Turn it off in Settings → Airplane Mode to ask for balances.';
export const OFF_WORDS = 'Off. Nothing is sent.';
export const KEY_STORED = 'Key stored in TOOL';
export const NO_KEY = 'No key stored';

const LONGEST = 400;

/** Gateway text, cut so that no answer can fill the page. */
export const bounded = (text: string): string => (text.length > LONGEST ? `${text.slice(0, LONGEST)}…` : text);

const record = (v: unknown): Record<string, unknown> | null =>
  typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;

const words = (v: unknown): v is string => typeof v === 'string' && v.length > 0;

function parseAmount(v: unknown): Amount | null {
  const a = record(v);
  if (!a || !words(a.label) || !words(a.unit)) return null;
  const label = bounded(a.label);
  const unit = bounded(a.unit);
  if (a.kind === 'exact') {
    // Shown with the provider's own digits, so it is text and never cut.
    return words(a.value) && a.value.length <= 64 ? { label, unit, kind: 'exact', value: a.value } : null;
  }
  if (a.kind !== 'unknown' || a.value !== undefined) return null;
  return { label, unit, kind: 'unknown', ...(words(a.reason) && { reason: bounded(a.reason) }) };
}

/** One provider's entry, or `null` if anything in it is missing or wrong. */
export function parseEntry(v: unknown): Entry | null {
  const e = record(v);
  if (
    !e ||
    !words(e.provider) ||
    !words(e.name) ||
    typeof e.enabled !== 'boolean' ||
    typeof e.key_stored !== 'boolean' ||
    !words(e.what_on_means) ||
    typeof e.state !== 'string' ||
    typeof e.old !== 'boolean' ||
    !Array.isArray(e.amounts)
  ) {
    return null;
  }
  const amounts = e.amounts.map(parseAmount);
  if (amounts.some((a) => a === null)) return null;
  const answered = e.measured_at !== undefined || e.age_seconds !== undefined;
  if (answered) {
    if (!words(e.measured_at) || Number.isNaN(Date.parse(e.measured_at))) return null;
    if (typeof e.age_seconds !== 'number' || !Number.isFinite(e.age_seconds) || e.age_seconds < 0) return null;
  } else if (amounts.length > 0) {
    return null;
  }
  return {
    provider: e.provider,
    name: bounded(e.name),
    enabled: e.enabled,
    key_stored: e.key_stored,
    what_on_means: bounded(e.what_on_means),
    state: e.state,
    old: e.old,
    amounts: amounts as Amount[],
    ...(answered && { measured_at: e.measured_at as string, age_seconds: e.age_seconds as number }),
    ...(words(e.note) && { note: bounded(e.note) }),
    ...(words(e.held) && { held: e.held }),
  };
}

/** The whole list, or `null`: half an answer is not a shorter list. */
export function parseList(v: unknown): Entry[] | null {
  const list = record(v)?.providers;
  if (!Array.isArray(list)) return null;
  const entries = list.map(parseEntry);
  if (entries.some((e) => e === null)) return null;
  const all = entries as Entry[];
  return new Set(all.map((e) => e.provider)).size === all.length ? all : null;
}

export function stateWords(state: string): string {
  if (state === 'Off.') return OFF_WORDS;
  if (state === 'No key stored.') return NO_KEY;
  return state.trim() ? bounded(state) : 'State unknown.';
}

const counted = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'}`;

export function ageWords(seconds: number): string {
  if (seconds < 60) return 'Checked less than a minute ago when read.';
  if (seconds < 3600) return `Checked ${counted(Math.floor(seconds / 60), 'minute')} ago when read.`;
  if (seconds < 48 * 3600) return `Checked ${counted(Math.floor(seconds / 3600), 'hour')} ago when read.`;
  return `Checked ${counted(Math.floor(seconds / 86400), 'day')} ago when read.`;
}

const two = (n: number) => String(n).padStart(2, '0');

/** The time of day, with the day as well when that was not today. */
export function clockWords(at: Date, now: Date): string {
  const time = `${two(at.getHours())}:${two(at.getMinutes())}`;
  if (at.toDateString() === now.toDateString()) return time;
  const day = at.toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    ...(at.getFullYear() !== now.getFullYear() && { year: 'numeric' }),
  });
  return `${day}, ${time}`;
}

/** How old the answer shown is. `null`: there is none. */
export function answerWords(e: Pick<Entry, 'measured_at' | 'age_seconds' | 'old'>, now: Date): string | null {
  if (e.measured_at === undefined || e.age_seconds === undefined) return null;
  const age = ageWords(e.age_seconds);
  return e.old ? `Old answer from ${clockWords(new Date(e.measured_at), now)}. ${age}` : age;
}

export function amountWords(a: Amount): string {
  if (a.kind === 'exact') return `${a.value} ${a.unit}`;
  return a.reason ? `unknown (${a.reason})` : 'unknown';
}

/** Whether there is nothing the gateway would send for this provider. */
export const cannotAsk = (e: Entry, localOnly: boolean): boolean => !e.enabled || !e.key_stored || localOnly;

/** The typed key, taken out of the field: it stays nowhere on the page. */
export function takeKey(field: { value: string }): string {
  const key = field.value.trim();
  field.value = '';
  return key;
}
