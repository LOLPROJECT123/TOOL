/** What "Ask about this" takes: what is marked inside the reply above `button`, else the whole reply. */
export function passageFrom(button: Element, reply: string, selection: Selection | null): string {
  const shown = button.closest('.msg')?.querySelector('.msg-bubble');
  if (!shown || !selection || selection.isCollapsed) return reply;
  if (shown.contains(selection.anchorNode) && shown.contains(selection.focusNode)) return selection.toString() || reply;
  // A marking that runs past the reply is cut at its edge.
  const range = selection.getRangeAt(0);
  if (!range.intersectsNode(shown)) return reply;
  const cut = range.cloneRange();
  if (!shown.contains(cut.startContainer)) cut.setStart(shown, 0);
  if (!shown.contains(cut.endContainer)) cut.setEnd(shown, shown.childNodes.length);
  // Read as a marking: a range alone joins paragraphs and list items without a break.
  selection.removeAllRanges();
  selection.addRange(cut);
  const read = selection.toString();
  selection.removeAllRanges();
  selection.addRange(range);
  return read.trim() ? read : reply;
}
