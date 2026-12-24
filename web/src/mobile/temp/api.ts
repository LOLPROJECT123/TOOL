// One request, one reply. Nothing here writes anything on the device.

import { problemText, READ_MS, UNREACHABLE } from '../shell/reach';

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

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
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
  privacy_class: 'local_only' | 'api_ok';
  messages: Turn[];
  allow_paid: boolean;
}

export type Answer = { reply: Reply } | { problem: string; sent: boolean };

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
  return { problem: problemText(res.status, data, 'No reply.'), sent: data?.sent === true };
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
