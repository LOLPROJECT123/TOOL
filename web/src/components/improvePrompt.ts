// What the two layouts of Improve prompt (#71) share: the word diff, and
// reading the gateway's answer.

export type Piece = { kind: 'same' | 'add' | 'del'; text: string };

/** Word-level diff (longest common subsequence). */
export function wordDiff(a: string, b: string): Piece[] {
  const A = a.split(/(\s+)/).filter((s) => s !== '');
  const B = b.split(/(\s+)/).filter((s) => s !== '');
  if (A.length * B.length > 4_000_000) {
    return [
      { kind: 'del', text: a },
      { kind: 'add', text: b },
    ];
  }
  const dp: number[][] = Array.from({ length: A.length + 1 }, () => new Array(B.length + 1).fill(0));
  for (let i = A.length - 1; i >= 0; i--) {
    for (let j = B.length - 1; j >= 0; j--) {
      dp[i][j] = A[i] === B[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }
  const out: Piece[] = [];
  const push = (kind: Piece['kind'], text: string) => {
    const last = out[out.length - 1];
    if (last && last.kind === kind) last.text += text;
    else out.push({ kind, text });
  };
  let i = 0;
  let j = 0;
  while (i < A.length && j < B.length) {
    if (A[i] === B[j]) {
      push('same', A[i]);
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      push('del', A[i++]);
    } else {
      push('add', B[j++]);
    }
  }
  while (i < A.length) push('del', A[i++]);
  while (j < B.length) push('add', B[j++]);
  return out;
}

export interface Improved {
  improved: string;
  model: string;
  contextUsed: boolean;
}

/** The body of a successful answer; `null` when it cannot be read. */
export function readImproved(body: unknown): Improved | 'unchanged' | null {
  const d = body as { changed?: unknown; improved?: unknown; model?: unknown; context_used?: unknown } | null;
  if (typeof d?.changed !== 'boolean') return null;
  if (!d.changed) return 'unchanged';
  // Nothing but space would empty the box if accepted.
  if (typeof d.improved !== 'string' || !d.improved.trim()) return null;
  const model = typeof d.model === 'string' ? d.model.trim() : '';
  return { improved: d.improved, model, contextUsed: !!d.context_used };
}
