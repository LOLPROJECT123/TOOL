export type NetworkKind = 'tunnel' | 'wifi' | 'ethernet' | 'loopback' | 'unknown';

export interface NetworkInterfaceInfo {
  name: string;
  kind: string;
  addresses: string[];
  carries_other_traffic: boolean | null;
  accepted: boolean;
  reason: string;
  accepted_addresses: string[];
}

export interface PhoneNetworksResponse {
  phone_access: string;
  message: string;
  can_tell: boolean;
  reason: string | null;
  interfaces: NetworkInterfaceInfo[];
}

export interface PhoneAccessSettings {
  enabled: boolean;
  interface_name: string | null;
  bind_address: string | null;
  prefix: number | null;
  port: number | null;
}

export type RollbackReason =
  | 'window_expired'
  | 'clock_rollback'
  | 'too_many_failed_attempts'
  | 'manual_rollback';

export interface PendingProposalMetadata {
  change_id: string;
  proposed_sha256: string;
  proposed_by: string;
  started_at_unix: number;
  deadline_unix: number;
  attempts_remaining: number;
}

export interface PhoneSettingsResponse {
  phone_access: string;
  listener_active: boolean;
  committed: PhoneAccessSettings;
  effective: PhoneAccessSettings;
  pending: PendingProposalMetadata | null;
  last_rollback_reason: RollbackReason | null;
}

export interface ProposeRequest {
  enabled: boolean;
  interface_name: string | null;
  bind_address: string | null;
  prefix: number | null;
  port: number | null;
  window_secs: number | null;
}

export interface ProposeResponse {
  phone_access: string;
  listener_active: boolean;
  change_id: string;
  confirm_token: string;
  proposed_sha256: string;
  deadline_unix: number;
  committed: PhoneAccessSettings;
  effective: PhoneAccessSettings;
}

export interface ConfirmRequest {
  change_id: string;
  confirm_token: string;
  proposed_sha256: string;
}

export interface ConfirmResponse {
  phone_access: string;
  listener_active: boolean;
  confirmed: boolean;
  committed: PhoneAccessSettings;
  effective: PhoneAccessSettings;
}

export interface RollbackResponse {
  phone_access: string;
  listener_active: boolean;
  rolled_back: boolean;
  committed: PhoneAccessSettings;
  effective: PhoneAccessSettings;
}

export interface ProposeFormState {
  enabled: boolean;
  interfaceName: string;
  bindAddress: string;
  prefix: string;
  port: string;
  windowSecs: string;
}

export interface StatusDisclosure {
  badgeText: string;
  badgeTone: 'warn' | 'local';
  headline: string;
  listenerLine: string;
  encryptionLine: string;
}

export interface SettingDiffEntry {
  field: string;
  from: string;
  to: string;
}

export const MIN_CONFIRM_WINDOW_SECS = 15;
export const MAX_CONFIRM_WINDOW_SECS = 300;
export const DEFAULT_CONFIRM_WINDOW_SECS = 60;

export const TRANSPORT_ENCRYPTION_NOTE =
  'Transport security: phone access is restricted to an encrypted private mesh or VPN tunnel interface. TOOL does not expose an unencrypted or public listener.';

export const ROLLBACK_REASON_LABEL: Record<RollbackReason, string> = {
  window_expired: 'Confirmation window expired — change reverted automatically.',
  clock_rollback: 'System clock moved backwards — change reverted automatically.',
  too_many_failed_attempts: 'Too many failed confirmation attempts — change reverted automatically.',
  manual_rollback: 'Change rolled back manually.',
};

export const INTERFACE_KIND_LABEL: Record<string, string> = {
  tunnel: 'Tunnel',
  wifi: 'Wi-Fi',
  ethernet: 'Ethernet',
  loopback: 'Loopback',
  unknown: 'Unknown',
};

const VALID_ROLLBACK_REASONS = new Set<string>([
  'window_expired',
  'clock_rollback',
  'too_many_failed_attempts',
  'manual_rollback',
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === 'string');
}

function isOptionalString(value: unknown): value is string | null {
  return value === null || typeof value === 'string';
}

function isOptionalSafeInt(value: unknown, min: number, max: number): value is number | null {
  if (value === null) return true;
  return typeof value === 'number' && Number.isInteger(value) && value >= min && value <= max;
}

export function isLowerHexSha256(value: unknown): value is string {
  return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
}

