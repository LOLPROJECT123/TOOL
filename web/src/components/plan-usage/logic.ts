// What `/api/plan-usage` answers, checked and cut down to what the card shows.
// Every text is another program's: it is shown as text and never as markup.

export const UNREADABLE = 'Unreadable';

export const SPANS = [
  { key: 'five_hour', name: '5-hour window' },
  { key: 'seven_day', name: '7-day window' },
  { key: 'spend_limit', name: 'spend limit' },
] as const;

export interface PlanWindow {
  key: string;
  /** The gateway's sentence, or what stands in for it. */
  text: string;
  stale: boolean;
  /** Seconds, known only for a stale one with a report time. */
  age: number | null;
}

export interface Term {
  text: string;
  /** `null` unless it is an https address. */
  href: string | null;
}

export interface Setup {
  settingsFile: string;
  block: string;
  ownScriptLine: string;
  notes: string[];
  terms: Term[];
}

export interface ComplimentaryTier {
  programLabel: string;
  personalNonTransferable: boolean;
  expiresAt: number;
  expiresAtIso: string | null;
  expired: boolean;
}

export interface Status {
  enabled: boolean;
  available: boolean;
  note: string;
  /** Whether a report is on file. */
  reported: boolean;
  windows: PlanWindow[];
  /** `null`: the gateway gave none. */
  setup: Setup | typeof UNREADABLE | null;
  complimentary: ComplimentaryTier | null;
}

const LONGEST = 400;
const LONGEST_PROGRAM_LABEL = 80;
const MAX_EXPIRES_AT = 253_402_300_799; // 9999-12-31T23:59:59Z
const LONGEST_COPIED = 4000;
const MOST = 10;

