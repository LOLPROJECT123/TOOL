// Pure TypeScript helpers for Mobile OS integration (#141).
// No React/DOM imports so this module runs directly under `node --test`.

/**
 * Real gateway scopes:
 * - `read_approvals`: phone device token scope for `GET /api/phone/approvals`
 * - `decide_approvals`: phone device token scope for `POST /api/phone/approvals/{id}/decide`
 * - `owner_session`: full owner session (required for `/api/inbox/lanes`, chat, share capture, Watch Later)
 */
export type DeviceScope = 'read_approvals' | 'decide_approvals' | 'owner_session';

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
    requiredScope: 'owner_session',
    iosSurface: 'App Intent (Siri / Shortcuts / Action Button)',
    androidSurface: 'Static Shortcut / Quick Settings Tile',
    allowedParams: ['privacy'],
  },
  {
    action: 'approve_pending',
    title: 'Approve Pending',
    description: 'Review pending exact-hash approval cards waiting on you.',
    uriTemplate: 'harness://intent/approve_pending',
    requiredScope: 'read_approvals',
    iosSurface: 'App Intent / Widget Tap',
    androidSurface: 'Static Shortcut / Notification Tap',
    allowedParams: ['card_id'],
  },
  {
    action: 'share_to_harness',
    title: 'Share to Harness',
    description: 'Pass a sanitized text snippet, link, or file reference from the OS share sheet.',
    uriTemplate: 'harness://intent/share_to_harness?kind=url',
    requiredScope: 'owner_session',
    iosSurface: 'Share Extension (planned Xcode target)',
    androidSurface: 'ACTION_SEND Share Target',
    allowedParams: ['kind', 'privacy'],
  },
  {
    action: 'watch_later',
    title: 'Watch Later',
    description: 'Save a sanitized link or short note reference to your device queue.',
    uriTemplate: 'harness://intent/watch_later?kind=url',
    requiredScope: 'owner_session',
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
  /** Deep links never mutate gateway or app state without explicit user confirmation. */
  autoExecute: false;
}

export interface RejectedIntentUri {
  ok: false;
  reason: string;
}

export type IntentParseResult = ParsedIntentUri | RejectedIntentUri;

/** Query/fragment parameter names that must never appear in a deep-link or shared URL. */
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
  'pair',
  'pairing_code',
]);

const SECRET_VALUE_PATTERNS: ReadonlyArray<{ label: string; regex: RegExp }> = [
  { label: 'bearer_token', regex: /\bBearer\s+[A-Za-z0-9._~+/=-]{8,}/gi },
  { label: 'harness_token', regex: /\bh(?:po|pd|pa)_[A-Za-z0-9_-]{16,}\b/g },
  { label: 'github_pat', regex: /\bgithub_pat_[A-Za-z0-9_]{20,}/g },
  { label: 'pem_private_key', regex: /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/g },
  { label: 'api_key', regex: /\b(?:sk|pk|rk|ak|ghp|gho|ghu|ghs|glpat|xoxb|xoxp|xoxa)[_-][A-Za-z0-9_-]{12,}/g },
  { label: 'aws_key', regex: /\bAKIA[0-9A-Z]{16}\b/g },
  { label: 'jwt', regex: /\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b/g },
  {
    label: 'key_value_secret',
    regex: /\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|id[_-]?token|refresh[_-]?token|session[_-]?token|client[_-]?secret|password|passwd|approval[_-]?code|pairing[_-]?code|pair|token|code|secret)\s*[:=]\s*[^\s&;,]{4,}/gi,
  },
];

/**
 * Invisible bidi, zero-width, control, variation selector, filler, and tag characters
 * aligned with `gateway/src/api/phone.rs` (`hides_text`).
 */
// oxlint-disable-next-line eslint(no-control-regex)
const HIDDEN_TEXT_CLASS = '[\\u0000-\\u0008\\u000B\\u000C\\u000E-\\u001F\\u007F-\\u009F\\u00AD\\u034F\\u061C\\u115F-\\u1160\\u17B4-\\u17B5\\u180B-\\u180F\\u200B-\\u200F\\u2028-\\u202E\\u2060-\\u206F\\u3164\\uFE00-\\uFE0F\\uFEFF\\uFFA0\\uFFF9-\\uFFFC\\u{E0000}-\\u{E0FFF}]';
const HIDDEN_TEXT_TEST_REGEX = new RegExp(HIDDEN_TEXT_CLASS, 'u');
const HIDDEN_TEXT_REPLACE_REGEX = new RegExp(HIDDEN_TEXT_CLASS, 'gu');

