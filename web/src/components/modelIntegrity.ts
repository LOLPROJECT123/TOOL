// Pure helpers and strict payload validators for local model file integrity (#18).
// Matches `list_model_integrity` / `update_model_integrity` in `gateway/src/api/mod.rs`
// and `ModelFileRecord` in `gateway/src/db/model_files.rs`.
// Erasable TypeScript only so Node's built-in test runner can import this directly.

export const MODEL_INTEGRITY_STATUSES = [
  'unverified',
  'verified',
  'changed',
  'mismatch',
  'not_gguf',
  'quarantined',
] as const;

export type ModelIntegrityStatus = (typeof MODEL_INTEGRITY_STATUSES)[number];

export const MODEL_INTEGRITY_ACTIONS = ['verify', 'accept', 'expect'] as const;

export type ModelIntegrityAction = (typeof MODEL_INTEGRITY_ACTIONS)[number];

export interface ModelFileRecord {
  path: string;
  file_name: string;
  size: number;
  mtime_unix: number;
  sha256: string;
  gguf_version: number | null;
  status: ModelIntegrityStatus;
  expected_sha256: string | null;
  first_seen: string;
  last_checked: string;
  detail: string;
}

export interface ModelIntegrityList {
  files: ModelFileRecord[];
  note: string | null;
}

export type ModelIntegrityActionPayload =
  | { path: string; action: 'verify' | 'accept' }
  | { path: string; action: 'expect'; sha256: string };

export type BuildResult<T> =
  | { ok: true; payload: T }
  | { ok: false; error: string };

const KNOWN_STATUSES = new Set<string>(MODEL_INTEGRITY_STATUSES);
const KNOWN_ACTIONS = new Set<string>(MODEL_INTEGRITY_ACTIONS);
const BLOCKING_STATUSES = new Set<string>(['changed', 'mismatch', 'not_gguf', 'quarantined']);
const ACCEPTABLE_STATUSES = new Set<string>(['changed', 'quarantined']);
const SHA256_RE = /^[0-9a-f]{64}$/i;

