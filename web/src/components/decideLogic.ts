export const MAX_LABELS = 50;
export const MAX_LABEL_CHARS = 100;

export interface ChoiceRequest {
  input: string;
  choice: {
    labels: string[];
  };
}

export interface CalibrationBin {
  lo: number;
  hi: number;
  n: number;
  stated: number | null;
  observed: number | null;
}

export interface CalibrationView {
  n: number;
  enough: boolean;
  min_n: number;
  brier: number | null;
  bins: CalibrationBin[];
  message: string | null;
  p_source: string;
}

export interface DecisionView {
  id: string;
  value: string | null;
  p_null: number | null;
  abstained: boolean;
  abstain_reason: string | null;
  latency_ms: number | null;
  provider: string;
  model: string;
  p_source: string;
}

export function parseChoiceLabels(raw: string): string[] | { error: string } {
  const parts = raw
    .split(/[,\n]+/)
    .map((s) => s.trim())
    .filter((s) => s.length > 0);

  if (parts.length === 0) {
    return { error: 'Enter at least 2 labels.' };
  }
  if (parts.length < 2) {
    return { error: 'Enter at least 2 labels.' };
  }
  if (parts.length > MAX_LABELS) {
    return { error: `Give at most ${MAX_LABELS} labels.` };
  }

  const seen = new Set<string>();
  for (const label of parts) {
    if (Array.from(label).length > MAX_LABEL_CHARS) {
      return { error: `Each label must be ${MAX_LABEL_CHARS} characters or fewer.` };
    }
    if (seen.has(label)) {
      return { error: `The label '${label}' is listed twice.` };
    }
    seen.add(label);
  }

  return parts;
}

export function buildChoiceRequest(input: string, labels: string[]): ChoiceRequest {
  return {
    input,
    choice: {
      labels: [...labels],
    },
  };
}

function isFiniteNumber(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

function isNullableFiniteNumber(v: unknown): v is number | null {
  return v === null || isFiniteNumber(v);
}

function isBin(v: unknown): v is CalibrationBin {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) return false;
  const b = v as Record<string, unknown>;
  return (
    isFiniteNumber(b.lo) &&
    isFiniteNumber(b.hi) &&
    isFiniteNumber(b.n) &&
    b.n >= 0 &&
    Number.isInteger(b.n) &&
    isNullableFiniteNumber(b.stated) &&
    isNullableFiniteNumber(b.observed)
  );
}

export function parseCalibration(raw: unknown): CalibrationView | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null;
  const o = raw as Record<string, unknown>;

  if (!isFiniteNumber(o.n) || o.n < 0 || !Number.isInteger(o.n)) return null;
  if (typeof o.enough !== 'boolean') return null;
  if (!isFiniteNumber(o.min_n) || o.min_n < 0 || !Number.isInteger(o.min_n)) return null;
  if (!isNullableFiniteNumber(o.brier)) return null;
  if (!Array.isArray(o.bins) || !o.bins.every(isBin)) return null;
  if (o.message !== null && typeof o.message !== 'string') return null;
  if (typeof o.p_source !== 'string' || o.p_source.length === 0) return null;

  return {
    n: o.n,
    enough: o.enough,
    min_n: o.min_n,
    brier: o.brier,
    bins: o.bins.map((b) => ({
      lo: b.lo,
      hi: b.hi,
      n: b.n,
      stated: b.stated,
      observed: b.observed,
    })),
    message: o.message,
    p_source: o.p_source,
  };
}

export function formatBrier(brier: number | null): string {
  if (brier === null) return 'Not enough answers yet';
  return brier.toFixed(3);
}

export function formatPct(prob: number | null): string {
  if (prob === null) return '—';
  return `${Math.round(prob * 100)}%`;
}

export function parseDecision(raw: unknown): DecisionView | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null;
  const o = raw as Record<string, unknown>;

  if (typeof o.id !== 'string' || o.id.length === 0) return null;
  if (o.value !== null && typeof o.value !== 'string') return null;
  if (!isNullableFiniteNumber(o.p_null)) return null;
  if (typeof o.abstained !== 'boolean') return null;
  if (o.abstain_reason !== null && typeof o.abstain_reason !== 'string') return null;
  if (o.latency_ms !== undefined && o.latency_ms !== null && !isFiniteNumber(o.latency_ms)) return null;
  if (typeof o.provider !== 'string') return null;
  if (typeof o.model !== 'string') return null;
  if (typeof o.p_source !== 'string') return null;

  return {
    id: o.id,
    value: o.value,
    p_null: o.p_null,
    abstained: o.abstained,
    abstain_reason: o.abstain_reason,
    latency_ms: isFiniteNumber(o.latency_ms) ? o.latency_ms : null,
    provider: o.provider,
    model: o.model,
    p_source: o.p_source,
  };
}
