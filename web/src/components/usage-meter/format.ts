import type {
  BalanceEntry,
  BalancePayload,
  Kind,
  MeterValue,
  MoneyPeriod,
  UsageHistoryResponse,
  UsageHistoryRow,
  UsageMeterContext,
  UsageMeterResponse,
} from './types.ts';

export const KIND_LABEL: Record<Kind, string> = {
  exact: 'Exact',
  estimated: 'Estimated',
  unknown: 'Unknown',
};

export const UNKNOWN_NOT_CONNECTED = 'Unknown — not connected';
export const FORBIDDEN_MESSAGE = 'This device may not do this.';
export const UNAVAILABLE_MESSAGE = 'Usage meter is not available on this gateway yet.';
export const UNREACHABLE_MESSAGE = "Can't reach Harness.";
export const SIGNED_OUT_MESSAGE = 'Not signed in.';

export function isKnown(value: MeterValue | null | undefined): value is MeterValue & { value: number } {
  return Boolean(
    value &&
      value.kind !== 'unknown' &&
      typeof value.value === 'number' &&
      Number.isFinite(value.value),
  );
}

export function unknownValue(unit: string): MeterValue {
  return { kind: 'unknown', unit };
}

export interface EffectiveContext extends UsageMeterContext {
  staleForSelectedModel: boolean;
  previousModel?: string;
}

/**
 * If the backend returned context for the last request's model and the owner
 * has since switched to a different model in the composer, mark context as
 * unknown for the newly selected model so stale numbers are never shown as live.
 */
export function effectiveContext(
  context: UsageMeterContext,
  selectedModel?: string,
  selectedProvider?: string,
): EffectiveContext {
  const pickedModel = selectedModel?.trim();
  if (!context.model_is_last_request || !pickedModel) {
    return { ...context, staleForSelectedModel: false };
  }
  const sameModel = pickedModel.toLowerCase() === context.model.trim().toLowerCase();
  const pickedProvider = selectedProvider?.trim();
  const sameProvider =
    !pickedProvider ||
    !context.provider.trim() ||
    pickedProvider.toLowerCase() === context.provider.trim().toLowerCase();

  if (sameModel && sameProvider) {
    return { ...context, staleForSelectedModel: false };
  }

  return {
    provider: pickedProvider || context.provider,
    model: pickedModel,
    model_is_last_request: false,
    used: unknownValue('tokens'),
    total: unknownValue('tokens'),
    percent: unknownValue('percent'),
    staleForSelectedModel: true,
    previousModel: context.model,
  };
}

export function formatTokenCount(n: number): string {
  return Math.round(n).toLocaleString('en-US');
}

export function formatTokens(value: MeterValue | null | undefined): string {
  if (!isKnown(value)) return 'Unknown';
  const prefix = value.at_least ? '≥ ' : '';
  return `${prefix}${formatTokenCount(value.value)}`;
}

export function remainingTokensValue(
  used: MeterValue | null | undefined,
  total: MeterValue | null | undefined,
): { text: string; kind: Kind } {
  if (!isKnown(used) || !isKnown(total)) {
    return { text: 'Unknown', kind: 'unknown' };
  }
  const remaining = Math.max(0, total.value - used.value);
  const kind: Kind = used.kind === 'exact' && total.kind === 'exact' ? 'exact' : 'estimated';
  return { text: formatTokenCount(remaining), kind };
}

export function formatPercent(value: MeterValue | null | undefined): string {
  if (!isKnown(value)) return 'Unknown';
  const rounded = value.value < 10 && value.value > 0 ? value.value.toFixed(1) : String(Math.round(value.value));
  const prefix = value.at_least ? '≥ ' : '';
  return `${prefix}${rounded}%`;
}

export function ringPercent(value: MeterValue | null | undefined): number | null {
  if (!isKnown(value)) return null;
  return Math.max(0, Math.min(100, value.value));
}

