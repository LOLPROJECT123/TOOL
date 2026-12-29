// How the text of a waiting request is put on the screen.

// Characters that show nothing, or move what is around them.
const UNSEEN =
  /(\n|\t| +(?=\n|$)|[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\u00A0\u1680\u2000-\u200A\u202F\u205F\u2800\u3000\uFFF9-\uFFFC])/u;

/** The text in parts; `mark` stands for what would otherwise not be seen. */
export function shownParts(text: string) {
  return text.split(UNSEEN).flatMap((part, i) => {
    if (i % 2 === 0) return part ? [{ text: part, mark: false }] : [];
    if (part === '\n') return [{ text: '↵', mark: true }, { text: '\n', mark: false }];
    if (part === '\t') return [{ text: '⇥', mark: true }, { text: '\t', mark: false }];
    if (part.startsWith(' ')) return [{ text: '␠'.repeat(part.length), mark: true }];
    return [{ text: `⟨U+${part.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}⟩`, mark: true }];
  });
}

/** The gateway lists this many requests of any state, the newest ones. */
export const LISTED = 50;
