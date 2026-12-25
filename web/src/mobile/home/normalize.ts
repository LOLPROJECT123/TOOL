import type { Key } from '../../components/ModelPicker';
import { problemText } from '../shell/reach.ts';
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
 * with string `name` and `source_runtime` fields. An answer without a list is
 * unreadable, not "no models".
 */
export function normalizeDiscovery(raw: unknown): SystemDiscoveryReport | null {
  if (!isRecord(raw) || !Array.isArray(raw.local_models)) return null;
  const localModels = raw.local_models.filter(
    (m): m is DetectedLocalModel => isRecord(m) && typeof m.name === 'string' && typeof m.source_runtime === 'string',
  ) as DetectedLocalModel[];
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

/** What the gateway last said about its own Local Only lock. */
export type GatewayLock = 'on' | 'off' | 'unknown';

export const lockWord = (enabled: boolean): GatewayLock => (enabled ? 'on' : 'off');

/** `GET /api/settings/local-only`, or null when it does not say on or off. */
export function parseLockRead(raw: unknown): { enabled: boolean; source: string | null } | null {
  const { enabled, source } = parseLocalOnlyPut(raw);
  return enabled === null ? null : { enabled, source };
}

/** What the first look needs: the lock and the models, both readable. */
export function parseSetup(
  lockRaw: unknown,
  foundRaw: unknown,
):
  | { ok: true; lock: { enabled: boolean; source: string | null }; found: SystemDiscoveryReport }
  | { ok: false; error: string } {
  const lock = parseLockRead(lockRaw);
  if (!lock) return { ok: false, error: 'Could not read the privacy level.' };
  const found = normalizeDiscovery(foundRaw);
  if (!found) return { ok: false, error: 'Could not look for models.' };
  return { ok: true, lock, found };
}

/** `GET /api/model-picker/pin`. Throws unless it clearly says a pin or none. */
export function parsePin(data: unknown): Key | null {
  if (!isRecord(data) || !('pin' in data)) throw new Error('pin');
  const pin = data.pin;
  if (pin === null) return null;
  if (
    !isRecord(pin) ||
    typeof pin.provider !== 'string' ||
    typeof pin.model_id !== 'string' ||
    (pin.hosted !== undefined && typeof pin.hosted !== 'boolean')
  ) {
    throw new Error('pin');
  }
  return pin as unknown as Key;
}

/** The answer of `POST /api/model-picker/use` names a model. */
export const isPickedModel = (data: unknown): boolean =>
  isRecord(data) && typeof data.provider === 'string' && typeof data.model_id === 'string';

/** A new chat that can be written to. */
export const isCreatedChat = (data: unknown): boolean =>
  isRecord(data) && typeof data.id === 'string' && data.id.trim().length > 0;

/**
 * The page sends as Local Only while the computer's lock is off. `warn` when the
 * owner asked for Local Only here, or the page saw the lock go off.
 */
export const lockLine = (page: string, gateway: GatewayLock, warn: boolean): string | null =>
  page !== 'local_only' || gateway !== 'off'
    ? null
    : warn
      ? 'This page sends as Local Only, but the lock on the computer is off. Bots and other devices may still use online models.'
      : "Only this page is Local Only. The computer's lock is off.";

type Level = 'local_only' | 'api_ok';

/** What an answer to a change of the lock means. */
export interface SwitchResult {
  /** The page's level from now on. Never wider than the owner had or chose. */
  level: Level;
  lock: GatewayLock;
  /** Where the lock comes from, when the answer says. */
  source?: string | null;
  error: string | null;
  /** The answer settles nothing: read the lock, then word the error from it. */
  unsure: boolean;
}

/** `PUT /api/settings/local-only`. `status` 0: no answer arrived. */
export function switchResult(next: Level, was: Level, status: number, data: unknown): SwitchResult {
  const answer = parseLocalOnlyPut(data);
  const unsure = (error: string, level: Level = next === 'local_only' ? 'local_only' : was): SwitchResult => ({
    level,
    lock: 'unknown',
    error,
    unsure: true,
  });
  if (status === 409) {
    const error = answer.error || 'Local Only is locked on by the computer running Harness.';
    return { level: 'local_only', lock: 'on', source: answer.source || 'env', error, unsure: false };
  }
  if (status === 0) return unsure('Could not reach Harness to change the privacy level.');
  if (status < 200 || status > 299) return unsure(problemText(status, data, 'Could not change the privacy level.'));
  if (answer.enabled === null) return unsure('Could not confirm the privacy level from Harness.', 'local_only');
  // Asked for Local Only and told it is off: the page stays strict.
  if (next === 'local_only' && !answer.enabled) return unsure('Harness answered that the lock is still off.');
  const error =
    next === 'api_ok' && answer.enabled
      ? 'Could not allow online models: Harness answered that the lock is still on, so nothing from here goes to an online model.'
      : null;
  return { level: answer.enabled ? 'local_only' : 'api_ok', lock: lockWord(answer.enabled), source: answer.source, error, unsure: false };
}

/** Said when a change of the lock failed, after the lock was read again. */
export function switchFailure(next: Level, why: string, gateway: GatewayLock, page: Level): string {
  const what = next === 'local_only' ? 'Could not turn on Local Only' : 'Could not allow online models';
  const now =
    gateway === 'on'
      ? 'The lock on the computer is on now.'
      : gateway === 'off'
        ? 'The lock on the computer is off.'
        : 'It is not known whether the lock on the computer is on.';
  // The lock went off although the answer was lost: the page itself stayed strict.
  const again =
    next === 'api_ok' && gateway === 'off' && page === 'local_only' ? ' Choose API allowed again to use them here.' : '';
  return `${what}: ${why}${/[.!?]$/.test(why) ? '' : '.'} ${now}${again}`;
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

/**
 * The words under a reply that did not end by itself, the same as in the full
 * layout. A copied reply says `cut_off` itself, another one in its metrics.
 */
export function replyMarks(payload: unknown): string[] {
  if (!isRecord(payload)) return [];
  const marks: string[] = [];
  if (payload.stopped_early) marks.push('Stopped early · tokens and cost not reported');
  if ((isRecord(payload.metrics) && payload.metrics.cut_off) || payload.cut_off) marks.push('Cut off · reached the length limit');
  return marks;
}
