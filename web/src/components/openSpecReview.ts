// What the change screen says about council reviews (#86). The gateway decides
// whether a change can be applied; this only shows why and offers the step past.

export interface Review {
  review_id: string;
  status: string;
  submission_sha256: string;
  blocking_reasons?: string[];
  notes?: string[];
}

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
