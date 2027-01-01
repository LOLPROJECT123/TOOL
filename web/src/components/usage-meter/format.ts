import { formatLiveSpeed } from './liveSpeed.ts';
import type {
  BalanceEntry,
  BalancePayload,
  Kind,
  MeterValue,
  MoneyPeriod,
  MoneyProviderLine,
  PlanEntry,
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
      (value.kind === 'exact' || value.kind === 'estimated') &&
      typeof value.value === 'number' &&
      Number.isFinite(value.value),
  );
}

export function unknownValue(unit: string): MeterValue {
  return { kind: 'unknown', unit };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function normalizeMeterValue(raw: unknown, fallbackUnit: string): MeterValue {
  if (!isRecord(raw)) return unknownValue(fallbackUnit);
  const unit = typeof raw.unit === 'string' && raw.unit.trim() ? raw.unit.trim() : fallbackUnit;
  if (
    (raw.kind === 'exact' || raw.kind === 'estimated') &&
    typeof raw.value === 'number' &&
    Number.isFinite(raw.value)
  ) {
    return {
      kind: raw.kind,
      value: raw.value,
      unit,
      ...(typeof raw.source === 'string' ? { source: raw.source } : {}),
      ...(typeof raw.measured_at === 'string' ? { measured_at: raw.measured_at } : {}),
      ...(typeof raw.at_least === 'boolean' ? { at_least: raw.at_least } : {}),
    };
  }
  return unknownValue(unit);
}

/** How many calls have no confirmed cost; `null` when the gateway does not know. */
function unconfirmedCalls(raw: unknown): { unconfirmed_calls?: number | null } {
  const whole = typeof raw === 'number' && Number.isInteger(raw) && raw >= 0;
  return whole || raw === null ? { unconfirmed_calls: raw as number | null } : {};
}

function normalizeMoneyProviderLine(raw: unknown, currency: string): MoneyProviderLine | null {
  if (!isRecord(raw) || typeof raw.provider !== 'string' || !raw.provider.trim()) {
    return null;
  }
  return {
    provider: raw.provider,
    no_cost: raw.no_cost === true,
    // A local model's line has no amounts at all.
    ...(raw.spent !== undefined ? { spent: normalizeMeterValue(raw.spent, currency) } : {}),
    ...(raw.reserved !== undefined ? { reserved: normalizeMeterValue(raw.reserved, currency) } : {}),
    ...(raw.unconfirmed !== undefined ? { unconfirmed: normalizeMeterValue(raw.unconfirmed, currency) } : {}),
    ...unconfirmedCalls(raw.unconfirmed_calls),
  };
}

function normalizeMoneyPeriod(raw: unknown, currency: string): MoneyPeriod {
  if (!isRecord(raw)) {
    return { no_cost: false, spent: unknownValue(currency), providers: [] };
  }
  const providers = Array.isArray(raw.providers)
    ? raw.providers
        .map((row) => normalizeMoneyProviderLine(row, currency))
        .filter((row): row is MoneyProviderLine => row !== null)
    : [];
  return {
    no_cost: raw.no_cost === true,
    spent: normalizeMeterValue(raw.spent, currency),
    ...(raw.reserved !== undefined ? { reserved: normalizeMeterValue(raw.reserved, currency) } : {}),
    ...(raw.unconfirmed !== undefined ? { unconfirmed: normalizeMeterValue(raw.unconfirmed, currency) } : {}),
    ...unconfirmedCalls(raw.unconfirmed_calls),
    ...(typeof raw.note === 'string' ? { note: raw.note } : {}),
    providers,
  };
}

function normalizeBalanceEntry(raw: unknown, currency: string): BalanceEntry | null {
  if (!isRecord(raw) || typeof raw.provider !== 'string' || !raw.provider.trim()) {
    return null;
  }
  const entered =
    isRecord(raw.entered) && typeof raw.entered.date === 'string' && raw.entered.date.trim() && isRecord(raw.entered.amount)
      ? { amount: normalizeMeterValue(raw.entered.amount, currency), date: raw.entered.date }
      : null;
  return {
    provider: raw.provider,
    reported: normalizeMeterValue(raw.reported, currency),
    entered,
    remaining: normalizeMeterValue(raw.remaining, currency),
    ...(typeof raw.used_more_than_entered === 'boolean' ? { used_more_than_entered: raw.used_more_than_entered } : {}),
    ...(typeof raw.note === 'string' ? { note: raw.note } : {}),
  };
}

function normalizePlanEntry(raw: unknown): PlanEntry | null {
  if (!isRecord(raw) || typeof raw.provider !== 'string' || !raw.provider.trim()) {
    return null;
  }
  return {
    provider: raw.provider,
    used: normalizeMeterValue(raw.used, 'percent'),
    resets_at: normalizeMeterValue(raw.resets_at, 'unix_seconds'),
  };
}

export function parseUsageMeterResponse(raw: unknown): UsageMeterResponse | null {
  if (!isRecord(raw) || !isRecord(raw.context) || !isRecord(raw.money)) {
    return null;
  }
  const currency =
    typeof raw.money.currency === 'string' && raw.money.currency.trim()
      ? raw.money.currency.trim()
      : 'USD';
  const context: UsageMeterContext = {
    provider: typeof raw.context.provider === 'string' ? raw.context.provider : '',
    model: typeof raw.context.model === 'string' ? raw.context.model : '',
    model_is_last_request: raw.context.model_is_last_request === true,
    used: normalizeMeterValue(raw.context.used, 'tokens'),
    total: normalizeMeterValue(raw.context.total, 'tokens'),
    percent: normalizeMeterValue(raw.context.percent, 'percent'),
  };
  const speedRaw = isRecord(raw.speed) ? raw.speed.last_reply : undefined;
  const todayRaw = isRecord(raw.money.today) ? raw.money.today : undefined;
  const allTimeRaw = isRecord(raw.money.all_time) ? raw.money.all_time : undefined;

  const balances = Array.isArray(raw.balances)
    ? raw.balances
        .map((entry) => normalizeBalanceEntry(entry, currency))
        .filter((entry): entry is BalanceEntry => entry !== null)
    : [];
  const plans = Array.isArray(raw.plans)
    ? raw.plans
        .map((plan) => normalizePlanEntry(plan))
        .filter((plan): plan is PlanEntry => plan !== null)
    : [];

  return {
    session_id: typeof raw.session_id === 'string' ? raw.session_id : '',
    generated_at: typeof raw.generated_at === 'string' ? raw.generated_at : '',
    context,
    speed: { last_reply: normalizeMeterValue(speedRaw, 'tokens_per_second') },
    money: {
      currency,
      chat: normalizeMoneyPeriod(raw.money.chat, currency),
      today: {
        ...normalizeMoneyPeriod(todayRaw, currency),
        ...(todayRaw && typeof todayRaw.date === 'string' ? { date: todayRaw.date } : {}),
      },
      all_time: {
        ...normalizeMoneyPeriod(allTimeRaw, currency),
        ...(allTimeRaw && (typeof allTimeRaw.since === 'string' || allTimeRaw.since === null)
          ? { since: allTimeRaw.since }
          : {}),
      },
    },
    balances,
    plans,
  };
}

export function parseUsageHistoryResponse(raw: unknown): UsageHistoryResponse | null {
  if (!isRecord(raw) || typeof raw.from !== 'string' || typeof raw.to !== 'string' || !Array.isArray(raw.rows)) {
    return null;
  }
  const currency =
    typeof raw.currency === 'string' && raw.currency.trim() ? raw.currency.trim() : 'USD';
  // A row left out would leave its day saying "no paid calls", so one row that
  // cannot be read refuses the whole answer.
  const day = /^\d{4}-\d{2}-\d{2}$/;
  const ranged = day.test(raw.from) && day.test(raw.to);
  const rows: UsageHistoryRow[] = [];
  for (const row of raw.rows) {
    if (
      !isRecord(row) ||
      typeof row.date !== 'string' ||
      !day.test(row.date) ||
      (ranged && (row.date < raw.from || row.date > raw.to)) ||
      typeof row.provider !== 'string' ||
      !row.provider.trim()
    ) {
      return null;
    }
    rows.push({
      date: row.date,
      provider: row.provider,
      no_cost: row.no_cost === true,
      ...(row.spent !== undefined ? { spent: normalizeMeterValue(row.spent, currency) } : {}),
      ...(row.reserved !== undefined ? { reserved: normalizeMeterValue(row.reserved, currency) } : {}),
      ...(row.unconfirmed !== undefined ? { unconfirmed: normalizeMeterValue(row.unconfirmed, currency) } : {}),
      ...unconfirmedCalls(row.unconfirmed_calls),
    });
  }

  return {
    from: raw.from,
    to: raw.to,
    currency,
    rows,
  };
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

/** A lower limit is rounded down, so the figure shown is never above the real one. */
function roundDown(amount: number, decimals: number): number {
  const scale = 10 ** decimals;
  return Math.floor(amount * scale * (1 + 1e-12)) / scale;
}

export function formatTokens(value: MeterValue | null | undefined): string {
  if (!isKnown(value)) return 'Unknown';
  const prefix = value.at_least ? '≥ ' : '';
  return `${prefix}${formatTokenCount(value.at_least ? roundDown(value.value, 0) : value.value)}`;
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
  const decimals = value.value < 10 && value.value > 0 ? 1 : 0;
  const shown = value.at_least ? roundDown(value.value, decimals) : value.value;
  const rounded = shown.toFixed(decimals);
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
  return `${prefix}${(value.at_least ? roundDown(value.value, 1) : value.value).toFixed(1)} tok/s`;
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
  const digits = roundDown(amount, decimals).toFixed(decimals).replace(/0+$/, '');
  const code = currency.trim().toUpperCase();
  return code === 'USD' ? `≥ $${digits}` : `≥ ${digits} ${code}`;
}

export function formatMoney(value: MeterValue | null | undefined, currency = 'USD'): string {
  if (!isKnown(value)) return 'Unknown';
  const fallback = typeof currency === 'string' && currency.trim() ? currency.trim() : 'USD';
  const code = typeof value.unit === 'string' && value.unit.trim().length === 3 ? value.unit.trim() : fallback;
  if (value.at_least && value.value >= 1e-12 && value.value < 0.0001) return tinyLowerLimit(value.value, code);
  // The same number of decimals as formatCurrencyAmount shows.
  const amount = value.at_least
    ? roundDown(value.value, value.value > 0 && value.value < 0.01 ? 4 : 2)
    : value.value;
  const formatted = formatCurrencyAmount(amount, code);
  if (formatted.startsWith('less than ')) {
    return formatted;
  }
  const prefix = value.at_least ? '≥ ' : '';
  return `${prefix}${formatted}`;
}

/** Said of one paid chat: its saved replies don't tell which calls are unconfirmed. */
export const CHAT_UNCONFIRMED_UNKNOWN = "Unconfirmed calls aren't known for one chat";

/**
 * The "Unconfirmed" figure of a period or a history row, or null to show none.
 * An unknown amount still shows when calls are counted as unconfirmed.
 */
export function unconfirmedText(
  item: {
    unconfirmed?: MeterValue;
    unconfirmed_calls?: number | null;
    no_cost?: boolean;
    providers?: { no_cost: boolean }[];
  },
  currency: string,
): string | null {
  if (isKnown(item.unconfirmed)) {
    return item.unconfirmed.value > 0 ? formatMoney(item.unconfirmed, currency) : null;
  }
  if (item.unconfirmed_calls === null) {
    // Nothing to say without the field, or where nothing was paid for.
    if (!item.unconfirmed || item.no_cost) return null;
    if (!item.providers) return 'count unknown';
    return item.providers.some((line) => !line.no_cost) ? CHAT_UNCONFIRMED_UNKNOWN : null;
  }
  const calls = item.unconfirmed_calls ?? 0;
  return calls > 0 ? `unknown (${calls} ${calls === 1 ? 'call' : 'calls'})` : null;
}

/**
 * How high the popover may be, and how far down over the strip it has to come,
 * so that its Close button stays in view. `anchorTop` is the strip's top
 * edge; `page` is the box the popover may use, which cuts off what sticks out.
 */
export function popoverFit(anchorTop: number, page: { top: number; height: number }) {
  // The gap under the popover and the same again above it.
  const above = Math.floor(anchorTop - page.top - 16);
  // Never so low that the heading and its button no longer fit.
  const height = Math.max(96, Math.min(above, Math.floor(page.height * 0.7)));
  const down = Math.max(0, 96 - above);
  return {
    maxHeight: `min(36rem, ${height}px)`,
    // Empty keeps the style sheet's place above the strip.
    bottom: down ? `calc(100% + 0.5rem - ${down}px)` : '',
  };
}

/**
 * The boxes of the layout whose size says that the popover's strip may have
 * moved. The chat's main box is one: it changes when the tab bar comes back on a
 * page that gets higher, which pushes the strip up without resizing the others.
 */
export function popoverBoxes<T>(popover: { closest(selector: string): T | null }): T[] {
  return ['.m-root', '.m-home-dock', '.m-main', '.chat-wrap', '.composer-dock']
    .map((s) => popover.closest(s))
    .filter((box) => box !== null);
}

/**
 * The box the popover may use: the phone layout's own, which a keyboard makes
 * lower and moves, or the full layout's chat column, which has the top bar above
 * it. Null stands for the whole page.
 */
export function popoverBounds<T>(popover: { closest(selector: string): T | null }): T | null {
  return popover.closest('.m-root') ?? popover.closest('.chat-wrap');
}

/**
 * Whether the page is too low for the strip and the notice about a failed save
 * together: under 31 lines of text. `height` is the visible height, which a
 * phone keyboard lowers, and `rem` the height of one line.
 */
export const lowForNotice = (height: number, rem: number): boolean => height / rem < 31;

/**
 * Whether the focus may be moved after a save ends: only when nothing else has
 * it, so typing elsewhere is never interrupted. A page with no focus counts as
 * nothing (a button switched off while saving loses it there, and Safari gives a
 * tapped button none), unless a press or a key came since the save began.
 */
export function mayMoveFocus<T>(active: T | null, body: T, pressed: T | null, acted = false): boolean {
  if (pressed !== null && active === pressed) return true;
  return !acted && (active === null || active === body);
}

/**
 * After Dismiss the strip takes the focus: not when the chat has changed since,
 * and not when the strip is gone or hidden.
 */
export function focusAfterDismiss(
  strip: { focus(): void; getClientRects(): { length: number } } | null,
  dismissedIn: string | null,
  chat: string | null,
): boolean {
  if (!strip || dismissedIn === null || dismissedIn !== chat || strip.getClientRects().length === 0) return false;
  strip.focus();
  return true;
}

/** The gateway's note on a balance that more was used from than was entered. */
const USED_MORE_NOTE = 'More was used than the balance you entered. Enter the current balance.';

/**
 * The warning on a balance card. The gateway's note about it is shown as that
 * warning, so that it is said once; any other note is shown as itself.
 */
export function balanceWarning(entry: BalanceEntry): { warning: string | null; note: string | null } {
  const note = entry.note?.trim() ? entry.note : null;
  if (!entry.used_more_than_entered) return { warning: null, note };
  if (note === USED_MORE_NOTE) return { warning: note, note: null };
  return { warning: 'Recorded spend is higher than the balance you entered.', note };
}

export interface BalanceWriteHandlers {
  /** False once the editor that started the write is gone. */
  stillOpen: () => boolean;
  saved: () => void;
  succeeded: () => void;
  failed: (reason: string) => void;
  /** A write that failed after its editor was closed or left. */
  failedAway: (reason: string) => void;
}

/**
 * What follows a balance being saved or cleared. Closing the editor does not
 * stop the write, so the meter is told of the result either way.
 */
export async function settleBalanceWrite(
  write: () => Promise<void>,
  on: BalanceWriteHandlers,
  fallback: string,
): Promise<void> {
  try {
    await write();
  } catch (error) {
    const reason = error instanceof Error && error.message ? error.message : fallback;
    if (on.stillOpen()) on.failed(reason);
    else on.failedAway(reason);
    return;
  }
  on.saved();
  if (on.stillOpen()) on.succeeded();
}

export interface BalanceFailure {
  provider: string;
  message: string;
}

export function balanceFailure(action: 'save' | 'clear', provider: string, reason: string): BalanceFailure {
  return { provider, message: `Could not ${action} the balance for ${providerLabel(provider)}. ${reason}` };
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
  if (typeof provider !== 'string') return 'Unknown provider';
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
    if (typeof unit === 'string' && /^[A-Za-z]{3}$/.test(unit.trim())) {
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

/**
 * The figures to show: the saved reply speed is left out while it is not that
 * of the reply on screen, and `speedNote` then says why.
 */
export function withShownSpeed(
  data: UsageMeterResponse | null,
  reply: { sending: boolean; readSinceReply: boolean; selectedModel?: string; selectedProvider?: string },
): { data: UsageMeterResponse | null; speedNote: string | null } {
  if (!data) return { data, speedNote: null };
  const speedNote = reply.sending
    ? 'Reply still being written'
    : !reply.readSinceReply
      ? 'Not read yet'
      : effectiveContext(data.context, reply.selectedModel, reply.selectedProvider).staleForSelectedModel
        ? 'Last reply used another model'
        : null;
  if (speedNote === null) return { data, speedNote };
  return { data: { ...data, speed: { last_reply: unknownValue('tokens_per_second') } }, speedNote };
}

/**
 * What the strip says in words when the context percentage is not known. Null
 * once it is known, and while this chat's figures have not been read.
 */
export function contextUnknownText(
  data: UsageMeterResponse | null,
  options?: { selectedModel?: string; selectedProvider?: string },
): string | null {
  if (!data) return null;
  const ctx = effectiveContext(data.context, options?.selectedModel, options?.selectedProvider);
  if (ringPercent(ctx.percent) !== null) return null;
  return ctx.staleForSelectedModel ? 'Context: not known yet for this model' : 'Context: not known yet';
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
  live?: { sending?: boolean; liveTokPerSec?: number | null },
): CompactSummary {
  const liveSpeedText = live?.sending === true ? formatLiveSpeed(live.liveTokPerSec) : null;
  if (!data) {
    if (liveSpeedText !== null) {
      return {
        ring: null,
        ringKind: 'unknown',
        pills: [
          {
            id: 'speed',
            text: liveSpeedText,
            kind: 'estimated',
            srKind: KIND_LABEL.estimated,
            title: `Live streaming speed: ${liveSpeedText}, counted by this page since the first words`,
          },
        ],
        hasAnyKnown: true,
      };
    }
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

  if (liveSpeedText !== null) {
    pills.push({
      id: 'speed',
      text: liveSpeedText,
      kind: 'estimated',
      srKind: KIND_LABEL.estimated,
      title: `Live streaming speed: ${liveSpeedText}, counted by this page since the first words`,
    });
  } else if (isKnown(data.speed.last_reply)) {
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
