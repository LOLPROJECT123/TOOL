/** Words and sums for the card that repeats the strategist step. */

export interface RunModel {
  provider: string;
  model_id: string;
  hosted?: boolean;
  name: string;
  paid: boolean;
}

export interface RunStep {
  trial_id: string;
  strategist_model: string;
  status: string;
  score: number | null;
  score_source: string;
  tokens_used: number | null;
  cost_usd: number | null;
  cost_confirmed: boolean;
  answer: string | null;
}

export interface RunInfo {
  run_id: string;
  session_id: string;
  state: 'running' | 'ended' | 'stopped' | 'interrupted';
  why: string;
  result: string | null;
  used_stronger: boolean;
  stronger_model: string | null;
  /** An earlier step of this run that scored above the last one. */
  higher?: { trial_id: string; score: number; last_score: number; measured: boolean };
}

export interface SessionLeft {
  max_trials: number;
  max_total_tokens: number;
  max_total_cost_usd: number;
  used_trials: number;
  used_tokens: number;
  used_cost_usd: number;
  halted: string | null;
}

export interface RunView {
  run: RunInfo | null;
  steps: RunStep[];
  session: SessionLeft | null;
  limits: { max_usd: number; max_steps: number } | null;
}

/** The names the app uses for these levels elsewhere. */
export const LEVELS = [
  ['local_only', 'Local Only'],
  ['fleet', 'Fleet only'],
  ['self_hosted', 'Self-hosted only'],
  ['api_ok', 'API allowed'],
] as const;

export const levelName = (level: string) => LEVELS.find(([id]) => id === level)?.[1] ?? level;

export const START_UNCONFIRMED = 'Could not confirm that the run started. Check before starting again.';
export const VIEW_UNCONFIRMED = 'Could not confirm the state of the run. It may still be going.';
export const UNREACHABLE = 'TOOL could not be reached, so nothing was started.';
export const MODELS_FAILED = 'Could not read the list of models.';

export const modelKey = (m: RunModel) => `${m.provider}\n${m.model_id}\n${m.hosted ? 'hosted' : ''}`;

/** One line before Start: what can cost money, and the most it can cost. */
export function costLine(
  model: RunModel | undefined,
  stronger: RunModel | undefined,
  maxUsd: number,
  limit: number | undefined,
): string {
  if (!model) return 'Choose a model to see what the run can cost.';
  const most = limit === undefined ? maxUsd : Math.min(maxUsd, limit);
  const parts: string[] = [];
  if (model.paid) parts.push(`every step with ${model.name}`);
  if (stronger?.paid) parts.push(`one question to ${stronger.name}`);
  if (parts.length === 0) return 'No paid model is chosen, so this run is not billed by a provider.';
  return `Can cost money: ${parts.join(' and ')}. At most $${most.toFixed(2)} under the limits.`;
}

/** What a session has left, never more than the gateway's own limits allow. */
export function leftOf(s: SessionLeft, limits: RunView['limits']) {
  const maxSteps = Math.min(s.max_trials, limits?.max_steps ?? s.max_trials);
  const maxMoney = Math.min(s.max_total_cost_usd, limits?.max_usd ?? s.max_total_cost_usd);
  const steps = Math.max(0, maxSteps - s.used_trials);
  const money = Math.max(0, maxMoney - s.used_cost_usd);
  const usedUp = steps === 0 || (maxMoney > 0 && money === 0) || s.used_tokens >= s.max_total_tokens;
  return { steps, maxSteps, money, maxMoney, usedUp };
}

export function leftLine(s: SessionLeft, limits: RunView['limits']): string {
  const { steps, maxSteps, money, maxMoney } = leftOf(s, limits);
  return `Going on keeps the last run's limits: ${steps} of ${maxSteps} steps and $${money.toFixed(2)} of $${maxMoney.toFixed(2)} left.`;
}

const usd = (v: number) => `$${v.toFixed(4)}`;

export function stepTokens(s: RunStep): string {
  return s.tokens_used === null ? 'tokens unknown' : `${s.tokens_used} tokens`;
}

export function stepCost(s: RunStep): string {
  if (s.cost_usd === null) return 'cost unknown';
  if (s.cost_confirmed) return usd(s.cost_usd);
  return s.status === 'in_flight' ? `${usd(s.cost_usd)} reserved` : `${usd(s.cost_usd)} reserved, may have been billed`;
}

/** Whose score it is: a model's own claim is never shown as a check. */
export function scoreLine(s: RunStep): string {
  if (s.score_source === 'sandbox_passed') return 'The tests passed.';
  if (s.score_source === 'sandbox_failed') return 'The tests failed.';
  if (s.score === null) return 'No score.';
  return `Score ${s.score.toFixed(2)}, the model's own estimate.`;
}

/** Totals say "at least" when a part is unknown, and never make one up. */
export function totals(steps: RunStep[]): string {
  const sum = (values: (number | null)[], unsure: boolean, show: (v: number) => string, unknown: string) => {
    const known = values.filter((v): v is number => v !== null);
    const total = known.reduce((a, b) => a + b, 0);
    if (!unsure && known.length === values.length) return show(total);
    return total > 0 ? `at least ${show(total)}` : unknown;
  };
  const tokens = sum(steps.map((s) => s.tokens_used), false, (v) => `${v} tokens`, 'tokens unknown');
  const cost = sum(steps.map((s) => s.cost_usd), steps.some((s) => !s.cost_confirmed), usd, 'cost unknown');
  return `${tokens} · ${cost}`;
}

/**
 * What to say when an earlier step scored above the last answer, and that
 * step's answer. `steps` are oldest first, numbered as the list shows them.
 * `null`: there is nothing to say, or no answer to show.
 */
export function higherStep(run: RunInfo, steps: RunStep[]): { text: string; id: string; answer: string } | null {
  const h = run.higher;
  if (!h) return null;
  const at = steps.findIndex((s) => s.trial_id === h.trial_id);
  const answer = steps[at]?.answer;
  if (typeof answer !== 'string') return null;
  let shown = [h.score.toFixed(2), h.last_score.toFixed(2)];
  // Two scores that differ are never shown as the same number.
  if (shown[0] === shown[1]) shown = [String(h.score), String(h.last_score)];
  const whose = h.measured ? 'were measured by tests' : "are the model's own estimates";
  return {
    text: `Step ${at + 1} scored higher (${shown[0]}) than this last answer (${shown[1]}). Both scores ${whose}.`,
    id: h.trial_id,
    answer,
  };
}

export function stateLabel(state: RunInfo['state']): string {
  return { running: 'Running', ended: 'Ended', stopped: 'Stopped', interrupted: 'Interrupted' }[state];
}