export function formatSpeed(value: MeterValue | null | undefined): string {
  if (!isKnown(value)) return 'Unknown';
  const prefix = value.at_least ? '≥ ' : '';
  return `${prefix}${value.value.toFixed(1)} tok/s`;
}

/**
 * Formats a currency amount without ever rounding a tiny positive cost down to zero.
 */
export function formatCurrencyAmount(amount: number, currency = 'USD'): string {
  const code = (currency || 'USD').trim().toUpperCase();
  const abs = Math.abs(amount);
  const isUsd = code === 'USD';
  if (abs > 0 && abs < 0.0001) {
    return isUsd ? 'less than $0.0001' : `less than 0.0001 ${code}`;
  }
  const decimals = abs > 0 && abs < 0.01 ? 4 : 2;
  const formatted = amount.toFixed(decimals);
  if (isUsd) {
    return amount < 0 ? `-$${Math.abs(amount).toFixed(decimals)}` : `$${formatted}`;
  }
  return `${formatted} ${code}`;
}

/**
 * A lower limit too small for four decimals: more digits, rounded down, so the
 * figure shown is never above the real one.
 */
function tinyLowerLimit(amount: number, currency: string): string {
  // The gateway rounds to nine decimals; two digits of the amount are shown.
  const decimals = Math.min(12, 1 - Math.floor(Math.log10(amount)));
  const scale = 10 ** decimals;
  const digits = (Math.floor(amount * scale * (1 + 1e-12)) / scale).toFixed(decimals).replace(/0+$/, '');
  const code = currency.trim().toUpperCase();
  return code === 'USD' ? `≥ $${digits}` : `≥ ${digits} ${code}`;
}

export function formatMoney(value: MeterValue | null | undefined, currency = 'USD'): string {
  if (!isKnown(value)) return 'Unknown';
  const code = (value.unit && value.unit.length === 3 ? value.unit : currency) || 'USD';
  if (value.at_least && value.value >= 1e-12 && value.value < 0.0001) return tinyLowerLimit(value.value, code);
  const formatted = formatCurrencyAmount(value.value, code);
  if (formatted.startsWith('less than ')) {
    return formatted;
  }
  const prefix = value.at_least ? '≥ ' : '';
  return `${prefix}${formatted}`;
}

export function moneyPeriodNote(period: MoneyPeriod | null | undefined): string | null {
  if (!period || typeof period.note !== 'string') return null;
  const trimmed = period.note.trim();
  return trimmed ? trimmed : null;
}

export function formatMoneyPeriodHeadline(
  period: MoneyPeriod | null | undefined,
  currency = 'USD',
): { text: string; kind: Kind; isNoCost: boolean } {
  if (!period) return { text: 'Unknown', kind: 'unknown', isNoCost: false };
  if (period.no_cost) return { text: 'No cost', kind: 'exact', isNoCost: true };
  if (!isKnown(period.spent)) return { text: 'Unknown', kind: 'unknown', isNoCost: false };
  return {
    text: formatMoney(period.spent, currency),
    kind: period.spent.kind,
    isNoCost: false,
  };
}

export function formatMeasuredAt(iso?: string | null, now?: Date): string {
  if (!iso) return 'Not recorded';
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) return 'Not recorded';
  const reference = now ?? new Date();
  const sameDay =
    parsed.getFullYear() === reference.getFullYear() &&
    parsed.getMonth() === reference.getMonth() &&
    parsed.getDate() === reference.getDate();
  if (sameDay) {
    return parsed.toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit' });
  }
  return parsed.toLocaleString('en-US', {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  });
}

/** "June 1, 2026" from a timestamp or a plain date; null if it is neither. */
export function formatSince(iso?: string | null): string | null {
  if (!iso) return null;
  // A plain date is a day on this computer, not midnight UTC.
  const day = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso);
  const parsed = day ? new Date(Number(day[1]), Number(day[2]) - 1, Number(day[3])) : new Date(iso);
  if (Number.isNaN(parsed.getTime())) return null;
  return parsed.toLocaleDateString('en-US', { month: 'long', day: 'numeric', year: 'numeric' });
}

