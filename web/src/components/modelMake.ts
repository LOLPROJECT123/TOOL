// Dense or mixture of experts (#117), in words. The gateway takes it from the
// model's own header or the engine's answer; nothing is worked out from a name.

export interface Make {
  kind: 'dense' | 'mixture' | 'not_known';
  total_params: number | null;
  /** The part that works on one word, an estimate. */
  active_params: number | null;
  experts: number | null;
  experts_used: number | null;
}

const NOT_KNOWN = 'Dense or mixture of experts: not known.';

function count(n: number): string {
  const short = (x: number) => String(Number(x.toFixed(1)));
  if (n >= 1e9) return `${short(n / 1e9)} billion`;
  if (n >= 1e6) return `${short(n / 1e6)} million`;
  return String(n);
}

/** Null where nothing is shown: another computer runs it, or it is not a model. */
export function makeWords(make: Make | null | undefined): string | null {
  if (!make) return null;
  const total = make.total_params ? `${count(make.total_params)} parameters` : 'total size not known';
  if (make.kind === 'dense') {
    return `Dense: ${total}. All of it has to fit into memory, and all of it works on each word.`;
  }
  if (make.kind !== 'mixture' || !make.experts) return NOT_KNOWN;
  const inAll = make.total_params ? `${total} in total` : total;
  const active = make.active_params
    ? `about ${count(make.active_params)} of them work on each word (estimated)`
    : 'active size not known';
  const used = make.experts_used;
  const fits = 'All of it has to fit into memory';
  const means = !used
    ? `${fits}.`
    : used < make.experts
      ? `${fits}, but only part of it works on each word, so it can answer faster than its size suggests (not always on this computer).`
      : `${fits}, and all of its experts work on each word.`;
  return `Mixture of experts: ${inAll}, ${active}, ${make.experts} experts. ${means}`;
}
