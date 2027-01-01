// What "Try a decision" asks the gateway (#28), and what it makes of the answers.

export interface Decided {
  id: string;
  /** null: no decision. */
  value: string | null;
  p_null: number | null;
  abstain_reason: string | null;
  latency_ms: number | null;
  provider: string;
  model: string;
  /** null: the gateway gave none that can be read. */
  record: OwnRecord | null;
}

/** What the owner's marks of this model say about answers this sure. */
export interface OwnRecord {
  p_right: number | null;
  n: number;
  need: number;
  this_sure: boolean;
}

function record(v: unknown): OwnRecord | null {
  const r = v as Record<string, unknown> | null | undefined;
  if (typeof r?.n !== 'number' || typeof r.need !== 'number' || typeof r.this_sure !== 'boolean') return null;
  if (r.p_right !== null && typeof r.p_right !== 'number') return null;
  return { p_right: r.p_right, n: r.n, need: r.need, this_sure: r.this_sure };
}

/** The choices as typed: split at commas and line breaks. */
export const choices = (typed: string) =>
  typed
    .split(/[,\n]/)
    .map((c) => c.trim())
    .filter(Boolean);

const num = (v: unknown) => (typeof v === 'number' ? v : null);

function decided(body: unknown): Decided | null {
  const b = body as Record<string, unknown> | null;
  if (typeof b?.id !== 'string' || typeof b.model !== 'string' || typeof b.provider !== 'string') return null;
  if (b.value !== null && typeof b.value !== 'string') return null;
  return {
    id: b.id,
    value: b.value,
    p_null: num(b.p_null),
    abstain_reason: typeof b.abstain_reason === 'string' ? b.abstain_reason : null,
    latency_ms: num(b.latency_ms),
    provider: b.provider,
    model: b.model,
    record: record(b.record),
  };
}

const post = async (url: string, sent: unknown) => {
  const res = await fetch(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(sent) });
  const body = await res.json().catch(() => null);
  return { res, body };
};

const NO_ANSWER = 'No usable answer came back, so it is not known whether the model was asked.';

export async function askDecision(input: string, labels: string[]): Promise<{ decision: Decided } | { problem: string }> {
  try {
    const { res, body } = await post('/api/decide', { input, choice: { labels } });
    if (res.ok) {
      const decision = decided(body);
      return decision ? { decision } : { problem: NO_ANSWER };
    }
    if (typeof body?.error !== 'string') return { problem: NO_ANSWER };
    const unsent = body.sent === false && !/nothing was sent/i.test(body.error);
    return { problem: unsent ? `${body.error} Nothing was sent.` : body.error };
  } catch {
    return { problem: NO_ANSWER };
  }
}

export type Marked = 'marked' | 'unconfirmed' | { refused: string };

export async function sendMark(id: string, correct: boolean): Promise<Marked> {
  try {
    const { res, body } = await post(`/api/decide/${id}/label`, { correct });
    if (res.ok) return body?.id === id && body.label === (correct ? 'right' : 'wrong') ? 'marked' : 'unconfirmed';
    // Only a refusal of the request itself says for sure that nothing was stored.
    return res.status < 500 && typeof body?.error === 'string' ? { refused: body.error } : 'unconfirmed';
  } catch {
    return 'unconfirmed';
  }
}

/** Why there is no decision, in plain words. */
export const whyNone = (reason: string | null) =>
  reason === 'unsure'
    ? 'The model was not sure enough to choose.'
    : reason === 'model_said_null'
      ? 'The model said that none of the choices fits, or that it cannot tell.'
      : 'The model’s reply could not be used.';

/** The owner's own record, beside the model's claim. Never a measured certainty. */
export const recordText = (r: OwnRecord | null) =>
  r === null
    ? 'What your own marks say about this could not be read.'
    : r.p_right !== null
      ? `In your marks, answers this sure from this model were right about ${Math.round(r.p_right * 100)}% of the time (from ${r.n}).`
      : `Not enough marked answers${r.this_sure ? ' this sure' : ''} from this model yet to compare (have ${r.n}, need ${r.need}).`;

/** How sure the model says it is that its choice is right. */
export const sureness = (p_null: number | null) =>
  p_null === null ? 'How sure it says it is: not known.' : `It says it is ${Math.round((1 - p_null) * 100)}% sure (its own guess).`;
