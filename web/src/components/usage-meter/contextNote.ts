import { createElement } from 'react';

/** The words in the strip itself, so that they take no row of their own. */
export function ContextNote({ text }: { text: string | null }) {
  return text ? createElement('span', { className: 'um-strip-muted um-context-note' }, text) : null;
}
