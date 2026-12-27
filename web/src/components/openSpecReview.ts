// What the change screen says about council reviews (#86). The gateway decides
// whether a change can be applied; this only shows why and offers the step past.

export interface Review {
  review_id: string;
  status: string;
  submission_sha256: string;
  blocking_reasons?: string[];
  notes?: string[];
  votes?: Vote[];
  total_cost_usd?: number | null;
  cost_label?: string;
}

export interface Vote {
  lens?: string;
  provider?: string;
  model_id?: string;
  model_answered?: string | null;
  score?: number | null;
  cost_usd?: number | null;
  cost_label?: string;
  rationale?: string;
  reason?: string | null;
  critical_blockers?: string[];
}

const LENS: Record<string, string> = { security: 'Security', architecture: 'Architecture', verification: 'Verification' };

const text = (v: unknown) => (typeof v === 'string' && v ? v : 'not known');

/** A missing cost is "not known", never $0. */
function money(usd: unknown, label: unknown): string {
  if (typeof usd !== 'number' || !Number.isFinite(usd) || usd < 0) return 'not known';
  const amount = usd > 0 && usd < 0.0001 ? 'under $0.0001' : `$${usd.toFixed(usd === 0 ? 2 : 4)}`;
  return typeof label === 'string' && label ? `${amount} (${label})` : amount;
}

/** What one reviewer's part of the answer says. Its words are a model's. */
export function voteFacts(vote: Vote) {
  const score = typeof vote.score === 'number' ? `${vote.score} of 100` : 'not known';
  return {
    title: `${LENS[vote.lens ?? ''] ?? text(vote.lens)}: score ${score}`,
    facts: `Asked for ${text(vote.model_id)} (${text(vote.provider)}). Answered by: ${text(vote.model_answered)}. Cost: ${money(vote.cost_usd, vote.cost_label)}.`,
    reasons: [
      vote.reason ? `No usable verdict: ${vote.reason}` : '',
      vote.rationale ?? '',
      ...(vote.critical_blockers ?? []).map((b) => `Critical blocker: ${b}`),
    ].filter(Boolean),
  };
}

export const totalCost = (review: Review) => `Total cost: ${money(review.total_cost_usd, review.cost_label)}.`;

const SAID: Record<string, string> = {
  running: 'A council review of this text is still running.',
  approved: 'The council approved this text.',
  not_approved: 'The council review of this text did not approve it.',
  stopped: 'The council review of this text was stopped before it finished.',
};

const UNKNOWN = 'The council review of this text did not finish, so its result is unknown.';

/** `reviews` is the newest first. The one that counts is the newest of the text on screen. */
export function reviewOf(reviews: Review[], sha: string) {
  const counting = reviews.find((r) => r.submission_sha256 === sha) ?? null;
  return {
    shown: counting ?? reviews[0] ?? null,
    forEarlierText: !counting && reviews.length > 0,
    blocking: counting && counting.status !== 'approved' ? counting : null,
    // An approval stands next to an earlier "no" of the same text.
    refusedBefore:
      counting?.status === 'approved' && reviews.some((r) => r.submission_sha256 === sha && r.status === 'not_approved'),
  };
}

export function reviewSentence(review: Review, forEarlierText: boolean): string {
  const said = SAID[review.status] ?? UNKNOWN;
  return forEarlierText ? said.replace('of this text', 'of an earlier text').replace('approved this text', 'approved an earlier text') : said;
}

export function stopSentence(state: unknown): string {
  if (state === 'stopped') return 'The review was stopped.';
  if (state === 'finished') return 'The review had already finished.';
  if (state === 'not_here') return "The review isn't running here, so it could not be stopped from here.";
  return 'Asked the review to stop. Refresh to see where it got to.';
}