export function formatResetAt(value: MeterValue | null | undefined): string {
  if (!isKnown(value)) return 'Unknown';
  const ms = value.unit === 'unix_seconds' ? value.value * 1000 : value.value;
  const parsed = new Date(ms);
  if (Number.isNaN(parsed.getTime())) return 'Unknown';
  return parsed.toLocaleString('en-US', {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  });
}

export function providerLabel(provider: string): string {
  const clean = provider.trim();
  if (!clean) return 'Unknown provider';
  const map: Record<string, string> = {
    anthropic: 'Anthropic',
    claude: 'Claude',
    openai: 'OpenAI',
    openai_compat: 'OpenAI-compatible',
    azure_foundry: 'Azure Foundry',
    google: 'Google',
    gemini: 'Gemini',
    ollama: 'Ollama',
    llamacpp: 'llama.cpp',
    lmstudio: 'LM Studio',
    vllm: 'vLLM',
    openrouter: 'OpenRouter',
    xai: 'xAI',
    mistral: 'Mistral',
    deepseek: 'DeepSeek',
    local_builtin: 'Built into Harness',
  };
  return map[clean.toLowerCase()] ?? clean.charAt(0).toUpperCase() + clean.slice(1);
}

/**
 * Returns the balance's own currency (from entered, remaining, or reported),
 * falling back to the ledger currency only when none carries a 3-letter code.
 */
export function balanceCurrency(entry: BalanceEntry, fallback = 'USD'): string {
  const candidates = [entry.entered?.amount.unit, entry.remaining?.unit, entry.reported?.unit, fallback];
  for (const unit of candidates) {
    if (unit && /^[A-Za-z]{3}$/.test(unit.trim())) {
      return unit.trim().toUpperCase();
    }
  }
  return 'USD';
}

/**
 * What is left: what remains, or what the provider reported. The amount the
 * owner typed is never it, so without either of those it is unknown.
 */
export function balanceDisplayValue(entry: BalanceEntry): MeterValue {
  if (isKnown(entry.remaining)) return entry.remaining;
  if (isKnown(entry.reported)) return entry.reported;
  return unknownValue(balanceCurrency(entry));
}

export type HistoryDisplayItem =
  | { kind: 'row'; date: string; row: UsageHistoryRow }
  | { kind: 'empty'; date: string };

/**
 * Expands a history response across every calendar date from `from` through `to`
 * (newest first) so days without paid calls appear explicitly as "no paid calls".
 */
export function buildHistoryDays(history: UsageHistoryResponse): HistoryDisplayItem[] {
  const byDate = new Map<string, UsageHistoryRow[]>();
  for (const row of history.rows) {
    const existing = byDate.get(row.date);
    if (existing) existing.push(row);
    else byDate.set(row.date, [row]);
  }

  const fromMatch = /^(\d{4})-(\d{2})-(\d{2})$/.exec(history.from);
  const toMatch = /^(\d{4})-(\d{2})-(\d{2})$/.exec(history.to);
  if (!fromMatch || !toMatch) {
    return history.rows.map((row) => ({ kind: 'row', date: row.date, row }));
  }

  const startMs = Date.UTC(Number(fromMatch[1]), Number(fromMatch[2]) - 1, Number(fromMatch[3]));
  const endMs = Date.UTC(Number(toMatch[1]), Number(toMatch[2]) - 1, Number(toMatch[3]));
  if (endMs < startMs) {
    return history.rows.map((row) => ({ kind: 'row', date: row.date, row }));
  }

  const items: HistoryDisplayItem[] = [];
  const dayMs = 24 * 60 * 60 * 1000;
  // Cap iteration at 405 days to guard against malformed ranges.
  const totalDays = Math.min(405, Math.round((endMs - startMs) / dayMs) + 1);
  for (let i = 0; i < totalDays; i++) {
    const d = new Date(endMs - i * dayMs);
    const key = d.toISOString().slice(0, 10);
    const rows = byDate.get(key);
    if (rows && rows.length > 0) {
      for (const row of rows) items.push({ kind: 'row', date: key, row });
    } else {
      items.push({ kind: 'empty', date: key });
    }
  }
  return items;
}

