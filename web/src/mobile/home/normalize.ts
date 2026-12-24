import type { DetectedLocalModel, EventRecord, SessionRecord, SystemDiscoveryReport } from '../../types';

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

/**
 * Parses the JSON body of `PUT /api/settings/local-only`.
 * `enabled` is only returned as a boolean when the response actually contains
 * a boolean `enabled` field, so malformed payloads never fail open to `api_ok`.
 */
export function parseLocalOnlyPut(data: unknown): { enabled: boolean | null; source: string | null; error: string | null } {
  if (!isRecord(data)) return { enabled: null, source: null, error: null };
  return {
    enabled: typeof data.enabled === 'boolean' ? data.enabled : null,
    source: typeof data.source === 'string' && data.source.trim() ? data.source : null,
    error: typeof data.error === 'string' && data.error.trim() ? data.error : null,
  };
}

/**
 * Validates the discovery payload shape and keeps only valid local model rows
 * with string `name` and `source_runtime` fields.
 */
export function normalizeDiscovery(raw: unknown): SystemDiscoveryReport | null {
  if (!isRecord(raw)) return null;
  const localModels: DetectedLocalModel[] = Array.isArray(raw.local_models)
    ? (raw.local_models.filter(
        (m): m is DetectedLocalModel => isRecord(m) && typeof m.name === 'string' && typeof m.source_runtime === 'string',
      ) as DetectedLocalModel[])
    : [];
  return {
    ...(raw as unknown as SystemDiscoveryReport),
    local_models: localModels,
  };
}

/**
 * Normalizes `GET /api/sessions`. Returns `null` when the payload is not an
 * array so callers can surface an error instead of pretending the list is empty.
 */
export function normalizeSessions(raw: unknown): SessionRecord[] | null {
  if (!Array.isArray(raw)) return null;
  const out: SessionRecord[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    if (typeof item.id !== 'string' || item.id.trim().length === 0) continue;
    out.push({
      ...(item as unknown as SessionRecord),
      id: item.id,
      title: typeof item.title === 'string' ? item.title : 'Untitled',
      model_id: typeof item.model_id === 'string' ? item.model_id : '',
      privacy_class: typeof item.privacy_class === 'string' ? item.privacy_class : '',
    });
  }
  return out;
}

/**
 * Normalizes `GET /api/sessions/:id/events`. Returns `null` when the payload
 * is not an array; otherwise keeps only non-null event objects with string `id`.
 */
export function normalizeEvents(raw: unknown): EventRecord[] | null {
  if (!Array.isArray(raw)) return null;
  return raw.filter((e): e is EventRecord => isRecord(e) && typeof e.id === 'string') as EventRecord[];
}

const isFiniteNonNegative = (value: unknown): value is number =>
  typeof value === 'number' && Number.isFinite(value) && value >= 0;

/**
 * Parses `GET /api/inbox/lanes`, requiring finite non-negative `waiting` and
 * `working` counts.
 */
export function parseInboxLanes(data: unknown): { waiting: number; working: number } | null {
  if (!isRecord(data) || !Array.isArray(data.lanes)) return null;
  const count = (key: string): unknown => {
    const lane = data.lanes instanceof Array ? data.lanes.find((l) => isRecord(l) && l.key === key) : undefined;
    return isRecord(lane) ? lane.count : undefined;
  };
  const waiting = count('waiting');
  const working = count('working');
  if (!isFiniteNonNegative(waiting) || !isFiniteNonNegative(working)) return null;
  return { waiting, working };
}

/** Short label for a chat's privacy class in list rows. */
export function privacyShortLabel(privacyClass: unknown): string {
  switch (privacyClass) {
    case 'local_only':
      return 'Local';
    case 'fleet':
      return 'Fleet';
    case 'self_hosted':
      return 'Self-hosted';
    case 'api_ok':
      return 'API OK';
    default:
      return 'Privacy unknown';
  }
}
