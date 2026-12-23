// One request, one reply. Nothing here writes anything on the device.

import { problemText, UNREACHABLE } from '../shell/reach';

export interface Turn {
  role: 'user' | 'assistant';
  content: string;
}

export interface Reply {
  text: string;
  cut: boolean;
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
  return { problem: problemText(res.status, data, 'No reply.'), sent: data?.sent === true };
}

const THIRD_PARTY = ['claude', 'gemini', 'openai', 'openrouter', 'opencode', 'deepseek', 'minimax', 'qwen', 'bedrock', 'azure_foundry', 'databricks', 'openai_compat'];
const NEARBY = /^(localhost|.+\.localhost|.+\.local|\[::1\]|127\..+|10\..+|192\.168\..+|172\.(1[6-9]|2\d|3[01])\..+|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\..+)$/;

/** Whether the words leave your computers. When unsure, yes. */
export function leavesHome(provider: string, endpoint?: string): boolean {
  if (THIRD_PARTY.includes(provider)) return true;
  if (!endpoint) return false;
  try {
    const host = new URL(endpoint).hostname;
    // A name made of digits and dots is an address; a longer name is not.
    return !NEARBY.test(host) || (/^(10|127|192\.168|172|100)\./.test(host) && !/^[\d.]+$/.test(host));
  } catch {
    return true;
  }
}
