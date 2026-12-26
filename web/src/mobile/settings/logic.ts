// Pure helpers for Mobile Settings. No React, no DOM.
import { TREATED_AS_ON, airplaneHolds } from '../../components/airplane.ts';

export interface LocalOnlyStatus {
  enabled: boolean;
  source: string | null;
  envVar: string | null;
  note: string;
  lockedByEnv: boolean;
  /** Set while Airplane Mode is on. */
  airplane?: boolean;
}

export interface TraceStatus {
  enabled: boolean;
  spans: number | null;
  maxSpans: number | null;
  dropped: number | null;
}

export interface PrincipalItem {
  id: string;
  kind: string;
  kindLabel: string;
  displayName: string;
  active: boolean;
  revoked: boolean;
  scopeSummary: string | null;
  expiresAt: number | null;
  createdAt: number | null;
}

export interface BudgetRow {
  provider: string;
  spentUsd: number | null;
  capUsd: number | null;
  remainingUsd: number | null;
  state: string;
  note: string;
  capSetting: string | null;
}

export interface SpendSummary {
  budgets: BudgetRow[];
  runMaxUsd: number | null;
  runMaxSteps: number | null;
  runLimitsError: string | null;
  spentIncludes: string | null;
}

export interface VersionInfo {
  name: string;
  version: string;
  license: string | null;
  phase: string | null;
}

export interface HealthInfo {
  status: string;
  ok: boolean;
  bind: string | null;
  ts: string | null;
}

const SCOPE_LABELS: Record<string, string> = {
  read_approvals: 'View approvals',
  decide_approvals: 'Approve or deny',
  sandbox_exec: 'Run commands in sandbox',
  memory_propose: 'Suggest memory notes',
  read_files: 'Read files',
  write_files: 'Edit files',
  delegate: 'Start helper agents',
  web_search: 'Search the web',
};

const isRecord = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);

const finiteNumber = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);

const nonEmptyString = (v: unknown): string | null => (typeof v === 'string' && v.trim().length > 0 ? v.trim() : null);

export function formatUsd(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return 'Unreadable';
  if (value > 0 && value < 0.01) return `$${value.toFixed(4)}`;
  return `$${value.toFixed(2)}`;
}

export function formatCount(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return 'Unreadable';
  return String(Math.round(value));
}

export function formatTimestamp(unixSecs: number | null): string {
  if (unixSecs === null || !Number.isFinite(unixSecs) || unixSecs <= 0) return 'Unknown';
  const date = new Date(unixSecs * 1000);
  if (Number.isNaN(date.getTime())) return 'Unknown';
  return date.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
}

export function localOnlyStateLabel(data: LocalOnlyStatus | null, loading: boolean): string {
  if (loading || !data) return TREATED_AS_ON;
  return data.enabled ? 'On' : 'Off';
}

export function traceStateLabel(data: TraceStatus | null, loading: boolean, saving: boolean): string {
  if (saving) return 'Saving…';
  if (loading) return 'Reading…';
  if (!data) return 'Unknown';
  return data.enabled ? 'On' : 'Off';
}

export function normalizeLocalOnly(raw: unknown): LocalOnlyStatus | null {
  if (!isRecord(raw) || typeof raw.enabled !== 'boolean') return null;
  const source = typeof raw.source === 'string' && raw.source.trim().length > 0 ? raw.source.trim() : null;
  const envVar = nonEmptyString(raw.env_var);
  const note = typeof raw.note === 'string' ? raw.note : '';
  // Airplane Mode is its own switch: the Local Only lock itself is off then.
  const held = airplaneHolds(raw);
  return {
    enabled: held ? false : raw.enabled,
    source: held ? null : source,
    envVar,
    note,
    lockedByEnv: source === 'env',
    // Left out where the answer does not say: that is not the same as off.
    ...(typeof raw.airplane === 'boolean' ? { airplane: raw.airplane } : {}),
  };
}

export function normalizeTraceStatus(raw: unknown): TraceStatus | null {
  if (!isRecord(raw) || typeof raw.enabled !== 'boolean') return null;
  return {
    enabled: raw.enabled,
    spans: finiteNumber(raw.spans),
    maxSpans: finiteNumber(raw.max_spans),
    dropped: finiteNumber(raw.dropped),
  };
}

export function formatTraceSummary(data: TraceStatus): string {
  const parts = [`Saved steps: ${formatCount(data.spans)}`];
  if (data.dropped === null) {
    parts.push('Missed steps: Unreadable');
  } else if (data.dropped > 0) {
    parts.push(`Couldn't record: ${formatCount(data.dropped)}`);
  } else {
    parts.push("Couldn't record: 0");
  }
  return parts.join(' · ');
}