/** Control characters and marks that reorder or hide text. */
// oxlint-disable-next-line no-control-regex
const HIDDEN = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u061c\u180e\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/g;
/** Full control-char range (including \t and \n) plus hidden/reordering marks. */
// oxlint-disable-next-line no-control-regex
const LABEL_DISALLOWED = /[\u0000-\u001f\u007f-\u009f\u00ad\u061c\u180e\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/;

const bounded = (text: string): string => {
  const plain = text.replace(HIDDEN, '');
  return plain.length > LONGEST ? `${plain.slice(0, LONGEST)}…` : plain;
};

const record = (v: unknown): Record<string, unknown> | null =>
  typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;

const shown = (v: unknown): string => (typeof v === 'string' && v !== '' ? bounded(v) : UNREADABLE);

/** A text to be pasted elsewhere is given whole and unchanged, or not at all. */
function copied(v: unknown, lines: boolean): string | null {
  if (typeof v !== 'string' || v === '' || v.length > LONGEST_COPIED) return null;
  if (v.replace(HIDDEN, '') !== v || (!lines && v.includes('\n'))) return null;
  return v;
}

/** The address, if it is an https one. */
export function httpsLink(v: string): string | null {
  if (!/^https:\/\//i.test(v)) return null;
  try {
    return new URL(v).protocol === 'https:' ? v : null;
  } catch {
    return null;
  }
}

const moment = (v: unknown): number | null => {
  const at = typeof v === 'string' ? Date.parse(v) : NaN;
  return Number.isFinite(at) ? at : null;
};

function parseSetup(v: unknown): Status['setup'] {
  if (v === null) return null;
  const s = record(v);
  if (!s) return UNREADABLE;
  const settingsFile = copied(s.settings_file, false);
  const block = copied(s.block, true);
  const ownScriptLine = copied(s.own_script_line, false);
  if (!settingsFile || !block || !ownScriptLine || !Array.isArray(s.notes) || !Array.isArray(s.terms)) return UNREADABLE;
  return {
    settingsFile,
    block,
    ownScriptLine,
    notes: s.notes.slice(0, MOST).map(shown),
    terms: s.terms.slice(0, MOST).map((t) => {
      const text = shown(t);
      // The link is the address as sent: one that was cut is no link.
      return { text, href: typeof t === 'string' && t === text ? httpsLink(t) : null };
    }),
  };
}

/** `now` is the gateway's clock in milliseconds, when the answer tells it. */
function parseWindow(all: unknown[], span: (typeof SPANS)[number], now: number | null): PlanWindow {
  const w = all.map(record).find((x) => x?.window === span.key);
  const plain = { key: span.key, stale: false, age: null };
  if (!w) return { ...plain, text: `${span.name}: unknown` };
  if (typeof w.text !== 'string' || w.text === '' || typeof w.stale !== 'boolean') {
    return { ...plain, text: `${span.name}: ${UNREADABLE}` };
  }
  const measured = moment(record(w.used)?.measured_at);
  const age = w.stale && now !== null && measured !== null ? Math.max(0, Math.floor((now - measured) / 1000)) : null;
  return { key: span.key, text: bounded(w.text), stale: w.stale, age };
}

/** Strict parser: any malformed complimentary object is ignored as `null`. */
export function parseComplimentary(v: unknown): ComplimentaryTier | null {
  const c = record(v);
  if (!c) return null;
  if (typeof c.program_label !== 'string') return null;
  if (LABEL_DISALLOWED.test(c.program_label)) return null;
  const programLabel = c.program_label.trim();
  if (programLabel === '' || [...programLabel].length > LONGEST_PROGRAM_LABEL) return null;
  if (typeof c.personal_non_transferable !== 'boolean') return null;
  if (
    typeof c.expires_at !== 'number' ||
    !Number.isInteger(c.expires_at) ||
    c.expires_at <= 0 ||
    c.expires_at > MAX_EXPIRES_AT ||
    !Number.isFinite(new Date(c.expires_at * 1000).getTime())
  ) {
    return null;
  }
  if (typeof c.expired !== 'boolean') return null;
  let expiresAtIso: string | null = null;
  if (c.expires_at_iso !== undefined && c.expires_at_iso !== null) {
    if (typeof c.expires_at_iso !== 'string' || moment(c.expires_at_iso) === null) return null;
    expiresAtIso = c.expires_at_iso;
  }
  return {
    programLabel,
    personalNonTransferable: c.personal_non_transferable,
    expiresAt: c.expires_at,
    expiresAtIso,
    expired: c.expired,
  };
}

/** `null` when the answer cannot be understood at all. */
export function parseStatus(v: unknown): Status | null {
  const s = record(v);
  if (!s || typeof s.enabled !== 'boolean' || typeof s.available !== 'boolean' || !Array.isArray(s.windows)) return null;
  const windows: unknown[] = s.windows;
  const reported = moment(s.reported_at);
  const age = typeof s.age_seconds === 'number' && s.age_seconds >= 0 ? s.age_seconds : null;
  // The report's time and its age give the gateway's own clock.
  const now = reported !== null && age !== null ? reported + age * 1000 : null;
  return {
    enabled: s.enabled,
    available: s.available,
    note: shown(s.note),
    reported: typeof s.reported_at === 'string',
    windows: SPANS.map((span) => parseWindow(windows, span, now)),
    setup: parseSetup(s.setup),
    complimentary: parseComplimentary(s.complimentary),
  };
}

export function complimentaryExpiryWords(tier: ComplimentaryTier, nowMs: number = Date.now()): string {
  const d = new Date(tier.expiresAt * 1000);
  if (!Number.isFinite(d.getTime()) || tier.expiresAt <= 0 || tier.expiresAt > MAX_EXPIRES_AT) {
    return tier.expired ? 'Expired (unknown date)' : 'Expiry date unknown';
  }
  const date = d.toISOString().slice(0, 10);
  if (tier.expired) return `Expired ${date}`;
  const daysLeft = Math.max(0, Math.ceil((tier.expiresAt * 1000 - nowMs) / 86_400_000));
  return `Expires ${date} (${daysLeft} day${daysLeft === 1 ? '' : 's'} left)`;
}

export function ageWords(seconds: number): string {
  const [size, unit] = seconds >= 172800 ? [86400, 'day'] : seconds >= 7200 ? [3600, 'hour'] : [60, 'minute'];
  const n = Math.floor(seconds / size);
  return n < 1 ? 'less than a minute old' : `${n} ${unit}${n === 1 ? '' : 's'} old`;
}
