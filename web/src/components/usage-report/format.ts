// What GET /api/usage-report answers, and the words for it. A figure that is
// not known is said to be not known, never shown as 0.

export interface Actor {
  kind: 'you' | 'bot' | 'agent' | 'phone' | 'other';
  name: string | null;
  calls: number;
  settled_usd: number | null;
  unconfirmed_calls: number;
  unconfirmed_usd_max: number | null;
  not_readable: number;
}

export interface ChatUse {
  kind: 'chat' | 'temporary' | 'other';
  title: string | null;
  calls: number;
  not_reported_calls: number;
  input_tokens: number | null;
  cached_tokens: number | null;
  not_readable: number;
}

export interface Section<T> {
  rows: T[];
  groups_left_out: number;
  older_rows_left_out: boolean;
}

export interface UsageReport {
  days: number;
  by_actor: Section<Actor>;
  by_chat: Section<ChatUse>;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;
const isCount = (v: unknown) => typeof v === 'number' && Number.isFinite(v) && v >= 0;
const isAmount = (v: unknown) => v === null || isCount(v);
const isText = (v: unknown) => v === null || typeof v === 'string';

function section(v: unknown, row: (r: Record<string, unknown>) => boolean): boolean {
  return (
    isObject(v) &&
    Array.isArray(v.rows) &&
    v.rows.every((r) => isObject(r) && row(r)) &&
    isCount(v.groups_left_out) &&
    typeof v.older_rows_left_out === 'boolean'
  );
}

/** The answer, or `null` when it is not one this page can read. */
export function parseReport(raw: unknown): UsageReport | null {
  if (!isObject(raw) || !isCount(raw.days)) return null;
  const actors = section(
    raw.by_actor,
    (r) =>
      ['you', 'bot', 'agent', 'phone', 'other'].includes(r.kind as string) &&
      isText(r.name) &&
      isCount(r.calls) &&
      isAmount(r.settled_usd) &&
      isCount(r.unconfirmed_calls) &&
      isAmount(r.unconfirmed_usd_max) &&
      isCount(r.not_readable),
  );
  const chats = section(
    raw.by_chat,
    (r) =>
      ['chat', 'temporary', 'other'].includes(r.kind as string) &&
      isText(r.title) &&
      isCount(r.calls) &&
      isCount(r.not_reported_calls) &&
      isAmount(r.input_tokens) &&
      isAmount(r.cached_tokens) &&
      isCount(r.not_readable),
  );
  return actors && chats ? (raw as unknown as UsageReport) : null;
}

const calls = (n: number) => `${n.toLocaleString('en-US')} ${n === 1 ? 'call' : 'calls'}`;

export function actorName(a: Actor): string {
  if (a.kind === 'you') return 'You';
  const name = a.name || '(no name)';
  if (a.kind === 'bot') return `Bot ${name}`;
  if (a.kind === 'agent') return `Agent ${name}`;
  if (a.kind === 'phone') return `Phone ${name}`;
  return name;
}

export function chatName(c: ChatUse): string {
  if (c.kind === 'temporary') return 'Temporary chats';
  if (c.kind === 'other') return 'Other calls';
  return c.title || 'Chat with no title';
}

export function dollars(v: number): string {
  return v > 0 && v < 0.0001 ? 'under $0.0001' : `$${v.toFixed(4)}`;
}

/** An upper bound is rounded up, so it stays one. */
function boundDollars(v: number): string {
  // The margin absorbs rounding in binary fractions.
  return dollars(Math.ceil(v * 1e4 - 1e-7) / 1e4);
}

export function settledText(a: Actor): string {
  return a.settled_usd === null ? 'not readable' : dollars(a.settled_usd);
}

export function actorNotes(a: Actor): string[] {
  // Such an amount is in neither sum.
  return a.not_readable > 0 ? [`${calls(a.not_readable)} had an amount that is not readable.`] : [];
}

export function unconfirmedText(a: Actor): string {
  if (a.unconfirmed_calls === 0) return 'none';
  const most = a.unconfirmed_usd_max === null ? 'amount not known' : `at most ${boundDollars(a.unconfirmed_usd_max)}`;
  return `${calls(a.unconfirmed_calls)}, ${most}`;
}

export function reusedText(c: ChatUse): string {
  if (c.input_tokens === null || c.cached_tokens === null) return 'not known';
  const share = c.input_tokens > 0 ? ` (${shareText(c.cached_tokens, c.input_tokens)})` : '';
  return `${c.cached_tokens.toLocaleString('en-US')}${share}`;
}

/** A share that rounds to all or nothing, but is neither, is not said to be. */
function shareText(part: number, whole: number): string {
  const percent = Math.round((part / whole) * 100);
  if (percent === 100 && part < whole) return 'over 99%';
  if (percent === 0 && part > 0) return 'under 1%';
  return `${percent}%`;
}

export function inputText(c: ChatUse): string {
  return c.input_tokens === null ? 'not known' : c.input_tokens.toLocaleString('en-US');
}

/** What the two token figures of a line leave out, if anything. */
export function chatNotes(c: ChatUse): string[] {
  const notes: string[] = [];
  if (c.not_reported_calls > 0) notes.push(`${calls(c.not_reported_calls)} did not report cache use.`);
  if (c.not_readable > 0) notes.push(`${calls(c.not_readable)} had token counts that are not readable.`);
  return notes;
}

export function leftOutNotes(s: Section<unknown>): string[] {
  const notes: string[] = [];
  if (s.older_rows_left_out) {
    notes.push('Only the newest records are read, so older calls of this period may not be counted.');
  }
  if (s.groups_left_out > 0) {
    notes.push(`${s.groups_left_out.toLocaleString('en-US')} more ${s.groups_left_out === 1 ? 'line is' : 'lines are'} not shown.`);
  }
  return notes;
}