export function humanizeScope(raw: string): string {
  const trimmed = raw.trim();
  return SCOPE_LABELS[trimmed] ?? trimmed.replace(/_/g, ' ');
}

const formatScopeList = (value: unknown): string | null => {
  if (!Array.isArray(value)) return null;
  const items = value
    .filter((x): x is string => typeof x === 'string' && x.trim().length > 0)
    .map(humanizeScope);
  return items.length > 0 ? items.join(', ') : null;
};

/**
 * Normalizes `GET /api/principals` without ever copying or exposing token,
 * secret, or credential fields.
 */
export function normalizePrincipals(raw: unknown): PrincipalItem[] | null {
  if (!Array.isArray(raw)) return null;
  const items: PrincipalItem[] = [];
  for (const row of raw) {
    if (!isRecord(row)) return null;
    const id = nonEmptyString(row.id);
    const kind = nonEmptyString(row.kind);
    if (!id || !kind) return null;
    const revokedAt = finiteNumber(row.revoked_at);
    const revoked = revokedAt !== null;
    const active = typeof row.active === 'boolean' ? row.active : !revoked;
    const kindLabel =
      kind === 'owner_session'
        ? 'Signed-in browser'
        : kind === 'device'
          ? 'Device'
          : kind === 'agent'
            ? 'Agent'
            : kind.replace(/_/g, ' ');
    const displayName =
      kind === 'owner_session'
        ? 'Signed-in browser'
        : (nonEmptyString(row.name) ?? nonEmptyString(row.agent_id) ?? kindLabel);
    const scopeSummary = formatScopeList(row.scopes) ?? formatScopeList(row.caps);
    items.push({
      id,
      kind,
      kindLabel,
      displayName,
      active,
      revoked,
      scopeSummary,
      expiresAt: finiteNumber(row.expires_at),
      createdAt: finiteNumber(row.created_at),
    });
  }
  return items;
}

export function summarizePrincipals(items: PrincipalItem[]): {
  total: number;
  active: number;
  devices: number;
  agents: number;
  browsers: number;
  other: number;
} {
  let active = 0;
  let devices = 0;
  let agents = 0;
  let browsers = 0;
  let other = 0;
  for (const item of items) {
    if (item.active) active += 1;
    if (item.kind === 'device') devices += 1;
    else if (item.kind === 'agent') agents += 1;
    else if (item.kind === 'owner_session') browsers += 1;
    else other += 1;
  }
  return { total: items.length, active, devices, agents, browsers, other };
}

export function normalizeSpendSummary(raw: unknown): SpendSummary | null {
  if (!isRecord(raw) || !Array.isArray(raw.budgets)) return null;
  const budgets: BudgetRow[] = [];
  for (const row of raw.budgets) {
    if (!isRecord(row)) return null;
    const provider = nonEmptyString(row.provider);
    if (!provider) return null;
    budgets.push({
      provider,
      spentUsd: finiteNumber(row.spent_usd),
      capUsd: finiteNumber(row.cap_usd),
      remainingUsd: finiteNumber(row.remaining_usd),
      state: nonEmptyString(row.state) ?? 'unknown',
      note: typeof row.note === 'string' ? row.note : '',
      capSetting: nonEmptyString(row.cap_setting),
    });
  }
  const runLimits = isRecord(raw.run_limits) ? raw.run_limits : null;
  return {
    budgets,
    runMaxUsd: runLimits ? finiteNumber(runLimits.max_usd) : null,
    runMaxSteps: runLimits ? finiteNumber(runLimits.max_steps) : null,
    runLimitsError: nonEmptyString(raw.run_limits_error),
    spentIncludes: nonEmptyString(raw.spent_includes),
  };
}

export function mergeBudgetSummary(summary: SpendSummary | null, budgets: SpendSummary | null): SpendSummary | null {
  if (summary) return summary;
  return budgets;
}

export function normalizeVersion(raw: unknown): VersionInfo | null {
  if (!isRecord(raw)) return null;
  const name = nonEmptyString(raw.name);
  const version = nonEmptyString(raw.version);
  if (!name || !version) return null;
  return {
    name,
    version,
    license: nonEmptyString(raw.license),
    phase: nonEmptyString(raw.phase),
  };
}

export function normalizeHealth(raw: unknown): HealthInfo | null {
  if (!isRecord(raw)) return null;
  const status = nonEmptyString(raw.status);
  if (!status) return null;
  return {
    status,
    ok: status.toLowerCase() === 'ok',
    bind: nonEmptyString(raw.bind),
    ts: nonEmptyString(raw.ts),
  };
}
