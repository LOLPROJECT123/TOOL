// The money budget of a whole Eval arena run (#42): what the page says about it.
// The gateway decides; this only says beforehand what it would refuse.

/** The same bound as the gateway's (`benchmark/budget.rs`). */
export const MAX_BUDGET_USD = 100;

/** An amount for the page, rounded up and never to the nearest: a ceiling is
 *  never shown below what it is, and a tiny amount never as 0. */
export function money(usd: number): string {
  const places = usd < 0.01 && usd > 0 ? 6 : 4;
  let shown = usd.toFixed(places);
  // The margin keeps the noise of an addition (0.1 + 0.2) from adding a step.
  if (Number(shown) < usd * (1 - 1e-12)) shown = (Number(shown) + 10 ** -places).toFixed(places);
  return `$${shown}`;
}

/** Digits with at most one point: no comma, sign of money or exponent. */
const AMOUNT = /^-?(\d+(\.\d*)?|\.\d+)$/;

/** Why a paid run cannot start with what is typed, or null when it can. */
export function budgetProblem(typed: string): string | null {
  const text = typed.trim();
  if (!text) return 'Enter a budget to start';
  if (!AMOUNT.test(text)) return "This isn't an amount TOOL can read. Use a form like 2.50.";
  // What the button shows is then what is sent.
  if ((text.split('.')[1] ?? '').replace(/0+$/, '').length > 6) return 'Use at most 6 decimals, like 0.000001.';
  const usd = Number(text);
  if (usd <= 0) return 'The budget must be more than $0';
  if (usd > MAX_BUDGET_USD) return `The budget can be at most $${MAX_BUDGET_USD}`;
  return null;
}

/** The Start button, with the amount as it was understood. */
export function startLabel(typed: string): string {
  const usd = Number(typed.trim()).toLocaleString('en-US', {
    minimumFractionDigits: 2,
    maximumFractionDigits: 10,
    useGrouping: false,
  });
  return `Start run with at most $${usd}`;
}

/** A run's spending against its budget. A missing figure is never shown as 0. */
export function budgetLine(run: { budget_usd?: number | null; spent_usd?: number | null; budget_unknown?: boolean }): string {
  if (run.budget_unknown) return 'Budget: not known.';
  if (typeof run.budget_usd !== 'number') return 'No budget was set.';
  const spent = typeof run.spent_usd === 'number' ? money(run.spent_usd) : 'not known';
  return `Spent or reserved: ${spent} of the ${money(run.budget_usd)} budget.`;
}
