// Pure TypeScript helpers for Mobile OS integration (#141).
// No React/DOM imports so this module runs directly under `node --test`.

export type DeviceScope = 'read_inbox' | 'approve_only' | 'share_capture';

export type IntentAction =
  | 'quick_ask'
  | 'approve_pending'
  | 'share_to_harness'
  | 'watch_later';

export type NotificationActionId = 'approve_exact_hash' | 'deny' | 'quick_reply';

export type ShareSourceKind = 'text' | 'url' | 'file_ref';

export interface IntentDefinition {
  action: IntentAction;
  title: string;
  description: string;
  uriTemplate: string;
  requiredScope: DeviceScope;
  iosSurface: string;
  androidSurface: string;
  allowedParams: readonly string[];
}

export const INTENT_DEFINITIONS: readonly IntentDefinition[] = [
  {
    action: 'quick_ask',
    title: 'Quick Ask',
    description: 'Open a new Local Only chat ready for voice or text.',
    uriTemplate: 'harness://intent/quick_ask',
    requiredScope: 'share_capture',
    iosSurface: 'App Intent (Siri / Shortcuts / Action Button)',
    androidSurface: 'Static Shortcut / Quick Settings Tile',
    allowedParams: ['privacy'],
  },
  {
    action: 'approve_pending',
    title: 'Approve Pending',
    description: 'Review pending exact-hash approval cards waiting on you.',
    uriTemplate: 'harness://intent/approve_pending',
    requiredScope: 'approve_only',
    iosSurface: 'App Intent / Widget Tap',
    androidSurface: 'Static Shortcut / Notification Tap',
    allowedParams: ['card_id'],
  },
  {
    action: 'share_to_harness',
    title: 'Share to Harness',
    description: 'Pass a sanitized text snippet, link, or file reference from the OS share sheet.',
    uriTemplate: 'harness://intent/share_to_harness?kind=url',
    requiredScope: 'share_capture',
    iosSurface: 'Share Extension (planned Xcode target)',
    androidSurface: 'ACTION_SEND Share Target',
    allowedParams: ['kind', 'privacy'],
  },
  {
    action: 'watch_later',
    title: 'Watch Later',
    description: 'Save a sanitized link or short note reference to your device queue.',
    uriTemplate: 'harness://intent/watch_later?kind=url',
    requiredScope: 'share_capture',
    iosSurface: 'Share Extension / App Intent',
    androidSurface: 'Static Shortcut / Share Target',
    allowedParams: ['kind'],
  },
] as const;

export interface ParsedIntentUri {
  ok: true;
  action: IntentAction;
  requiredScope: DeviceScope;
  params: Record<string, string>;
  normalizedUri: string;
}

export interface RejectedIntentUri {
  ok: false;
  reason: string;
}

export type IntentParseResult = ParsedIntentUri | RejectedIntentUri;

/** Query parameter names that must never appear in a deep-link URI. */
const FORBIDDEN_PARAM_NAMES = new Set([
  'token',
  'auth',
  'authorization',
  'access_token',
  'refresh_token',
  'id_token',
  'api_key',
  'apikey',
  'bearer',
  'secret',
  'password',
  'passwd',
  'pwd',
  'key',
  'private_key',
  'credential',
  'credentials',
  'session',
  'session_token',
  'cookie',
  'jwt',
  'sig',
  'signature',
  'code',
  'approval_code',
  'payload_hash',
  'nonce',
  'otp',
]);

const SECRET_VALUE_PATTERNS: ReadonlyArray<{ label: string; regex: RegExp }> = [
  { label: 'bearer_token', regex: /\bBearer\s+[A-Za-z0-9._~+/=-]{8,}/gi },
  { label: 'api_key', regex: /\b(?:sk|pk|rk|ak|ghp|gho|ghu|ghs|glpat|xoxb|xoxp|xoxa)[_-][A-Za-z0-9_-]{12,}/g },
  { label: 'aws_key', regex: /\bAKIA[0-9A-Z]{16}\b/g },
  { label: 'jwt', regex: /\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b/g },
  { label: 'key_value_secret', regex: /\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|password|passwd|approval[_-]?code|secret)\s*[:=]\s*[^\s&;,]{4,}/gi },
];