export function parsePhoneAccessSettings(value: unknown): PhoneAccessSettings | null {
  if (!isRecord(value)) return null;
  if (typeof value.enabled !== 'boolean') return null;
  if (!isOptionalString(value.interface_name)) return null;
  if (!isOptionalString(value.bind_address)) return null;
  if (!isOptionalSafeInt(value.prefix, 0, 128)) return null;
  if (!isOptionalSafeInt(value.port, 0, 65535)) return null;
  return {
    enabled: value.enabled,
    interface_name: value.interface_name,
    bind_address: value.bind_address,
    prefix: value.prefix,
    port: value.port,
  };
}

export function parsePendingMetadata(value: unknown): PendingProposalMetadata | null {
  if (!isRecord(value)) return null;
  if (typeof value.change_id !== 'string' || value.change_id.trim() === '') return null;
  if (!isLowerHexSha256(value.proposed_sha256)) return null;
  if (typeof value.proposed_by !== 'string') return null;
  if (typeof value.started_at_unix !== 'number' || !Number.isInteger(value.started_at_unix)) return null;
  if (typeof value.deadline_unix !== 'number' || !Number.isInteger(value.deadline_unix)) return null;
  if (
    typeof value.attempts_remaining !== 'number' ||
    !Number.isInteger(value.attempts_remaining) ||
    value.attempts_remaining < 0 ||
    value.attempts_remaining > 255
  ) {
    return null;
  }
  return {
    change_id: value.change_id,
    proposed_sha256: value.proposed_sha256,
    proposed_by: value.proposed_by,
    started_at_unix: value.started_at_unix,
    deadline_unix: value.deadline_unix,
    attempts_remaining: value.attempts_remaining,
  };
}

function parseInterfaceInfo(value: unknown): NetworkInterfaceInfo | null {
  if (!isRecord(value)) return null;
  if (typeof value.name !== 'string') return null;
  if (typeof value.kind !== 'string') return null;
  if (!isStringArray(value.addresses)) return null;
  if (value.carries_other_traffic !== null && typeof value.carries_other_traffic !== 'boolean') {
    return null;
  }
  if (typeof value.accepted !== 'boolean') return null;
  if (typeof value.reason !== 'string') return null;
  if (!isStringArray(value.accepted_addresses)) return null;
  return {
    name: value.name,
    kind: value.kind,
    addresses: value.addresses,
    carries_other_traffic: value.carries_other_traffic,
    accepted: value.accepted,
    reason: value.reason,
    accepted_addresses: value.accepted_addresses,
  };
}

export function parsePhoneNetworksResponse(value: unknown): PhoneNetworksResponse | null {
  if (!isRecord(value)) return null;
  if (typeof value.phone_access !== 'string') return null;
  if (typeof value.message !== 'string') return null;
  if (typeof value.can_tell !== 'boolean') return null;
  if (value.reason !== null && typeof value.reason !== 'string') return null;
  if (!Array.isArray(value.interfaces)) return null;
  const interfaces: NetworkInterfaceInfo[] = [];
  for (const item of value.interfaces) {
    const parsed = parseInterfaceInfo(item);
    if (!parsed) return null;
    interfaces.push(parsed);
  }
  return {
    phone_access: value.phone_access,
    message: value.message,
    can_tell: value.can_tell,
    reason: value.reason,
    interfaces,
  };
}

export function parsePhoneSettingsResponse(value: unknown): PhoneSettingsResponse | null {
  if (!isRecord(value)) return null;
  if (typeof value.phone_access !== 'string') return null;
  if (typeof value.listener_active !== 'boolean') return null;
  const committed = parsePhoneAccessSettings(value.committed);
  const effective = parsePhoneAccessSettings(value.effective);
  if (!committed || !effective) return null;
  let pending: PendingProposalMetadata | null = null;
  if (value.pending !== null) {
    pending = parsePendingMetadata(value.pending);
    if (!pending) return null;
  }
  let lastRollbackReason: RollbackReason | null = null;
  if (value.last_rollback_reason !== null) {
    if (
      typeof value.last_rollback_reason !== 'string' ||
      !VALID_ROLLBACK_REASONS.has(value.last_rollback_reason)
    ) {
      return null;
    }
    lastRollbackReason = value.last_rollback_reason as RollbackReason;
  }
  return {
    phone_access: value.phone_access,
    listener_active: value.listener_active,
    committed,
    effective,
    pending,
    last_rollback_reason: lastRollbackReason,
  };
}

