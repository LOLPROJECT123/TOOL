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

export interface ZeroRowsLeak {
  table: string;
  count: number;
}

export interface ZeroRowsAudit {
  zero_rows_ok: boolean;
  checked_tables: string[];
  leaks: ZeroRowsLeak[];
}

export type ZeroRowsResult = { audit: ZeroRowsAudit } | { problem: string };

/** Strictly validates the gateway's zero-rows audit payload. */
export function parseZeroRowsAudit(raw: unknown): ZeroRowsAudit | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  if (typeof obj.zero_rows_ok !== 'boolean') return null;
  if (!Array.isArray(obj.checked_tables) || !obj.checked_tables.every((t) => typeof t === 'string' && t.trim() !== '')) {
    return null;
  }
  if (!Array.isArray(obj.leaks)) return null;
  const leaks: ZeroRowsLeak[] = [];
  for (const entry of obj.leaks) {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return null;
    const rec = entry as Record<string, unknown>;
    if (typeof rec.table !== 'string' || rec.table.trim() === '') return null;
    if (typeof rec.count !== 'number' || !Number.isInteger(rec.count) || rec.count < 1) return null;
    leaks.push({ table: rec.table, count: rec.count });
  }
  return {
    zero_rows_ok: obj.zero_rows_ok,
    checked_tables: [...obj.checked_tables],
    leaks,
  };
}

/** Asks the gateway to verify zero temporary-chat rows exist across allowlisted tables. */
export async function checkTempChatZeroRows(signal?: AbortSignal): Promise<ZeroRowsResult> {
  let res: Response;
  try {
    res = await fetch('/api/temp-chat/zero-rows', { cache: 'no-store', signal });
  } catch {
    return { problem: UNREACHABLE };
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    return { problem: problemText(res.status, data, 'Could not verify saved rows.') };
  }
  const audit = parseZeroRowsAudit(data);
  if (!audit) {
    return { problem: 'Could not read the zero-rows check result.' };
  }
  return { audit };
}
