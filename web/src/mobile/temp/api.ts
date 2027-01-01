// One request, one reply. Nothing here writes anything on the device.

import { GatewayProblem, problemText, READ_MS, UNREACHABLE } from '../shell/reach';
import type { Level } from '../../components/privacyLevel';

export interface Turn {
  role: 'user' | 'assistant';
  content: string;
}

export interface Reply {
  text: string;
  cut: boolean;
  /** The model's own length limit ended the reply. */
  cut_off: boolean;
  provider: string;
  model: string;
  residency: string;
  input_tokens: number | null;
  output_tokens: number | null;
  tokens_reported: boolean;
  response_ms: number | null;
  cost_usd: number | null;
  cost_source: string;
  usage_recorded: boolean;
}

/** A figure the gateway reported. A negative one is not a figure. */
function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

function normalizeReply(data: Record<string, unknown>, text: string): Reply {
  return {
    text,
    cut: data.cut === true,
    cut_off: data.cut_off === true,
    provider: typeof data.provider === 'string' ? data.provider : 'unknown',
    model: typeof data.model === 'string' ? data.model : 'unknown',
    residency: typeof data.residency === 'string' ? data.residency : 'unknown',
    input_tokens: finiteNumber(data.input_tokens),
    output_tokens: finiteNumber(data.output_tokens),
    tokens_reported: data.tokens_reported === true,
    response_ms: finiteNumber(data.response_ms),
    cost_usd: finiteNumber(data.cost_usd),
    cost_source: typeof data.cost_source === 'string' ? data.cost_source : '',
    usage_recorded: data.usage_recorded === true,
  };
}

export interface Ask {
  provider: string;
  model_id: string;
  endpoint?: string;
  privacy_class: Level;
  messages: Turn[];
  allow_paid: boolean;
}

export type Answer = { reply: Reply } | { problem: string; sent: boolean; refused?: unknown };

/** The request for one reply. Only a model the owner picked may cost money. */
export function buildAsk(
  model: { provider: string; model_id: string; endpoint?: string },
  level: Ask['privacy_class'],
  turns: Turn[],
  text: string,
  picked: boolean,
): Ask {
  return {
    provider: model.provider,
    model_id: model.model_id,
    endpoint: model.endpoint,
    privacy_class: level,
    messages: [...turns.map(({ role, content }) => ({ role, content })), { role: 'user', content: text }],
    allow_paid: picked,
  };
}

/** Says that money may be spent when the words left for a provider. */
export function problemAfterSending(problem: string, sent: boolean, wasCloud: boolean): string {
  return sent && wasCloud ? `${problem} A paid provider may still count it.` : problem;
}

/** The Local Only lock. Anything but a plain "off" is locked; no record at all is an error. */
export function localOnlyLock(data: unknown): boolean {
  // A `GatewayProblem`, so that the screen shows these words.
  if (!data || typeof data !== 'object' || Array.isArray(data)) throw new GatewayProblem(200, 'Could not read the privacy level.');
  return (data as { enabled?: unknown }).enabled !== false;
}

export async function askTemporary(ask: Ask, signal: AbortSignal): Promise<Answer> {
  let res: Response;
  try {
    res = await fetch('/api/temp-chat/reply', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      cache: 'no-store',
      body: JSON.stringify(ask),
      signal,
    });
  } catch {
    // The request may have arrived before the connection broke.
    return { problem: UNREACHABLE, sent: true };
  }
  const data = await res.json().catch(() => null);
  if (res.ok && typeof data?.text === 'string') {
    return { reply: normalizeReply(data as Record<string, unknown>, data.text) };
  }
  // The connection broke while the gateway's answer was arriving.
  if (data === null && (res.ok || res.status === 422 || res.status === 502)) {
    return { problem: 'The reply was lost on the way.', sent: true };
  }
  const failed = { problem: problemText(res.status, data, 'No reply.'), sent: data?.sent === true };
  // `local_only` is the refusal of a paid or outside model: no level of the
  // owner's computers is a way on there.
  return data?.privacy_refused && data.type !== 'local_only' ? { ...failed, refused: data.privacy_refused } : failed;
}

