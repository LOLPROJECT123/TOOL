// The send step of a bot's chat, a hand-off and a channel post: what the
// gateway's answer means for the words the owner typed.

export interface SendResult {
  /** The HTTP status; 0 when no answer arrived. */
  status: number;
  data: any;
  /** The gateway took the message. */
  sent: boolean;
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
    return failed(`Could not send: ${typeof data?.error === 'string' && data.error ? data.error : `HTTP ${status}`}`);
  }
  if (!data || typeof data !== 'object') return failed(UNCONFIRMED_NOTICE);
  return { status, data, sent: true, notice: '' };
}

/** Words that did not go, back in front of what was typed since. */
export function restoreWords(current: string, words: string): string {
  return current.trim() ? `${words} ${current}` : words;
}

/** A box is emptied of what was accepted, not of what was typed since. */
export function clearAcceptedInput(current: string, sentText: string): string {
  return current === sentText ? '' : current;
}
