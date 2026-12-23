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
  input_tokens: number;
  output_tokens: number;
  tokens_reported: boolean;
  response_ms: number;
  cost_usd: number;
  cost_source: string;
  usage_recorded: boolean;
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
  if (res.ok && typeof data?.text === 'string') return { reply: data as Reply };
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