/** Invisible bidi/zero-width/control characters that can disguise text on a phone screen. */
// oxlint-disable-next-line eslint(no-control-regex)
const HIDDEN_TEXT_REGEX = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g;

const MAX_URI_LENGTH = 512;
const MAX_SHARE_TEXT_LENGTH = 1000;
const MAX_SHARE_URL_LENGTH = 512;
const MAX_WATCH_LATER_ITEMS = 50;
const MAX_WATCH_LATER_TITLE_LENGTH = 120;

const DEFINITION_BY_ACTION = new Map<string, IntentDefinition>(
  INTENT_DEFINITIONS.map((d) => [d.action, d]),
);

const SAFE_ID_REGEX = /^[A-Za-z0-9_-]{1,64}$/;
const ALLOWED_KINDS = new Set<string>(['text', 'url', 'file_ref']);
const ALLOWED_PRIVACY = new Set<string>(['local_only', 'standard']);

function looksLikeSecretValue(value: string): boolean {
  return SECRET_VALUE_PATTERNS.some((p) => {
    p.regex.lastIndex = 0;
    return p.regex.test(value);
  });
}

function isForbiddenParamName(name: string): boolean {
  const lower = name.toLowerCase();
  if (FORBIDDEN_PARAM_NAMES.has(lower)) return true;
  if (
    lower.includes('token') ||
    lower.includes('secret') ||
    lower.includes('password') ||
    lower.includes('apikey') ||
    lower.includes('api_key') ||
    lower.includes('credential') ||
    lower.includes('cookie') ||
    lower.includes('signature')
  ) {
    return true;
  }
  return false;
}

/**
 * Parse and validate a `harness://intent/<action>` deep-link URI.
 * Strictly rejects non-`harness://` schemes, userinfo, fragments, path traversal,
 * unknown actions, disallowed parameters, and anything resembling a token or secret.
 */
export function parseIntentUri(raw: string): IntentParseResult {
  if (typeof raw !== 'string') {
    return { ok: false, reason: 'URI must be a string.' };
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, reason: 'URI is empty.' };
  }
  if (trimmed.length > MAX_URI_LENGTH) {
    return { ok: false, reason: 'URI exceeds the maximum allowed length.' };
  }
  if (HIDDEN_TEXT_REGEX.test(trimmed)) {
    HIDDEN_TEXT_REGEX.lastIndex = 0;
    return { ok: false, reason: 'URI contains hidden or control characters.' };
  }
  if (!/^harness:\/\//i.test(trimmed)) {
    return { ok: false, reason: 'Only harness:// deep-link URIs are allowed.' };
  }
  if (trimmed.includes('#')) {
    return { ok: false, reason: 'URL fragments are not allowed in deep-link URIs.' };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, reason: 'URI could not be parsed.' };
  }

  if (parsed.protocol !== 'harness:') {
    return { ok: false, reason: 'Only harness:// deep-link URIs are allowed.' };
  }
  if (parsed.username || parsed.password) {
    return { ok: false, reason: 'Credentials are not allowed in deep-link URIs.' };
  }
  if (parsed.port) {
    return { ok: false, reason: 'Ports are not allowed in deep-link URIs.' };
  }
  if (parsed.hostname.toLowerCase() !== 'intent') {
    return { ok: false, reason: 'Deep-link host must be "intent".' };
  }

  const rawPath = parsed.pathname;
  if (rawPath.includes('..') || rawPath.includes('\\')) {
    return { ok: false, reason: 'Path traversal is not allowed in deep-link URIs.' };
  }
  const segments = rawPath.split('/').filter(Boolean);
  if (segments.length !== 1) {
    return { ok: false, reason: 'Deep-link path must be exactly harness://intent/<action>.' };
  }

  const action = segments[0].toLowerCase();
  const definition = DEFINITION_BY_ACTION.get(action);
  if (!definition) {
    return { ok: false, reason: `Unknown intent action: "${segments[0]}".` };
  }

  const params: Record<string, string> = {};
  const allowedSet = new Set(definition.allowedParams);

  for (const [key, value] of parsed.searchParams.entries()) {
    if (isForbiddenParamName(key)) {
      return { ok: false, reason: `Parameter "${key}" is rejected: tokens and credentials are never allowed in URLs.` };
    }
    if (looksLikeSecretValue(value)) {
      return { ok: false, reason: `Parameter "${key}" appears to contain a secret or token.` };
    }
    if (!allowedSet.has(key)) {
      return { ok: false, reason: `Parameter "${key}" is not allowed for intent "${definition.action}".` };
    }
    if (key === 'card_id' && !SAFE_ID_REGEX.test(value)) {
      return { ok: false, reason: 'card_id must contain only letters, numbers, dashes, or underscores.' };
    }
    if (key === 'kind' && !ALLOWED_KINDS.has(value)) {
      return { ok: false, reason: 'kind must be text, url, or file_ref.' };
    }
    if (key === 'privacy' && !ALLOWED_PRIVACY.has(value)) {
      return { ok: false, reason: 'privacy must be local_only or standard.' };
    }
    params[key] = value;
  }

  const query = new URLSearchParams(params).toString();
  const normalizedUri = query
    ? `harness://intent/${definition.action}?${query}`
    : `harness://intent/${definition.action}`;

  return {
    ok: true,
    action: definition.action,
    requiredScope: definition.requiredScope,
    params,
    normalizedUri,
  };
}

