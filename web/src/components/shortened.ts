/**
 * The words under a reply whose request was cut down before it was sent, from
 * the `shortened` field of the reply. The window the cut is made for is the one
 * TOOL counts with: named by the request, reported by the engine or assumed. So
 * nothing is said about the model's own. A value that is not as the gateway
 * writes it says nothing.
 */
export function shortenedMarks(payload: unknown): string[] {
  const value = (payload as { shortened?: unknown } | null | undefined)?.shortened;
  if (typeof value !== 'object' || value === null) return [];
  const { messages, current_message_long: long } = value as Record<string, unknown>;
  if (typeof messages !== 'number' || !Number.isInteger(messages) || messages < 0 || typeof long !== 'boolean') return [];
  const marks: string[] = [];
  if (messages > 0) {
    const what = messages === 1 ? 'message or tool result' : 'messages or tool results';
    marks.push(`Sent shortened, to fit the window TOOL counts with: ${messages} earlier ${what}`);
  }
  if (long) marks.push('Your message is over the size TOOL shortens at; it was sent whole.');
  return marks;
}
