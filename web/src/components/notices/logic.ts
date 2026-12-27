// Reading the gateway's answer about notices, and the words shown for it.
// Plain functions, no React. See docs/notices.md.

export type Notice = { key: string; event: string } & (
  | { kind: 'chat_failures'; count: number; at_least: boolean }
  | {
      kind: 'low_balance';
      name: string;
      /** Pools that can stand in for each other: each is below the limit. */
      amounts: { label: string; amount: string }[];
      currency: string;
      limit: string;
      /** `null`: when the answer was taken is not known. */
      age_seconds: number | null;
      old: boolean;
    }
  | { kind: 'provider_cap'; name: string; used_usd: number; cap_usd: number; held_usd: number | null }
  | {
      kind: 'bot_cap';
      name: string;
      used_usd: number;
      unconfirmed_usd: number;
      limit_usd: number;
      held_usd: number | null;
    }
  | {
      kind: 'reminder';
      /** The task's title: the owner's text. */
      title: string;
      /** When it was due, as the gateway stores it. */
      due: string;
      late: boolean;
      /** Reminders of the same task that came before and were not put away. */
      earlier: number;
      /** Older rows may be gone, so there were at least `earlier`. */
      at_least: boolean;
      /** For a task that waits for an event: which one. `due` is the first time. */
      happened?: string;
      /** How many times it happened since `due`; absent: not known. */
      times?: number;
    }
);

export interface Limit {
  provider: string;
  name: string;
  currency: string;
  limit: string;
  /** Why this limit cannot give a notice now. */
  problem?: string;
}

export interface Report {
  notices: Notice[];
  chat_gaps: string[];
  unread: ('chats' | 'caps' | 'reminders')[];
  limits: Limit[];
}

/** The providers TOOL can ask for a balance. */
export const BALANCE_PROVIDERS = [
  { id: 'deepseek', name: 'DeepSeek' },
  { id: 'openrouter', name: 'OpenRouter' },
  { id: 'ollama_cloud', name: 'Ollama Cloud' },
];

/** The events the gateway can remind of. Another one is shown by its name. */
const HAPPENED_WORDS: Record<string, string> = {
  on_session_complete: 'a chat reply finished',
  on_approval_resolved: 'an approval was decided',
};

const LONGEST = 200;
const bounded = (text: string): string => (text.length > LONGEST ? `${text.slice(0, LONGEST)}…` : text);

type Fields = Record<string, unknown>;
const record = (v: unknown): Fields | null =>
  typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Fields) : null;
const words = (v: unknown): v is string => typeof v === 'string' && v.length > 0;
const amount = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0;

function parseNotice(v: unknown): Notice | null {
  const n = record(v);
  if (!n || !words(n.key) || !words(n.event)) return null;
  const base = { key: n.key, event: n.event };
  if (n.kind === 'chat_failures') {
    if (!amount(n.count) || n.count < 1 || typeof n.at_least !== 'boolean') return null;
    return { ...base, kind: n.kind, count: n.count, at_least: n.at_least };
  }
  if (n.kind === 'reminder') {
    const { title, due, late, earlier, at_least } = n;
    if (typeof title !== 'string' || !words(due) || Number.isNaN(Date.parse(due))) return null;
    if (typeof late !== 'boolean' || !amount(earlier) || typeof at_least !== 'boolean') return null;
    const read: Notice = { ...base, kind: n.kind, title: bounded(title), due, late, earlier, at_least };
    const { happened, times } = n;
    if (happened === undefined) return read;
    if (!words(happened)) return null;
    // A count that cannot be read is left out: the reminder is still shown.
    const counts = amount(times) && Number.isInteger(times) && times >= 1;
    return { ...read, happened: bounded(happened), ...(counts && { times }) };
  }
  if (typeof n.name !== 'string') return null;
  const name = bounded(n.name);
  if (n.kind === 'low_balance') {
    const age = n.age_seconds;
    if (!words(n.currency) || !words(n.limit) || !Array.isArray(n.amounts) || n.amounts.length === 0) return null;
    if (typeof n.old !== 'boolean' || (age !== null && !amount(age))) return null;
    const amounts = n.amounts.map((raw) => {
      const a = record(raw);
      return a && words(a.label) && words(a.amount) ? { label: bounded(a.label), amount: bounded(a.amount) } : null;
    });
    if (amounts.some((a) => a === null)) return null;
    return {
      ...base,
      kind: n.kind,
      name,
      amounts: amounts as { label: string; amount: string }[],
      currency: n.currency,
      limit: n.limit,
      age_seconds: age,
      old: n.old,
    };
  }
  const { used_usd, held_usd } = n;
  if (!amount(used_usd) || (held_usd !== null && !amount(held_usd))) return null;
  if (n.kind === 'provider_cap') {
    return amount(n.cap_usd) ? { ...base, kind: n.kind, name, used_usd, cap_usd: n.cap_usd, held_usd } : null;
  }
  if (n.kind === 'bot_cap') {
    const { unconfirmed_usd, limit_usd } = n;
    if (!amount(limit_usd) || !amount(unconfirmed_usd)) return null;
    return { ...base, kind: n.kind, name, used_usd, unconfirmed_usd, limit_usd, held_usd };
  }
  return null;
}