/** Build a validated `harness://intent/<action>` URI, throwing on invalid input. */
export function buildIntentUri(action: IntentAction, params?: Record<string, string>): string {
  const query = params ? new URLSearchParams(params).toString() : '';
  const candidate = query ? `harness://intent/${action}?${query}` : `harness://intent/${action}`;
  const result = parseIntentUri(candidate);
  if (!result.ok) {
    throw new Error(result.reason);
  }
  return result.normalizedUri;
}

/** Return true when the device's granted scopes include the required scope. */
export function hasRequiredScope(grantedScopes: readonly DeviceScope[], required: DeviceScope): boolean {
  return grantedScopes.includes(required);
}

export interface SanitizedSharePayload {
  kind: ShareSourceKind;
  title: string;
  text: string;
  url: string | null;
  localOnly: boolean;
  allowExternalFetch: boolean;
  redactedCount: number;
  redactedCategories: string[];
  strippedQueryParams: string[];
  truncated: boolean;
}

export interface SharePayloadInput {
  kind: ShareSourceKind;
  title?: string;
  text?: string;
  url?: string;
  localOnly?: boolean;
}

function stripHiddenChars(input: string): { value: string; removed: number } {
  let removed = 0;
  const value = input.replace(HIDDEN_TEXT_REGEX, () => {
    removed += 1;
    return '';
  });
  return { value, removed };
}

function redactSecrets(
  input: string,
  categories: Set<string>,
): { value: string; count: number } {
  let value = input;
  let count = 0;
  for (const pattern of SECRET_VALUE_PATTERNS) {
    pattern.regex.lastIndex = 0;
    value = value.replace(pattern.regex, () => {
      count += 1;
      categories.add(pattern.label);
      return '[REDACTED]';
    });
  }
  return { value, count };
}

function sanitizeShareUrl(
  rawUrl: string,
  categories: Set<string>,
): { url: string | null; strippedParams: string[]; redactedCount: number; truncated: boolean } {
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    return { url: null, strippedParams: [], redactedCount: 0, truncated: false };
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { url: null, strippedParams: [], redactedCount: 0, truncated: false };
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    categories.add('unsafe_scheme');
    return { url: null, strippedParams: [], redactedCount: 1, truncated: false };
  }

  let redactedCount = 0;
  if (parsed.username || parsed.password) {
    parsed.username = '';
    parsed.password = '';
    redactedCount += 1;
    categories.add('url_userinfo');
  }

  const strippedParams: string[] = [];
  for (const [key, value] of [...parsed.searchParams.entries()]) {
    if (isForbiddenParamName(key) || looksLikeSecretValue(value)) {
      parsed.searchParams.delete(key);
      strippedParams.push(key);
      redactedCount += 1;
      categories.add('url_secret_param');
    }
  }

  if (parsed.hash && looksLikeSecretValue(parsed.hash)) {
    parsed.hash = '';
    redactedCount += 1;
    categories.add('url_fragment_secret');
  }

  let url = parsed.toString();
  let truncated = false;
  if (url.length > MAX_SHARE_URL_LENGTH) {
    url = url.slice(0, MAX_SHARE_URL_LENGTH);
    truncated = true;
  }
  return { url, strippedParams, redactedCount, truncated };
}