export function parseProposeResponse(value: unknown): ProposeResponse | null {
  if (!isRecord(value)) return null;
  if (typeof value.phone_access !== 'string') return null;
  if (typeof value.listener_active !== 'boolean') return null;
  if (typeof value.change_id !== 'string' || value.change_id.trim() === '') return null;
  if (typeof value.confirm_token !== 'string' || value.confirm_token === '') return null;
  if (!isLowerHexSha256(value.proposed_sha256)) return null;
  if (typeof value.deadline_unix !== 'number' || !Number.isInteger(value.deadline_unix)) return null;
  const committed = parsePhoneAccessSettings(value.committed);
  const effective = parsePhoneAccessSettings(value.effective);
  if (!committed || !effective) return null;
  return {
    phone_access: value.phone_access,
    listener_active: value.listener_active,
    change_id: value.change_id,
    confirm_token: value.confirm_token,
    proposed_sha256: value.proposed_sha256,
    deadline_unix: value.deadline_unix,
    committed,
    effective,
  };
}

export function parseConfirmResponse(value: unknown): ConfirmResponse | null {
  if (!isRecord(value)) return null;
  if (typeof value.phone_access !== 'string') return null;
  if (typeof value.listener_active !== 'boolean') return null;
  if (typeof value.confirmed !== 'boolean') return null;
  const committed = parsePhoneAccessSettings(value.committed);
  const effective = parsePhoneAccessSettings(value.effective);
  if (!committed || !effective) return null;
  return {
    phone_access: value.phone_access,
    listener_active: value.listener_active,
    confirmed: value.confirmed,
    committed,
    effective,
  };
}

export function parseRollbackResponse(value: unknown): RollbackResponse | null {
  if (!isRecord(value)) return null;
  if (typeof value.phone_access !== 'string') return null;
  if (typeof value.listener_active !== 'boolean') return null;
  if (typeof value.rolled_back !== 'boolean') return null;
  const committed = parsePhoneAccessSettings(value.committed);
  const effective = parsePhoneAccessSettings(value.effective);
  if (!committed || !effective) return null;
  return {
    phone_access: value.phone_access,
    listener_active: value.listener_active,
    rolled_back: value.rolled_back,
    committed,
    effective,
  };
}

function parseStrictInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const parsed = Number(trimmed);
  return Number.isSafeInteger(parsed) ? parsed : null;
}

export function buildProposePayload(
  input: ProposeFormState,
): { ok: true; payload: ProposeRequest } | { ok: false; error: string } {
  let windowSecs: number | null = null;
  if (input.windowSecs.trim() !== '') {
    const parsedWindow = parseStrictInt(input.windowSecs);
    if (
      parsedWindow === null ||
      parsedWindow < MIN_CONFIRM_WINDOW_SECS ||
      parsedWindow > MAX_CONFIRM_WINDOW_SECS
    ) {
      return {
        ok: false,
        error: `Confirmation window must be a whole number between ${MIN_CONFIRM_WINDOW_SECS} and ${MAX_CONFIRM_WINDOW_SECS} seconds.`,
      };
    }
    windowSecs = parsedWindow;
  }

  if (!input.enabled) {
    return {
      ok: true,
      payload: {
        enabled: false,
        interface_name: null,
        bind_address: null,
        prefix: null,
        port: null,
        window_secs: windowSecs,
      },
    };
  }

  const interfaceName = input.interfaceName.trim();
  if (!interfaceName || interfaceName.length > 128) {
    return { ok: false, error: 'Interface name is required (1–128 characters) when enabling phone access.' };
  }

  const bindAddress = input.bindAddress.trim();
  if (!bindAddress) {
    return { ok: false, error: 'A private bind IP address is required when enabling phone access.' };
  }

  const isIpv6 = bindAddress.includes(':');
  const maxPrefix = isIpv6 ? 128 : 32;
  const prefix = parseStrictInt(input.prefix);
  if (prefix === null || prefix < 1 || prefix > maxPrefix) {
    return {
      ok: false,
      error: `Prefix length must be a whole number between 1 and ${maxPrefix}.`,
    };
  }

  const port = parseStrictInt(input.port);
  if (port === null || port < 1024 || port > 65535) {
    return { ok: false, error: 'Port must be a whole number between 1024 and 65535.' };
  }

  return {
    ok: true,
    payload: {
      enabled: true,
      interface_name: interfaceName,
      bind_address: bindAddress,
      prefix,
      port,
      window_secs: windowSecs,
    },
  };
}