function parseLimit(v: unknown): Limit | null {
  const l = record(v);
  if (!l || !words(l.provider) || !words(l.name) || !words(l.currency) || !words(l.limit)) return null;
  if (l.problem !== undefined && !words(l.problem)) return null;
  return {
    provider: l.provider,
    name: bounded(l.name),
    currency: l.currency,
    limit: l.limit,
    ...(l.problem !== undefined && { problem: bounded(l.problem) }),
  };
}

export function parseLimits(v: unknown): Limit[] | null {
  if (!Array.isArray(v)) return null;
  const limits = v.map(parseLimit);
  return limits.some((l) => l === null) ? null : (limits as Limit[]);
}

/** The whole answer, or `null`: half an answer is not fewer notices. */
export function parseReport(v: unknown): Report | null {
  const r = record(v);
  if (!r || !Array.isArray(r.notices) || !Array.isArray(r.chat_gaps) || !Array.isArray(r.unread)) return null;
  const notices = r.notices.map(parseNotice);
  const limits = parseLimits(r.limits);
  if (notices.some((n) => n === null) || !limits) return null;
  if (!r.chat_gaps.every(words) || !r.unread.every((u) => u === 'chats' || u === 'caps' || u === 'reminders')) return null;
  return {
    notices: notices as Notice[],
    chat_gaps: r.chat_gaps.map(bounded),
    unread: r.unread as Report['unread'],
    limits,
  };
}

const counted = (n: number, unit: string) => `${n.toLocaleString('en-US')} ${unit}${n === 1 ? '' : 's'}`;

export function ageWords(seconds: number | null, old: boolean): string {
  if (seconds === null) return 'When it was checked is not known.';
  const age =
    seconds < 60
      ? 'less than a minute'
      : seconds < 3600
        ? counted(Math.floor(seconds / 60), 'minute')
        : seconds < 48 * 3600
          ? counted(Math.floor(seconds / 3600), 'hour')
          : counted(Math.floor(seconds / 86400), 'day');
  return old ? `Old answer, checked ${age} ago.` : `Checked ${age} ago.`;
}

/** Cents, or four places when cents would round part of the amount away. */
export function money(v: number): string {
  const cents = v * 100;
  return v.toFixed(Math.abs(cents - Math.round(cents)) < 1e-6 ? 2 : 4);
}

/** The adapter's label for what one key may still spend. */
const KEY_LIMIT = "left on this key's limit";

/** For a cap that is not used up, but has less left than a call may need. */
const nearWords = (used: number, cap: number, held: number) =>
  `${money(Math.max(0, cap - used))} of ${money(cap)} USD is left; the last call was held at ${money(held)}, so the next one may be refused.`;

const repliesWords = (n: { count: number; at_least: boolean }) =>
  `${n.at_least ? 'At least ' : ''}${n.count.toLocaleString('en-US')} chat ${n.count === 1 ? 'reply' : 'replies'} failed`;

/** A time in this device's own zone. */
const timeWords = (at: string) => new Date(at).toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' });