/**
 * Sanitize an inbound OS share-sheet payload before routing to New Chat,
 * Watch Later, or Library. Strips tokens/secrets, removes hidden control/bidi
 * characters, and enforces Local Only (no external fetch).
 */
export function sanitizeSharePayload(input: SharePayloadInput): SanitizedSharePayload {
  const localOnly = input.localOnly !== false;
  const categories = new Set<string>();
  let redactedCount = 0;
  let truncated = false;

  const cleanTitleRaw = stripHiddenChars(input.title ?? '');
  if (cleanTitleRaw.removed > 0) {
    redactedCount += cleanTitleRaw.removed;
    categories.add('hidden_chars');
  }
  const titleRedacted = redactSecrets(cleanTitleRaw.value.trim(), categories);
  redactedCount += titleRedacted.count;
  let title = titleRedacted.value;
  if (title.length > MAX_WATCH_LATER_TITLE_LENGTH) {
    title = title.slice(0, MAX_WATCH_LATER_TITLE_LENGTH).trim();
    truncated = true;
  }

  const cleanTextRaw = stripHiddenChars(input.text ?? '');
  if (cleanTextRaw.removed > 0) {
    redactedCount += cleanTextRaw.removed;
    categories.add('hidden_chars');
  }
  const textRedacted = redactSecrets(cleanTextRaw.value.trim(), categories);
  redactedCount += textRedacted.count;
  let text = textRedacted.value;
  if (text.length > MAX_SHARE_TEXT_LENGTH) {
    text = text.slice(0, MAX_SHARE_TEXT_LENGTH).trim();
    truncated = true;
  }

  let url: string | null = null;
  let strippedQueryParams: string[] = [];
  if (input.url) {
    const cleanUrl = sanitizeShareUrl(input.url, categories);
    url = cleanUrl.url;
    strippedQueryParams = cleanUrl.strippedParams;
    redactedCount += cleanUrl.redactedCount;
    truncated = truncated || cleanUrl.truncated;
  }

  // Also ensure file_ref never retains full local absolute path prefixes.
  if (input.kind === 'file_ref' && text) {
    const basename = text.split(/[/\\]/).filter(Boolean).at(-1) ?? text;
    if (basename !== text) {
      text = basename;
      categories.add('full_path');
      redactedCount += 1;
    }
  }

  if (!title) {
    if (url) {
      try {
        title = new URL(url).hostname;
      } catch {
        title = 'Shared link';
      }
    } else if (input.kind === 'file_ref' && text) {
      title = text.slice(0, MAX_WATCH_LATER_TITLE_LENGTH);
    } else {
      title = 'Shared item';
    }
  }

  return {
    kind: input.kind,
    title,
    text,
    url,
    localOnly,
    allowExternalFetch: !localOnly,
    redactedCount,
    redactedCategories: [...categories].sort(),
    strippedQueryParams,
    truncated,
  };
}

export interface WatchLaterItem {
  id: string;
  kind: ShareSourceKind;
  title: string;
  url: string | null;
  addedAt: string;
  localOnly: boolean;
}

/**
 * Add a sanitized share payload to the Watch Later queue.
 * Never stores chat transcripts, raw text bodies, or secrets.
 */
export function addWatchLaterItem(
  existing: readonly WatchLaterItem[],
  payload: SanitizedSharePayload,
  nowIso: string = new Date().toISOString(),
): WatchLaterItem[] {
  const dedupeKey = payload.url ? `url:${payload.url}` : `title:${payload.kind}:${payload.title.toLowerCase()}`;
  const filtered = existing.filter((item) => {
    const existingKey = item.url ? `url:${item.url}` : `title:${item.kind}:${item.title.toLowerCase()}`;
    return existingKey !== dedupeKey;
  });
  const next: WatchLaterItem = {
    id: `wl_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 7)}`,
    kind: payload.kind,
    title: payload.title.slice(0, MAX_WATCH_LATER_TITLE_LENGTH),
    url: payload.url,
    addedAt: nowIso,
    localOnly: payload.localOnly,
  };
  return [next, ...filtered].slice(0, MAX_WATCH_LATER_ITEMS);
}

