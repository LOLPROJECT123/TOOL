import { isPickedModel } from './coreHelpers.ts';
import type { PickedModel } from './ModelPicker';

export const MODEL_NOT_CONFIRMED = 'Could not confirm the model, so nothing was sent.';

export type UseAnswer =
  | { picked: PickedModel }
  /** The gateway said no; `why` is empty when it gave no reason. */
  | { why: string }
  | { unconfirmed: true };

/**
 * Asks the gateway whether this model may be used. Only an answer that names
 * the model counts: a message sent without one would go to whichever model the
 * chat was made with.
 */
export async function askToUse(body: unknown, send: typeof fetch = fetch): Promise<UseAnswer> {
  let res: Response;
  try {
    res = await send('/api/model-picker/use', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
  } catch {
    return { unconfirmed: true };
  }
  const data: unknown = await res.json().catch(() => null);
  if (!res.ok) {
    const why = (data as { error?: unknown } | null)?.error;
    return { why: typeof why === 'string' ? why : '' };
  }
  return isPickedModel(data) ? { picked: data as PickedModel } : { unconfirmed: true };
}
