/**
 * What the Context tab says went along with the owner's message to the newest
 * reply of a chat, from the `added_by_tool` field of that reply. The bytes are
 * measured by the gateway and the token figure is its estimate. A reply without
 * the field, or with one that is not as the gateway writes it, is "not
 * recorded", never nothing sent.
 */
interface Reply {
  session_id: string;
  seq: number;
  actor_kind: string;
  event_type: string;
  payload?: unknown;
}

const count = (x: unknown): x is number => typeof x === 'number' && Number.isInteger(x) && x >= 0;
const n = (x: number) => x.toLocaleString();

// The gateway's profile names, as the sizes they stand for.
const WINDOWS: Record<string, number> = { small_8k: 8192, small_16k: 16384, small_32k: 32768 };

/** The newest reply's event, or `undefined` when the chat shows none. */
export function newestReply<E extends Reply>(events: E[], sessionId: string): E | undefined {
  let newest: E | undefined;
  for (const e of events) {
    if (e.session_id !== sessionId || e.actor_kind !== 'assistant' || e.event_type !== 'message') continue;
    if (!newest || e.seq > newest.seq) newest = e;
  }
  return newest;
}

export function addedLines(payload: unknown): string[] {
  const value = (payload as { added_by_tool?: unknown } | null | undefined)?.added_by_tool;
  const unknown = ['What was sent along with your message: not recorded.'];
  if (typeof value !== 'object' || value === null) return unknown;
  const { profile_id: profile, preamble_bytes: preamble, system_bytes_total: bytes, system_tokens_est: tokens } =
    value as Record<string, unknown>;
  if (!count(bytes) || !count(tokens)) return unknown;
  const lines = [
    `Sent along with your message: ${n(bytes)} bytes (about ${n(tokens)} tokens, estimate): ` +
      'TOOL’s instructions, notes, skills and summaries.',
  ];
  if (typeof profile === 'string' && count(preamble) && preamble > 0) {
    const window = Object.hasOwn(WINDOWS, profile) ? ` (up to ${n(WINDOWS[profile])} tokens)` : '';
    lines.push(`Of that, ${n(preamble)} bytes are a short added instruction for a small context window${window}.`);
  }
  return lines;
}