export function removeWatchLaterItem(
  existing: readonly WatchLaterItem[],
  id: string,
): WatchLaterItem[] {
  return existing.filter((item) => item.id !== id);
}

export function clearWatchLater(): WatchLaterItem[] {
  return [];
}

/** Safely parse persisted Watch Later items from localStorage JSON. */
export function parseWatchLaterStorage(raw: string | null): WatchLaterItem[] {
  if (!raw) return [];
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const safe: WatchLaterItem[] = [];
    for (const entry of parsed) {
      if (!entry || typeof entry !== 'object') continue;
      const item = entry as Partial<WatchLaterItem>;
      if (
        typeof item.id === 'string' &&
        (item.kind === 'text' || item.kind === 'url' || item.kind === 'file_ref') &&
        typeof item.title === 'string' &&
        item.title.trim().length > 0 &&
        (item.url === null || typeof item.url === 'string') &&
        typeof item.addedAt === 'string' &&
        typeof item.localOnly === 'boolean'
      ) {
        safe.push({
          id: item.id,
          kind: item.kind,
          title: item.title.slice(0, MAX_WATCH_LATER_TITLE_LENGTH),
          url: item.url,
          addedAt: item.addedAt,
          localOnly: item.localOnly,
        });
      }
      if (safe.length >= MAX_WATCH_LATER_ITEMS) break;
    }
    return safe;
  } catch {
    return [];
  }
}

export interface NotificationActionContract {
  id: NotificationActionId;
  label: string;
  requiredScope: DeviceScope;
  endpoint: string;
  requiresExactHash: boolean;
  requiresSingleUseCode: boolean;
  allowsSecretsInPayload: false;
  notes: string;
}

export const NOTIFICATION_ACTION_CONTRACTS: readonly NotificationActionContract[] = [
  {
    id: 'approve_exact_hash',
    label: 'Approve (exact hash)',
    requiredScope: 'approve_only',
    endpoint: 'POST /api/phone/approvals/{id}/decide',
    requiresExactHash: true,
    requiresSingleUseCode: true,
    allowsSecretsInPayload: false,
    notes: 'Binds payload_hash and single-use code. OpenSpec or truncated cards must still be approved on this computer.',
  },
  {
    id: 'deny',
    label: 'Deny',
    requiredScope: 'approve_only',
    endpoint: 'POST /api/phone/approvals/{id}/decide',
    requiresExactHash: true,
    requiresSingleUseCode: true,
    allowsSecretsInPayload: false,
    notes: 'Denies any pending approval card using exact payload_hash binding.',
  },
  {
    id: 'quick_reply',
    label: 'Quick reply',
    requiredScope: 'share_capture',
    endpoint: 'POST /api/inbox/lanes (read) -> opens chat composer',
    requiresExactHash: false,
    requiresSingleUseCode: false,
    allowsSecretsInPayload: false,
    notes: 'Opens the phone composer instead of sending unreviewed text from a locked notification shade.',
  },
] as const;

export interface PushPayloadValidation {
  ok: boolean;
  reason?: string;
}

const FORBIDDEN_PUSH_FIELDS = new Set([
  'code',
  'approval_code',
  'token',
  'secret',
  'password',
  'api_key',
  'transcript',
  'messages',
  'prompt',
  'full_path',
]);

/** Validate that a push notification payload carries no secrets, codes, or transcripts. */
export function validateNotificationPayload(payload: Record<string, unknown>): PushPayloadValidation {
  for (const key of Object.keys(payload)) {
    const lower = key.toLowerCase();
    if (FORBIDDEN_PUSH_FIELDS.has(lower)) {
      return { ok: false, reason: `Push payload must not include "${key}".` };
    }
    const value = payload[key];
    if (typeof value === 'string' && looksLikeSecretValue(value)) {
      return { ok: false, reason: `Push payload field "${key}" appears to contain a secret.` };
    }
  }
  return { ok: true };
}
