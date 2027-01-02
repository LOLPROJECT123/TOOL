import { diffWords, type Part } from './noteDiff';

const side = { flex: '1 1 200px', minWidth: 0 } as const;
const body = { whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' } as const;

const marked = (parts: Part[], Mark: 'del' | 'ins') =>
  parts.map((p, i) => (p.changed ? <Mark key={i}>{p.text}</Mark> : p.text));

interface Text {
  title: string;
  content: string;
}

/** The note as it is beside what approving would make of it. `next` is null
 *  for a removal. A title is shown with the text when the change alters it. */
export function noteChange(now: Text, next: Text | null) {
  const titled = next !== null && next.title !== now.title;
  const words = (t: Text) => (titled && t.title ? `${t.title}\n${t.content}` : t.content);
  const before = words(now);
  const parts = next === null ? null : diffWords(before, words(next));
  return (
    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, margin: '4px 0' }}>
      <div style={side}>
        <strong>Now</strong>
        <div style={body}>{parts ? marked(parts.before, 'del') : before}</div>
      </div>
      <div style={side}>
        <strong>If approved</strong>
        <div style={body}>
          {parts ? marked(parts.after, 'ins') : 'Removed: the AI is no longer given this note.'}
        </div>
      </div>
    </div>
  );
}