/** Whether the words go out to the internet, as the gateway judges it. When unsure, yes. */
export async function askLeaves(provider: string, endpoint?: string): Promise<boolean> {
  try {
    const res = await fetch('/api/temp-chat/destination', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ provider, endpoint }),
      signal: AbortSignal.timeout(READ_MS),
    });
    const data = await res.json();
    return !res.ok || data?.leaves !== false;
  } catch {
    return true;
  }
}

/** What the gateway's look for this chat's words in its database found. */
export interface SavedTextReport {
  checked_tables: string[];
  unread_tables: string[];
  found: { table: string; rows: number }[];
  searched: number;
  not_searched: number;
}

const isCount = (value: unknown): value is number => typeof value === 'number' && Number.isInteger(value) && value >= 0;
const isNames = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((name) => typeof name === 'string' && name.trim() !== '');

export function parseSavedTextReport(raw: unknown): SavedTextReport | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const { checked_tables, unread_tables, found, searched, not_searched } = raw as Record<string, unknown>;
  if (!isNames(checked_tables) || !isNames(unread_tables) || !isCount(searched) || !isCount(not_searched)) return null;
  const hit = (entry: unknown) => {
    const { table, rows } = (entry ?? {}) as Record<string, unknown>;
    return typeof table === 'string' && table.trim() !== '' && isCount(rows) && rows > 0;
  };
  if (!Array.isArray(found) || !found.every(hit)) return null;
  return { checked_tables, unread_tables, found: found as SavedTextReport['found'], searched, not_searched };
}

const counted = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** The result in words. Nothing is said to be absent where nothing was looked at. */
export function savedTextLine(report: SavedTextReport): { text: string; isError: boolean } {
  const { checked_tables: checked, unread_tables: unread, found, searched, not_searched: leftOut } = report;
  if (searched === 0) {
    return { text: "Can't tell: this chat has no message of 16 characters or more to look for.", isError: false };
  }
  const limits = [
    leftOut > 0 ? `${counted(leftOut, 'message was', 'messages were')} not looked for (too short, or older than the newest ones).` : '',
    'Files and log lines were not looked at.',
  ];
  const line = (isError: boolean, ...said: string[]) => ({ text: [...said, ...limits].filter(Boolean).join(' '), isError });
  const unreadLine = unread.length ? `Can't tell about these tables, which could not be read: ${unread.join(', ')}.` : '';
  if (found.length) {
    const where = found.map((f) => `${f.table} (${counted(f.rows, 'row', 'rows')})`).join(', ');
    return line(true, `Words of this chat are in: ${where}. A saved chat with the same words shows here too.`, unreadLine);
  }
  if (!checked.length) return line(true, "Can't tell: no table of TOOL's database could be looked at.", unreadLine);
  return line(
    unread.length > 0,
    `The start of ${counted(searched, 'message', 'messages')} of this chat was not found in ${counted(checked.length, 'table', 'tables')} of TOOL's database.`,
    unreadLine,
    'The cost and an audit line of each reply are kept, without the text.',
  );
}

/** Asks the gateway to look for the start of each message in its database. It keeps nothing of the request. */
export async function checkSavedText(
  messages: string[],
  signal?: AbortSignal,
): Promise<{ report: SavedTextReport } | { problem: string }> {
  // Whole characters only: half of one cannot be read by the gateway.
  const starts = messages.map((m) => Array.from(m.trim()).slice(0, 64).join('')).filter(Boolean);
  let res: Response;
  try {
    res = await fetch('/api/temp-chat/saved-text', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      cache: 'no-store',
      body: JSON.stringify({ messages: starts }),
      signal,
    });
  } catch {
    return { problem: UNREACHABLE };
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) return { problem: problemText(res.status, data, 'Could not look for saved text.') };
  const report = parseSavedTextReport(data);
  return report ? { report } : { problem: 'Could not read the result of the check.' };
}