/** Absolute filesystem paths (Windows, POSIX common roots, file://) that must not leak on phone/push. */
const ABSOLUTE_PATH_REGEX = /(?:file:\/\/[^\s"'<>]+|[A-Za-z]:\\(?:[^\\/:*?"<>|\r\n\s]+\\?)+|\/(?:Users|home|var|private|storage|sdcard)(?:\/[^\s"'<>]+)+)/gi;
const ABSOLUTE_PATH_TEST_REGEX = /(?:file:\/\/[^\s"'<>]+|[A-Za-z]:\\(?:[^\\/:*?"<>|\r\n\s]+\\?)+|\/(?:Users|home|var|private|storage|sdcard)(?:\/[^\s"'<>]+)+)/i;

const MAX_URI_LENGTH = 512;
const MAX_SHARE_TEXT_LENGTH = 1000;
const MAX_SHARE_URL_LENGTH = 512;
const MAX_WATCH_LATER_ITEMS = 50;
const MAX_WATCH_LATER_TITLE_LENGTH = 120;
const MAX_PUSH_DEPTH = 6;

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
    lower.includes('signature') ||
    lower.includes('pairing')
  ) {
    return true;
  }
  return false;
}

function safeDecode(input: string): string {
  try {
    return decodeURIComponent(input);
  } catch {
    return input;
  }
}

/**
 * Parse and validate a `harness://intent/<action>` deep-link URI.
 * Strictly rejects non-`harness://` schemes, userinfo, ports, fragments,
 * control/hidden characters, internal whitespace, path traversal, duplicate
 * query parameters, unknown actions, disallowed parameters, and anything
 * resembling a token or secret. Always returns `autoExecute: false`.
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
  if (/[\t\n\r\s]/.test(trimmed)) {
    return { ok: false, reason: 'URI must not contain tabs, newlines, or whitespace.' };
  }
  if (HIDDEN_TEXT_TEST_REGEX.test(trimmed)) {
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
  const seenKeys = new Set<string>();

  for (const [key, value] of parsed.searchParams.entries()) {
    if (seenKeys.has(key)) {
      return { ok: false, reason: `Duplicate query parameter "${key}" is not allowed.` };
    }
    seenKeys.add(key);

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
    autoExecute: false,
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

/** Return true when the device's granted scopes include the required scope (or `owner_session`). */
export function hasRequiredScope(grantedScopes: readonly DeviceScope[], required: DeviceScope): boolean {
  return grantedScopes.includes('owner_session') || grantedScopes.includes(required);
}

export interface SanitizedSharePayload {
  kind: ShareSourceKind;
  title: string;
  text: string;
  url: string | null;
  localOnly: boolean;
  allowExternalFetch: boolean;
  sourceTrust: 'untrusted_share';
  autoSubmit: false;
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
  const value = input.replace(HIDDEN_TEXT_REPLACE_REGEX, () => {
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

function redactAbsolutePaths(
  input: string,
  categories: Set<string>,
): { value: string; count: number } {
  let count = 0;
  ABSOLUTE_PATH_REGEX.lastIndex = 0;
  const value = input.replace(ABSOLUTE_PATH_REGEX, (match) => {
    count += 1;
    categories.add('full_path');
    const basename = match.replace(/^file:\/\//i, '').split(/[/\\]/).filter(Boolean).at(-1);
    return basename || '[PATH]';
  });
  return { value, count };
}

function sanitizeShareUrl(
  rawUrl: string,
  categories: Set<string>,
): { url: string | null; strippedParams: string[]; redactedCount: number; truncated: boolean } {
  const hidden = stripHiddenChars(rawUrl);
  let redactedCount = hidden.removed;
  if (hidden.removed > 0) {
    categories.add('hidden_chars');
  }
  const trimmed = hidden.value.trim();
  if (!trimmed) {
    return { url: null, strippedParams: [], redactedCount, truncated: false };
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { url: null, strippedParams: [], redactedCount, truncated: false };
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    categories.add('unsafe_scheme');
    return { url: null, strippedParams: [], redactedCount: redactedCount + 1, truncated: false };
  }

  if (parsed.username || parsed.password) {
    parsed.username = '';
    parsed.password = '';
    redactedCount += 1;
    categories.add('url_userinfo');
  }

  if (looksLikeSecretValue(parsed.pathname) || looksLikeSecretValue(safeDecode(parsed.pathname))) {
    categories.add('url_path_secret');
    return { url: null, strippedParams: [], redactedCount: redactedCount + 1, truncated: false };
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

  if (parsed.hash) {
    const rawHash = parsed.hash.slice(1);
    let dropHash = looksLikeSecretValue(rawHash) || looksLikeSecretValue(safeDecode(rawHash));
    if (!dropHash) {
      const hashParams = new URLSearchParams(rawHash);
      for (const [key, value] of hashParams.entries()) {
        if (isForbiddenParamName(key) || looksLikeSecretValue(value)) {
          dropHash = true;
          break;
        }
      }
    }
    if (dropHash) {
      parsed.hash = '';
      redactedCount += 1;
      categories.add('url_fragment_secret');
    }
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
 * Watch Later, or Library. Strips tokens/secrets, removes hidden control/bidi/tag
 * characters, redacts absolute paths in both title and text, and enforces
 * `localOnly` and `sourceTrust: 'untrusted_share'`.
 */
export function sanitizeSharePayload(input: SharePayloadInput): SanitizedSharePayload {
  const localOnly = input.localOnly !== false;
  const categories = new Set<string>();
  let redactedCount = 0;
  let truncated = false;

  const cleanTitleHidden = stripHiddenChars(input.title ?? '');
  if (cleanTitleHidden.removed > 0) {
    redactedCount += cleanTitleHidden.removed;
    categories.add('hidden_chars');
  }
  const singleLineTitle = cleanTitleHidden.value.replace(/[\r\n\t]+/g, ' ').trim();
  const titlePath = redactAbsolutePaths(singleLineTitle, categories);
  redactedCount += titlePath.count;
  const titleRedacted = redactSecrets(titlePath.value, categories);
  redactedCount += titleRedacted.count;
  let title = titleRedacted.value;
  if (title.length > MAX_WATCH_LATER_TITLE_LENGTH) {
    title = title.slice(0, MAX_WATCH_LATER_TITLE_LENGTH).trim();
    truncated = true;
  }

  const cleanTextHidden = stripHiddenChars(input.text ?? '');
  if (cleanTextHidden.removed > 0) {
    redactedCount += cleanTextHidden.removed;
    categories.add('hidden_chars');
  }
  const textPath = redactAbsolutePaths(cleanTextHidden.value.trim(), categories);
  redactedCount += textPath.count;
  const textRedacted = redactSecrets(textPath.value, categories);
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

  // Ensure file_ref never retains any leftover directory prefix.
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
    sourceTrust: 'untrusted_share',
    autoSubmit: false,
    redactedCount,
    redactedCategories: [...categories].sort(),
    strippedQueryParams,
    truncated,
  };
}

/**
 * Wrap a sanitized share payload inside `<untrusted_shared_content>` tags for
 * composer prefill only (never auto-submitted). Any closing tag inside the
 * untrusted payload is neutralized so prompt framing cannot break out.
 */
export function formatUntrustedShareForComposer(payload: SanitizedSharePayload): string {
  const neutralize = (value: string): string =>
    value.replace(/<\/?\s*untrusted_shared_content\s*>/gi, '[escaped_tag]');
  const parts: string[] = [`Title: ${neutralize(payload.title)}`];
  if (payload.url) parts.push(`URL: ${neutralize(payload.url)}`);
  if (payload.text) parts.push(neutralize(payload.text));
  return `<untrusted_shared_content>\n${parts.join('\n')}\n</untrusted_shared_content>`;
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

/**
 * Safely parse and re-sanitize persisted Watch Later items from localStorage JSON.
 * Drops non-`http(s):` URLs, strips secrets/hidden chars/paths, and enforces bounds.
 */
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
        const resanitized = sanitizeSharePayload({
          kind: item.kind,
          title: item.title,
          url: item.url ?? undefined,
          localOnly: item.localOnly,
        });
        safe.push({
          id: item.id,
          kind: item.kind,
          title: resanitized.title,
          url: resanitized.url,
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
  autoExecuteFromIntent: false;
  requiresUnlockedForeground: true;
  requiresUserConfirmation: true;
  allowsSecretsInPayload: false;
  notes: string;
}

export const NOTIFICATION_ACTION_CONTRACTS: readonly NotificationActionContract[] = [
  {
    id: 'approve_exact_hash',
    label: 'Approve (exact hash)',
    requiredScope: 'decide_approvals',
    endpoint: 'POST /api/phone/approvals/{id}/decide',
    requiresExactHash: true,
    requiresSingleUseCode: true,
    autoExecuteFromIntent: false,
    requiresUnlockedForeground: true,
    requiresUserConfirmation: true,
    allowsSecretsInPayload: false,
    notes: 'Requires unlocked foreground confirmation with both exact payload_hash and single-use code (read_approvals to view card, decide_approvals to decide, or owner_session). OpenSpec or truncated cards must be approved on this computer.',
  },
  {
    id: 'deny',
    label: 'Deny',
    requiredScope: 'decide_approvals',
    endpoint: 'POST /api/phone/approvals/{id}/decide',
    requiresExactHash: true,
    requiresSingleUseCode: true,
    autoExecuteFromIntent: false,
    requiresUnlockedForeground: true,
    requiresUserConfirmation: true,
    allowsSecretsInPayload: false,
    notes: 'Requires unlocked foreground confirmation with exact payload_hash and single-use code (decide_approvals or owner_session).',
  },
  {
    id: 'quick_reply',
    label: 'Quick reply',
    requiredScope: 'owner_session',
    endpoint: 'GET /api/inbox/lanes -> opens chat composer',
    requiresExactHash: false,
    requiresSingleUseCode: false,
    autoExecuteFromIntent: false,
    requiresUnlockedForeground: true,
    requiresUserConfirmation: true,
    allowsSecretsInPayload: false,
    notes: 'Opens the phone composer in the unlocked foreground instead of sending unreviewed text from a lock screen. Requires owner_session.',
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
  'pair',
  'pairing_code',
]);

function validatePushValue(value: unknown, path: string, depth: number): PushPayloadValidation {
  if (depth > MAX_PUSH_DEPTH) {
    return { ok: false, reason: `Push payload nesting exceeds max depth at "${path}".` };
  }
  if (typeof value === 'string') {
    if (HIDDEN_TEXT_TEST_REGEX.test(value)) {
      return { ok: false, reason: `Push payload field "${path}" contains hidden or control characters.` };
    }
    if (looksLikeSecretValue(value)) {
      return { ok: false, reason: `Push payload field "${path}" appears to contain a secret.` };
    }
    if (ABSOLUTE_PATH_TEST_REGEX.test(value)) {
      return { ok: false, reason: `Push payload field "${path}" must not contain an absolute file path.` };
    }
    return { ok: true };
  }
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i += 1) {
      const check = validatePushValue(value[i], `${path}[${i}]`, depth + 1);
      if (!check.ok) return check;
    }
    return { ok: true };
  }
  if (value && typeof value === 'object') {
    for (const [key, nested] of Object.entries(value as Record<string, unknown>)) {
      const lower = key.toLowerCase();
      if (FORBIDDEN_PUSH_FIELDS.has(lower) || isForbiddenParamName(key)) {
        return { ok: false, reason: `Push payload must not include "${key}".` };
      }
      const nextPath = path ? `${path}.${key}` : key;
      const check = validatePushValue(nested, nextPath, depth + 1);
      if (!check.ok) return check;
    }
  }
  return { ok: true };
}

/**
 * Recursively validate that a push notification payload carries no secrets,
 * approval codes, hidden/bidi chars, absolute file paths, or transcripts.
 */
export function validateNotificationPayload(payload: Record<string, unknown>): PushPayloadValidation {
  return validatePushValue(payload, '', 0);
}
