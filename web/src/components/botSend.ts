// The send step of a bot's chat, a hand-off and a channel post: what the
// gateway's answer means for the words the owner typed.

export interface SendResult {
  /** The HTTP status; 0 when no answer arrived. */
  status: number;
  data: any;
  /** The gateway took the message. */
  sent: boolean;
  /** The gateway's reason, when it gave one. */
  reason?: string;
  /** What to tell the owner when it did not, or when that is not known. */
  notice: string;
}

export const HELD_BACK_NOTICE = 'Message was held back and not sent.';
export const UNCONFIRMED_NOTICE =
  'Could not confirm that your message was sent. Look at the messages before you send it again.';

export async function postMessage(url: string, body: unknown, headers: Record<string, string> = {}): Promise<SendResult> {
  let status = 0;
  let data: any = null;
  try {
    const res = await fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...headers },
      body: JSON.stringify(body),
    });
    status = res.status;
    data = await res.json().catch(() => null);
  } catch {
    // Lost on the way: it may or may not have arrived.
  }
  const failed = (notice: string) => ({ status, data, sent: false, notice });
  if (data?.held_back === true) {
    const said = typeof data.notice === 'string' ? data.notice.trim() : '';
    return failed(said || HELD_BACK_NOTICE);
  }
  if (status >= 400) {
    const reason = typeof data?.error === 'string' && data.error ? data.error : `HTTP ${status}`;
    return { ...failed(`Could not send: ${reason}`), reason };
  }
  if (!data || typeof data !== 'object') return failed(UNCONFIRMED_NOTICE);
  return { status, data, sent: true, notice: '' };
}

/**
 * The gateway stores a message before the bot runs, so an error or a lost
 * answer can leave it in the chat. True when the list at `url` has a matching
 * line that is not in `known`, the ids read before the send. False when that
 * cannot be told.
 */
export async function arrived(url: string, known: Set<string> | null, matches: (line: any) => boolean): Promise<boolean> {
  if (!known) return false;
  try {
    const res = await fetch(url);
    const list = res.ok ? (await res.json()).messages : null;
    return Array.isArray(list) && list.some((line) => !known.has(line.id) && matches(line));
  } catch {
    return false;
  }
}

/** What to say of a channel post that not every bot replied to; '' if all did. */
export function silentBots(errors: unknown): string {
  if (!Array.isArray(errors) || errors.length === 0) return '';
  // A bot's id is its handle, with six characters added to one the owner made.
  const said = errors.map((e) => `@${String(e?.bot ?? '').replace(/-[0-9a-f]{6}$/, '')}: ${String(e?.error ?? '')}`);
  return `Your post is in the channel, but not every bot replied. ${said.join(' ')}`;
}

/** Words that did not go, back in front of what was typed since. */
export function restoreWords(current: string, words: string): string {
  return current.trim() ? `${words} ${current}` : words;
}

/** A box is emptied of what was accepted, not of what was typed since. */
export function clearAcceptedInput(current: string, sentText: string): string {
  return current === sentText ? '' : current;
}
