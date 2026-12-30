export const MAX_QUOTE_CHARS = 2000;

export function normalizeQuoteText(raw: string): { text: string; truncated: boolean } {
  const normalized = raw
    .replace(/\r\n?/g, '\n')
    .trim()
    .replace(/\n{3,}/g, '\n\n');

  if (normalized.length <= MAX_QUOTE_CHARS) {
    return { text: normalized, truncated: false };
  }

  let cut = MAX_QUOTE_CHARS;
  const code = normalized.charCodeAt(cut - 1);
  if (code >= 0xd800 && code <= 0xdbff) {
    cut -= 1;
  }

  return { text: normalized.slice(0, cut), truncated: true };
}

export function formatQuotedBlock(text: string): string {
  return text
    .split('\n')
    .map((line) => (line.length === 0 ? '>' : `> ${line}`))
    .join('\n');
}

export function insertQuoteIntoDraft(
  existingDraft: string,
  rawQuote: string,
): { draft: string; truncated: boolean } | null {
  const { text, truncated } = normalizeQuoteText(rawQuote);
  if (!text) return null;

  const block = formatQuotedBlock(truncated ? `${text}…` : text);
  const draft = existingDraft.trim()
    ? `${existingDraft.trimEnd()}\n\n${block}\n\n`
    : `${block}\n\n`;

  return { draft, truncated };
}

export function selectedTextWithin(
  container: Element | null,
  selection: Selection | null,
): string | null {
  if (!container || !selection || selection.isCollapsed || selection.rangeCount === 0) {
    return null;
  }

  for (let i = 0; i < selection.rangeCount; i += 1) {
    const range = selection.getRangeAt(i);
    if (!container.contains(range.startContainer) || !container.contains(range.endContainer)) {
      return null;
    }
  }
  if (selection.anchorNode && !container.contains(selection.anchorNode)) {
    return null;
  }
  if (selection.focusNode && !container.contains(selection.focusNode)) {
    return null;
  }

  const text = selection.toString().trim();
  return text ? text : null;
}