export interface CompactPill {
  id: 'context' | 'speed' | 'money' | 'balance' | 'plan';
  text: string;
  kind: Kind;
  srKind: string;
  title: string;
}

export interface CompactSummary {
  ring: number | null;
  ringKind: Kind;
  pills: CompactPill[];
  hasAnyKnown: boolean;
}

function estimatePrefix(kind: Kind): string {
  return kind === 'estimated' ? 'est. ' : '';
}

/**
 * Computes the compact strip view. Unknown metrics are strictly omitted —
 * never rendered as fake zeros. Estimated values carry a visible "est." prefix
 * so touch devices without hover tooltips never mistake them for exact figures.
 */
export function compactSummary(
  data: UsageMeterResponse | null,
  options?: { selectedModel?: string; selectedProvider?: string },
): CompactSummary {
  if (!data) {
    return { ring: null, ringKind: 'unknown', pills: [], hasAnyKnown: false };
  }

  const ctx = effectiveContext(data.context, options?.selectedModel, options?.selectedProvider);
  const ring = ringPercent(ctx.percent);
  const pills: CompactPill[] = [];

  if (ring !== null && isKnown(ctx.percent)) {
    const pctText = formatPercent(ctx.percent);
    pills.push({
      id: 'context',
      text: `${estimatePrefix(ctx.percent.kind)}${pctText}`,
      kind: ctx.percent.kind,
      srKind: KIND_LABEL[ctx.percent.kind],
      title: `Context: ${pctText} (${KIND_LABEL[ctx.percent.kind]})`,
    });
  }

  if (isKnown(data.speed.last_reply)) {
    const speedText = formatSpeed(data.speed.last_reply);
    pills.push({
      id: 'speed',
      text: `${estimatePrefix(data.speed.last_reply.kind)}${speedText}`,
      kind: data.speed.last_reply.kind,
      srKind: KIND_LABEL[data.speed.last_reply.kind],
      title: `Last reply speed: ${speedText} (${KIND_LABEL[data.speed.last_reply.kind]})`,
    });
  }

  const currency = data.money.currency || 'USD';
  const chatMoney = formatMoneyPeriodHeadline(data.money.chat, currency);
  const todayMoney = formatMoneyPeriodHeadline(data.money.today, currency);

  if (chatMoney.kind !== 'unknown') {
    const display = chatMoney.isNoCost ? chatMoney.text : `${estimatePrefix(chatMoney.kind)}${chatMoney.text}`;
    pills.push({
      id: 'money',
      text: display,
      kind: chatMoney.kind,
      srKind: chatMoney.isNoCost ? 'No cost' : KIND_LABEL[chatMoney.kind],
      title: chatMoney.isNoCost
        ? 'Local model — No cost'
        : `This chat: ${chatMoney.text} (${KIND_LABEL[chatMoney.kind]})`,
    });
  } else if (todayMoney.kind !== 'unknown') {
    const display = todayMoney.isNoCost
      ? todayMoney.text
      : `${estimatePrefix(todayMoney.kind)}${todayMoney.text} today`;
    pills.push({
      id: 'money',
      text: display,
      kind: todayMoney.kind,
      srKind: todayMoney.isNoCost ? 'No cost' : KIND_LABEL[todayMoney.kind],
      title: todayMoney.isNoCost
        ? 'Local model — No cost'
        : `Today: ${todayMoney.text} (${KIND_LABEL[todayMoney.kind]})`,
    });
  }

  // Prefer the selected provider's balance; otherwise show the first known balance with its provider name.
  const pickedProvider = options?.selectedProvider?.trim().toLowerCase();
  const knownBalances = data.balances.filter((entry) => isKnown(balanceDisplayValue(entry)));
  const selectedBalance = pickedProvider
    ? knownBalances.find((entry) => entry.provider.toLowerCase() === pickedProvider)
    : undefined;
  const shownBalance = selectedBalance ?? knownBalances[0];
  if (shownBalance) {
    const value = balanceDisplayValue(shownBalance);
    const balCurrency = balanceCurrency(shownBalance, currency);
    const amountText = formatMoney(value, balCurrency);
    const labelPrefix = `${providerLabel(shownBalance.provider)}: `;
    pills.push({
      id: 'balance',
      text: `${labelPrefix}${estimatePrefix(value.kind)}${amountText} left`,
      kind: value.kind,
      srKind: KIND_LABEL[value.kind],
      title: `${providerLabel(shownBalance.provider)} balance: ${amountText} (${KIND_LABEL[value.kind]})`,
    });
  }

  const knownPlan = data.plans.find((plan) => isKnown(plan.used));
  if (knownPlan) {
    const planText = formatPercent(knownPlan.used);
    pills.push({
      id: 'plan',
      text: `${estimatePrefix(knownPlan.used.kind)}${planText} plan`,
      kind: knownPlan.used.kind,
      srKind: KIND_LABEL[knownPlan.used.kind],
      title: `${providerLabel(knownPlan.provider)} plan used: ${planText} (${KIND_LABEL[knownPlan.used.kind]})`,
    });
  }

  return {
    ring,
    ringKind: ctx.percent.kind,
    pills,
    hasAnyKnown: ring !== null || pills.length > 0,
  };
}