function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function isFiniteNumber(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

/**
 * Strictly validate a single `ModelFileRecord` JSON object returned by
 * `POST /api/models/integrity` or inside `GET /api/models/integrity`.
 * Returns `null` on any malformed payload.
 */
export function parseIntegrityRecord(raw: unknown): ModelFileRecord | null {
  if (!isPlainObject(raw)) return null;
  if (typeof raw.path !== 'string' || raw.path.trim() === '') return null;
  if (typeof raw.file_name !== 'string') return null;
  if (!isFiniteNumber(raw.size) || !isFiniteNumber(raw.mtime_unix)) return null;
  if (typeof raw.sha256 !== 'string' || raw.sha256 === '') return null;
  if (raw.gguf_version !== null && raw.gguf_version !== undefined && !isFiniteNumber(raw.gguf_version)) {
    return null;
  }
  if (typeof raw.status !== 'string' || !KNOWN_STATUSES.has(raw.status)) return null;
  if (
    raw.expected_sha256 !== null &&
    raw.expected_sha256 !== undefined &&
    typeof raw.expected_sha256 !== 'string'
  ) {
    return null;
  }
  if (typeof raw.first_seen !== 'string' || typeof raw.last_checked !== 'string') return null;
  if (typeof raw.detail !== 'string') return null;

  return {
    path: raw.path,
    file_name: raw.file_name,
    size: raw.size,
    mtime_unix: raw.mtime_unix,
    sha256: raw.sha256,
    gguf_version: raw.gguf_version ?? null,
    status: raw.status as ModelIntegrityStatus,
    expected_sha256: raw.expected_sha256 ?? null,
    first_seen: raw.first_seen,
    last_checked: raw.last_checked,
    detail: raw.detail,
  };
}

/**
 * Strictly validate the `GET /api/models/integrity` JSON response.
 * Returns `null` on any malformed payload so failed or unreadable reads
 * are never displayed as "0 files".
 */
export function parseIntegrityList(raw: unknown): ModelIntegrityList | null {
  if (!isPlainObject(raw)) return null;
  if (!Array.isArray(raw.files)) return null;
  const files: ModelFileRecord[] = [];
  for (const item of raw.files) {
    const rec = parseIntegrityRecord(item);
    if (!rec) return null;
    files.push(rec);
  }
  const note = typeof raw.note === 'string' && raw.note.trim() !== '' ? raw.note : null;
  return { files, note };
}

/**
 * Build and validate a strict request body for `POST /api/models/integrity`.
 * Mirrors `ModelIntegrityReq { path, action, sha256 }` with zero unknown keys.
 */
export function buildIntegrityActionPayload(
  path: string,
  action: string,
  expectedSha256?: string,
): BuildResult<ModelIntegrityActionPayload> {
  const trimmedPath = typeof path === 'string' ? path.trim() : '';
  if (trimmedPath === '') {
    return { ok: false, error: 'File path cannot be empty.' };
  }
  if (typeof action !== 'string' || !KNOWN_ACTIONS.has(action)) {
    return { ok: false, error: 'Action must be "verify", "accept", or "expect".' };
  }

  if (action === 'expect') {
    const normalized = typeof expectedSha256 === 'string' ? expectedSha256.trim().toLowerCase() : '';
    if (!SHA256_RE.test(normalized)) {
      return { ok: false, error: 'Expected SHA-256 must be exactly 64 hexadecimal characters.' };
    }
    return {
      ok: true,
      payload: {
        path: trimmedPath,
        action: 'expect',
        sha256: normalized,
      },
    };
  }

  return {
    ok: true,
    payload: {
      path: trimmedPath,
      action: action as 'verify' | 'accept',
    },
  };
}

/** Statuses that block chat calls naming the local model file. */
export function isBlockingStatus(status: string): boolean {
  return BLOCKING_STATUSES.has(status);
}

/** Whether the UI offers the "Accept updated file" action for a status. */
export function canAcceptFile(status: string): boolean {
  return ACCEPTABLE_STATUSES.has(status);
}

const STATUS_LABELS: Record<ModelIntegrityStatus, string> = {
  verified: 'Verified',
  unverified: 'Unverified (first sight)',
  changed: 'Changed — blocked',
  mismatch: 'Hash mismatch — blocked',
  not_gguf: 'Not a GGUF file — blocked',
  quarantined: 'Quarantined — blocked',
};

/** Plain-language label for a model integrity status. */
export function statusLabel(status: string): string {
  return STATUS_LABELS[status as ModelIntegrityStatus] ?? status;
}

const STATUS_DESCRIPTIONS: Record<ModelIntegrityStatus, string> = {
  // The record does not say who set the expected hash: a pin or a download.
  verified: 'Matches the expected SHA-256 on record.',
  unverified: 'Trusted on first sight; no expected SHA-256 is on record.',
  changed: 'File contents, size, or modified time changed since the baseline was recorded. Chat calls are blocked.',
  mismatch: 'The recorded SHA-256 does not match the expected one. Chat calls are blocked.',
  not_gguf: 'File does not start with a valid GGUF header. Chat calls are blocked.',
  quarantined: 'Blocked by the GGUF pre-load scanner. Chat calls are blocked.',
};

/** Plain-language summary of what a status means. */
export function statusDescription(status: string): string {
  return STATUS_DESCRIPTIONS[status as ModelIntegrityStatus] ?? 'Unknown integrity status.';
}

/** Badge class matching the panel styling. */
export function statusBadgeClass(status: string): string {
  if (status === 'verified') return 'local';
  if (isBlockingStatus(status)) return 'warn';
  return '';
}

/** The gateway's words about the file, unless ours are the ones that are sure. */
export function recordDetail(rec: ModelFileRecord): string {
  // For these two the gateway's words say the owner recorded the hash.
  const ours = rec.status === 'verified' || rec.status === 'mismatch';
  return (!ours && rec.detail) || statusDescription(rec.status);
}

/** A stored time as shown here, or that it is not known. */
export function when(stored: string): string {
  const time = new Date(stored);
  return Number.isNaN(time.getTime()) ? 'not known' : time.toLocaleString();
}

/**
 * The start of the hash a changed file had at the last check, which the
 * record holds only in its words. `null`: not known.
 */
export function onDiskHash(rec: ModelFileRecord): string | null {
  const found = /SHA-256 was ([0-9a-f]{12}), now ([0-9a-f]{12})\)/.exec(rec.detail);
  return rec.status === 'changed' && found && rec.sha256.startsWith(found[1]) ? found[2] : null;
}

/** Truncated hash prefix for compact display. */
export function shortHash(hash: string | null | undefined, length = 12): string {
  if (typeof hash !== 'string' || hash.length === 0) return '—';
  return hash.slice(0, Math.max(1, length));
}
