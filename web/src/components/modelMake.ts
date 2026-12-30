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

export type MakeFilter = '' | 'dense' | 'mixture' | 'not_known';

export const MAKE_FILTER_OPTIONS: readonly { value: MakeFilter; label: string }[] = [
  { value: '', label: 'All architectures' },
  { value: 'dense', label: 'Dense' },
  { value: 'mixture', label: 'Mixture of experts' },
  { value: 'not_known', label: 'Not known' },
];

const NOT_KNOWN = 'Dense or mixture of experts: not known.';

function isValidMixture(make: Make): boolean {
  return make.kind === 'mixture' && typeof make.experts === 'number' && Number.isInteger(make.experts) && make.experts > 1;
}

/** Compact badge label for a model card header. Returns null where nothing is shown. */
export function makeBadge(make: Make | null | undefined): string | null {
  if (!make) return null;
  if (make.kind === 'dense') return 'Dense';
  if (isValidMixture(make)) {
    const used = make.experts_used;
    if (typeof used === 'number' && Number.isInteger(used) && used >= 1 && used < (make.experts as number)) {
      return `MoE · ${used}/${make.experts} experts`;
    }
    return `MoE · ${make.experts} experts`;
  }
  return 'Architecture: unknown';
}

export function matchesMakeFilter(make: Make | null | undefined, filter: MakeFilter): boolean {
  if (filter === '') return true;
  if (filter === 'dense') return make?.kind === 'dense';
  if (filter === 'mixture') return !!make && isValidMixture(make);
  return !make || (make.kind !== 'dense' && !isValidMixture(make));
}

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
  if (!isValidMixture(make)) return NOT_KNOWN;
  const inAll = make.total_params ? `${total} in total` : total;
  const active = make.active_params
    ? `about ${count(make.active_params)} of them work on each word (estimated)`
    : 'active size not known';
  const used = make.experts_used;
  const validUsed = typeof used === 'number' && Number.isInteger(used) && used >= 1;
  const fits = 'All of it has to fit into memory';
  const means = !validUsed
    ? `${fits}.`
    : used < (make.experts as number)
      ? `${fits}, but only part of it works on each word, so it can answer faster than its size suggests (not always on this computer).`
      : `${fits}, and all of its experts work on each word.`;
  return `Mixture of experts: ${inAll}, ${active}, ${make.experts} experts. ${means}`;
}