export function localDateString(date?: Date): string {
  const d = date ?? new Date();
  const year = String(d.getFullYear());
  const month = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${year}-${month}-${day}`;
}

export function validateBalanceInput(
  rawAmount: string,
  rawDate: string,
  rawCurrency = 'USD',
): { ok: true; value: BalancePayload } | { ok: false; error: string } {
  const trimmedAmount = rawAmount.trim();
  if (!trimmedAmount) {
    return { ok: false, error: 'Enter a balance amount.' };
  }
  const amount = Number(trimmedAmount);
  if (!Number.isFinite(amount)) {
    return { ok: false, error: 'Enter a valid number for the balance.' };
  }
  if (amount < 0) {
    return { ok: false, error: 'Balance cannot be negative.' };
  }

  const date = rawDate.trim();
  const dateMatch = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date);
  if (!dateMatch) {
    return { ok: false, error: 'Enter a date as YYYY-MM-DD.' };
  }
  const year = Number(dateMatch[1]);
  const month = Number(dateMatch[2]);
  const day = Number(dateMatch[3]);
  const parsed = new Date(Date.UTC(year, month - 1, day));
  if (
    parsed.getUTCFullYear() !== year ||
    parsed.getUTCMonth() !== month - 1 ||
    parsed.getUTCDate() !== day
  ) {
    return { ok: false, error: 'Enter a real calendar date.' };
  }

  const currency = rawCurrency.trim().toUpperCase();
  if (!/^[A-Z]{3}$/.test(currency)) {
    return { ok: false, error: 'Enter a 3-letter currency code (for example USD).' };
  }

  return { ok: true, value: { amount, currency, date } };
}

export function formatMeterError(status: number, fallback?: string): string {
  if (status === 401) return SIGNED_OUT_MESSAGE;
  if (status === 403) return FORBIDDEN_MESSAGE;
  if (status === 404) return UNAVAILABLE_MESSAGE;
  if (status === 0) return UNREACHABLE_MESSAGE;
  return fallback && fallback.trim() ? fallback.trim() : 'Usage data could not be loaded.';
}
