// Whether the page may start on a paid model. Only where the owner has allowed
// paid models. The page hands in how to read and whether the owner has started.

export const ALLOW_PAID_FIRST =
  'There is no model on this computer yet. To use a paid model, set the privacy level to API Allowed (BYOK), then choose the model.';

/** The paid model the page may start with, once the owner's answers allow it. */
export function paidCandidate(found: {
  /** What `/api/model-picker/starting-model` answered. */
  start: { model?: unknown; changed_only?: boolean; local_models?: boolean };
  /** The hardware scan lists a model on this computer. */
  scanFoundLocal: boolean;
  /** True unless the gateway said the Local Only lock is off. */
  locked: boolean;
  providers?: { provider: string; configured: boolean }[];
}): { provider: string; model_id: string } | null {
  const { start, scanFoundLocal, locked, providers } = found;
  if (start.model || start.changed_only || start.local_models !== false || scanFoundLocal || locked) return null;
  const has = (name: string) => providers?.some((p) => p.provider === name && p.configured);
  if (has('gemini')) return { provider: 'gemini', model_id: 'gemini-3.5-flash-lite' };
  if (has('openrouter')) return { provider: 'openrouter', model_id: 'openai/gpt-4.1-mini' };
  return null;
}

// Only a clear `true` allows. Unreadable is `null`, so it does not.
const allows = (answer: unknown) => (answer as { allow_paid?: unknown } | null)?.allow_paid === true;

/**
 * What to do next about a paid model.
 *
 * `first` is the picker's answer to whether paid models are allowed. `lock`
 * and `again` are absent until the page was told to `look`: a second read of
 * the Local Only lock and of the picker's answer. The later answer counts.
 */
export function paidStep(
  answers: { first: unknown; lock?: unknown; again?: unknown },
  ownerChose: boolean,
): 'look' | 'select' | 'say' | 'keep' {
  if (ownerChose) return 'keep';
  if (!allows(answers.first)) return 'say';
  if (answers.lock === undefined) return 'look';
  if ((answers.lock as { enabled?: unknown } | null)?.enabled !== false) return 'keep';
  return allows(answers.again) ? 'select' : 'say';
}

type Paid = NonNullable<ReturnType<typeof paidCandidate>>;

/**
 * The whole question, in order: may a paid model be named, may paid models be
 * used, and after that the picker's answer again and, last, the lock. `chose`
 * is asked after every read: once the owner has started, nothing is selected
 * and nothing is said.
 */
export async function decidePaid(
  found: Parameters<typeof paidCandidate>[0],
  read: (url: string, init?: RequestInit) => Promise<unknown>,
  chose: () => boolean,
): Promise<{ step: 'select'; paid: Paid } | { step: 'say' | 'keep' }> {
  const paid = paidCandidate(found);
  if (!paid || chose()) return { step: 'keep' };
  // The picker's list says whether paid models are allowed. It only reads.
  const allowed = () =>
    read('/api/model-picker', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' });
  const first = await allowed();
  let step = paidStep({ first }, chose());
  if (step === 'look') {
    // The lock or the owner's switch may have changed since.
    const again = await allowed();
    const lock = await read('/api/settings/local-only');
    step = paidStep({ first, lock, again }, chose());
  }
  if (step === 'select') return { step, paid };
  return { step: step === 'say' ? 'say' : 'keep' };
}
