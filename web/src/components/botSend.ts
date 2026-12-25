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
 * line that is not in `known`, the ids read before the send. Null when that
 * cannot be told: the earlier lines are unknown, the read fails, or the list is
 * so long that the gateway may have left the new line out.
 */
export async function arrived(
  url: string,
  known: Set<string> | null,
  matches: (line: any) => boolean,
): Promise<boolean | null> {
  if (!known) return null;
  try {
    const res = await fetch(url);
    const list = res.ok ? (await res.json()).messages : null;
    if (!Array.isArray(list)) return null;
    if (list.some((line) => !known.has(line.id) && matches(line))) return true;
    // The gateway lists the oldest 200 lines at most.
    return list.length >= 200 ? null : false;
  } catch {
    return null;
  }
}

/** Answers the gateway gives before anything is stored. Not 422: a provider can refuse after. */
const STORES_NOTHING = [400, 401, 403, 404, 413, 415];

/** The notice for words that are given back. `there`: what `arrived` said. */
export function notTaken(result: SendResult, there: boolean | null): string {
  if (there === false || result.data?.held_back === true || STORES_NOTHING.includes(result.status)) {
    return result.notice;
  }
  const said =
    'Could not confirm that your message was sent. It may be in the chat without being shown here. A paid model may still bill it.';
  return result.reason ? `${said} The gateway said: ${result.reason}` : said;
}

/** Said of a paid reply that the page did not get. */
export const MAY_STILL_WORK = 'may have replied or may still be working. A paid model may still bill it.';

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
