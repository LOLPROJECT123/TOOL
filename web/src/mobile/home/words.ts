// Decisions about the composer and the reply stream. Plain functions.

/** Words that were not taken go back before anything typed since, once. */
export const giveBack = (draft: string, words: string): string =>
  draft && draft !== words ? `${words}\n\n${draft}` : words;

/**
 * Removes words that were given back, once they turn out to be in the chat.
 * Only whole words go: "ok" is not cut out of "okay".
 */
export const takeBack = (draft: string, words: string): string => {
  if (!draft.startsWith(words)) return draft;
  const rest = draft.slice(words.length);
  return !rest || /^\s/.test(rest) || /\s$/.test(words) ? rest.trimStart() : draft;
};

/** True when a message from the owner newer than `after` holds these words. */
export const wasStored = (
  events: { seq: number; actor_kind: string; payload?: { text?: string } }[],
  words: string,
  after: number,
): boolean => events.some((e) => e.seq > after && e.actor_kind === 'user' && e.payload?.text?.trim() === words.trim());

export interface Frame {
  event: string;
  data: Record<string, unknown>;
}

/** Reads server-sent events from chunks of text, however they are cut. */
export function frameReader(onFrame: (frame: Frame) => void) {
  let buffer = '';
  let event = 'message';
  const line = (raw: string) => {
    const text = raw.replace(/\r$/, '');
    if (text === '') event = 'message';
    else if (text.startsWith('event:')) event = text.slice(6).trim();
    else if (text.startsWith('data:')) {
      const data = text.slice(5).trim();
      if (!data) return;
      try {
        const parsed: unknown = JSON.parse(data);
        if (parsed && typeof parsed === 'object') onFrame({ event, data: parsed as Record<string, unknown> });
      } catch {
        // A frame that is not JSON is ignored.
      }
    }
  };
  return (chunk: string) => {
    buffer += chunk;
    let at = buffer.indexOf('\n');
    while (at !== -1) {
      line(buffer.slice(0, at));
      buffer = buffer.slice(at + 1);
      at = buffer.indexOf('\n');
    }
  };
}
