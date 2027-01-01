// A waiting change to a note in use (#35): what the gateway says about that
// note, and the words that differ between its text and the new one.

export interface ChangeTarget {
  title: string;
  content: string;
  tier: 'personal' | 'accepted';
  /** Still in use with the text the change was made for. */
  unchanged: boolean;
}

export const CHANGED_SINCE =
  'The note this would change has changed or is no longer in use, so it can’t be approved.';

export interface Part {
  text: string;
  changed: boolean;
}

// Words and the spaces between them, so that joining them gives the text back.
const pieces = (text: string) => text.split(/(\s+)/).filter(Boolean);

/** Both texts in pieces; a piece is `changed` when the other text has no match
 *  for it in the same order. */
export function diffWords(before: string, after: string): { before: Part[]; after: Part[] } {
  const a = pieces(before);
  const b = pieces(after);
  // common[i][j]: pieces shared by a from i on and b from j on.
  const common = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      common[i][j] = a[i] === b[j] ? common[i + 1][j + 1] + 1 : Math.max(common[i + 1][j], common[i][j + 1]);
    }
  }
  const out = { before: [] as Part[], after: [] as Part[] };
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    if (i < a.length && j < b.length && a[i] === b[j]) {
      out.before.push({ text: a[i++], changed: false });
      out.after.push({ text: b[j++], changed: false });
    } else if (j >= b.length || (i < a.length && common[i + 1][j] >= common[i][j + 1])) {
      out.before.push({ text: a[i++], changed: true });
    } else {
      out.after.push({ text: b[j++], changed: true });
    }
  }
  return out;
}