function reminderWords(n: Extract<Notice, { kind: 'reminder' }>): string {
  const late = n.late ? ' and is shown late' : '';
  const some = n.at_least ? 'At least ' : '';
  const before = n.earlier > 0 ? ` ${some}${counted(n.earlier, 'earlier reminder')} of it came before.` : '';
  const when = timeWords(n.due);
  if (n.happened === undefined) return `Reminder: “${n.title}” was due ${when}${late}.${before}`;
  const what = Object.hasOwn(HAPPENED_WORDS, n.happened) ? HAPPENED_WORDS[n.happened] : n.happened;
  if (n.times === undefined) return `Reminder: “${n.title}”: ${what} since ${when}; how often is not known.${before}`;
  const often = n.times > 1 ? `, ${counted(n.times, 'time')} since` : ' at';
  return `Reminder: “${n.title}”: ${what}${often} ${when}.${before}`;
}

export function noticeWords(n: Notice): string {
  switch (n.kind) {
    case 'reminder':
      return reminderWords(n);
    case 'chat_failures':
      return `${repliesWords(n)} since yesterday.`;
    case 'low_balance': {
      const age = ageWords(n.age_seconds, n.old);
      if (n.amounts.length > 1) {
        const each = n.amounts.map((a) => `${a.label} ${a.amount} ${n.currency}`).join(' and ');
        return `${n.name} balance is low: ${each}, each below your limit of ${n.limit}. ${age}`;
      }
      const [{ label, amount: left }] = n.amounts;
      const which = label === 'balance' ? '' : ` (${label})`;
      return `${n.name} balance is low${which}: ${left} ${n.currency}, your limit is ${n.limit}. ${age}`;
    }
    case 'provider_cap':
      return n.held_usd === null
        ? `${n.name} spending cap is reached: ${money(n.used_usd)} of ${money(n.cap_usd)} USD used or held.`
        : `${n.name}: ${nearWords(n.used_usd, n.cap_usd, n.held_usd)}`;
    case 'bot_cap':
      return n.held_usd === null
        ? `${n.name} has reached its monthly limit: ${money(n.used_usd)} of ${money(n.limit_usd)} USD used or held.`
        : `${n.name}: ${nearWords(n.used_usd, n.limit_usd, n.held_usd)}`;
  }
}

/** What a notice is about, to tell its buttons from those of the others. */
export function subjectWords(n: Notice): string {
  switch (n.kind) {
    case 'reminder':
      return `reminder “${n.title}”`;
    case 'chat_failures':
      return 'failed chat replies';
    case 'low_balance':
      return `${n.name} ${n.amounts[0].label === KEY_LIMIT ? 'key limit' : 'balance'} in ${n.currency}`;
    case 'provider_cap':
      return `${n.name} spending cap`;
    case 'bot_cap':
      return `${n.name} monthly limit`;
  }
}

/** What "Show" adds. */
export function detailWords(n: Notice): string[] {
  switch (n.kind) {
    case 'reminder':
      return ['It only reminds you: nothing was run.', 'Putting it away does not change the task.'];
    case 'chat_failures':
      return [`${repliesWords(n)} in the last 24 hours.`, 'The full list is under Benchmark · Eval, in Failure types.'];
    case 'low_balance':
      return ['This is the last answer TOOL got. Showing it sends nothing.', 'Balances are under Metrics & Usage.'];
    case 'provider_cap':
      return [
        'Money held for calls that are not confirmed counts too.',
        n.held_usd === null
          ? 'Paid calls to this provider are refused while the cap is used up. Budgets are under Metrics & Usage.'
          : 'A smaller call may still be made. Budgets are under Metrics & Usage.',
      ];
    case 'bot_cap': {
      const lines = n.unconfirmed_usd > 0 ? [`${money(n.unconfirmed_usd)} USD of that is not confirmed.`] : [];
      lines.push(
        n.held_usd === null
          ? 'Its paid calls are refused until next month, or until you raise the limit.'
          : 'A smaller call may still be made.',
      );
      return lines;
    }
  }
}

export const UNREAD_WORDS: Record<Report['unread'][number], string> = {
  chats: 'Could not read the timing records, so failed chat replies are not shown.',
  caps: 'Could not read a spending limit, so a reached cap may be missing.',
  reminders: 'Could not read the reminders, so some may be missing.',
};

/**
 * What is said when there is no notice. Nothing while something could not be
 * read, and less when some records are missing.
 */
export function nothingWords(r: Report): string {
  if (r.notices.length > 0 || r.unread.length > 0) return '';
  return r.chat_gaps.length > 0 ? 'No notices from what was recorded.' : 'No notices to show.';
}