export function buildConfirmPayload(ticket: {
  change_id: string;
  confirm_token: string;
  proposed_sha256: string;
}): { ok: true; payload: ConfirmRequest } | { ok: false; error: string } {
  const changeId = ticket.change_id.trim();
  if (!changeId) {
    return { ok: false, error: 'A pending change ID is required to confirm.' };
  }
  if (!ticket.confirm_token) {
    return {
      ok: false,
      error: 'The one-time confirm token is required to confirm this pending change.',
    };
  }
  if (!isLowerHexSha256(ticket.proposed_sha256)) {
    return {
      ok: false,
      error: 'The pending change digest must be a 64-character lowercase hex SHA-256.',
    };
  }
  return {
    ok: true,
    payload: {
      change_id: changeId,
      confirm_token: ticket.confirm_token,
      proposed_sha256: ticket.proposed_sha256,
    },
  };
}

export function getPhoneAccessDisclosure(
  phoneAccess: string | null,
  listenerActive: boolean | null,
): StatusDisclosure {
  if (listenerActive === true && phoneAccess !== null && phoneAccess !== 'not_built') {
    return {
      badgeText: 'Listener active',
      badgeTone: 'local',
      headline: 'Phone access listener reports active.',
      listenerLine: 'A phone listener socket is currently reported as open.',
      encryptionLine: TRANSPORT_ENCRYPTION_NOTE,
    };
  }
  if (phoneAccess === 'not_built') {
    return {
      badgeText: 'Not built — no listener active',
      badgeTone: 'warn',
      headline: 'Phone access is not built yet. No phone listener socket is open.',
      listenerLine:
        'Changes confirmed here are stored safely with confirm-or-auto-rollback, but nothing listens on the network yet.',
      encryptionLine: TRANSPORT_ENCRYPTION_NOTE,
    };
  }
  if (listenerActive === false) {
    return {
      badgeText: 'Listener inactive',
      badgeTone: 'warn',
      headline: 'Phone access listener is currently inactive.',
      listenerLine: 'No phone listener socket is open right now.',
      encryptionLine: TRANSPORT_ENCRYPTION_NOTE,
    };
  }
  return {
    badgeText: 'Status unknown — treating as inactive',
    badgeTone: 'warn',
    headline: 'Phone access status could not be verified. Assuming no listener is active.',
    listenerLine: 'Do not assume a phone can connect until the gateway reports an active listener.',
    encryptionLine: TRANSPORT_ENCRYPTION_NOTE,
  };
}

export function formatRemainingWindow(
  deadlineUnix: number,
  nowUnix: number,
): { label: string; expired: boolean; remainingSecs: number } {
  if (!Number.isFinite(deadlineUnix) || !Number.isFinite(nowUnix)) {
    return { label: 'Unknown', expired: false, remainingSecs: 0 };
  }
  const remaining = Math.floor(deadlineUnix - nowUnix);
  if (remaining <= 0) {
    return { label: 'Expired (reverts on next check)', expired: true, remainingSecs: 0 };
  }
  if (remaining < 60) {
    return { label: `${remaining}s remaining`, expired: false, remainingSecs: remaining };
  }
  const mins = Math.floor(remaining / 60);
  const secs = remaining % 60;
  return {
    label: secs > 0 ? `${mins}m ${secs}s remaining` : `${mins}m remaining`,
    expired: false,
    remainingSecs: remaining,
  };
}

export function sha256Prefix(hash: string, length = 12): string {
  return hash.slice(0, length);
}

function showValue(value: boolean | string | number | null): string {
  if (value === null) return '—';
  if (typeof value === 'boolean') return value ? 'Enabled' : 'Disabled';
  return String(value);
}

export function diffSettings(
  committed: PhoneAccessSettings,
  effective: PhoneAccessSettings,
): SettingDiffEntry[] {
  const fields: Array<[string, keyof PhoneAccessSettings]> = [
    ['Enabled', 'enabled'],
    ['Interface', 'interface_name'],
    ['Bind address', 'bind_address'],
    ['Prefix', 'prefix'],
    ['Port', 'port'],
  ];
  const diffs: SettingDiffEntry[] = [];
  for (const [label, key] of fields) {
    if (committed[key] !== effective[key]) {
      diffs.push({
        field: label,
        from: showValue(committed[key]),
        to: showValue(effective[key]),
      });
    }
  }
  return diffs;
}

export function extractApiError(body: unknown, fallbackStatus: number): string {
  if (isRecord(body) && typeof body.error === 'string' && body.error.trim() !== '') {
    return body.error;
  }
  return `Request failed (error ${fallbackStatus}).`;
}
