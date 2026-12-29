/** A reply the screen holds the only copy of. */
export interface UnsavedReply {
  n: number;
  chat: string | null;
  /** The run that wrote it, or the message it answers: it is kept once. */
  run?: string;
  text: string;
  why: string;
}

/** The first words of a question, to tell which reply is which. */
function firstWords(question: string): string {
  const whole = question.trim().replace(/\s+/g, ' ');
  const head = whole.split(' ').slice(0, 6).join(' ').slice(0, 60);
  return head === whole ? head : `${head}…`;
}

export function unsavedWhy(how: 'finished' | 'stopped' | 'unconfirmed', question?: unknown): string {
  const to = typeof question === 'string' && question.trim() ? ` to “${firstWords(question)}”` : '';
  if (how === 'unconfirmed') return `Could not confirm that the reply${to} was saved. Copy it now if you need it.`;
  return how === 'stopped'
    ? `The reply${to} was stopped, but what was written could not be saved. Copy it now if you need it.`
    : `The reply${to} could not be saved. Copy it now if you need it.`;
}

export function addUnsaved(list: UnsavedReply[], reply: UnsavedReply): UnsavedReply[] {
  const held = reply.run !== undefined && list.some((other) => other.chat === reply.chat && other.run === reply.run);
  return held ? list : [...list, reply];
}
