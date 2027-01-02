// Pure TypeScript helpers for Mobile OS integration (#141).
// No React/DOM imports so this module runs directly under `node --test`.

/**
 * Scope posture for planned OS entry points:
 * - `read_approvals`: existing phone pairing scope for reading pending approvals.
 * - `decide_approvals`: existing phone pairing scope for submitting approve/deny
 *   (still requires the single-use code shown only on the computer).
 * - `needs_new_scope`: NOT supported by current phone pairing. Requires a new,
 *   narrow scope decided separately; the owner's sign-in is never stored on a phone.
 */
export type DeviceScope = 'read_approvals' | 'decide_approvals' | 'needs_new_scope';

export type IntentAction =
  | 'quick_ask'
  | 'approve_pending'
  | 'share_to_harness'
  | 'watch_later';

export type NotificationActionId = 'approve_exact_hash' | 'deny' | 'quick_reply';

export type ShareSourceKind = 'text' | 'url' | 'file_ref';

export interface PlatformWiringEntry {
  androidWired: boolean;
  iosWired: boolean;
  wired: boolean;
}

/** Honest wiring status synced with `mobile-shell/manifest.json`. */
export const PLATFORM_WIRING_STATUS: Readonly<{
  widget: PlatformWiringEntry;
  notificationAction: PlatformWiringEntry;
  androidShortcut: PlatformWiringEntry;
  androidTile: PlatformWiringEntry;
  shareSheet: PlatformWiringEntry;
}> = {
  widget: { androidWired: true, iosWired: false, wired: false },
  notificationAction: { androidWired: true, iosWired: false, wired: false },
  androidShortcut: { androidWired: true, iosWired: false, wired: true },
  androidTile: { androidWired: true, iosWired: false, wired: true },
  shareSheet: { androidWired: true, iosWired: false, wired: false },
};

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
    requiredScope: 'needs_new_scope',
    iosSurface: 'App Intent (Siri / Shortcuts / Action Button)',
    androidSurface: 'Static Shortcut / Quick Settings Tile',
    allowedParams: ['privacy'],
  },
  {
    action: 'approve_pending',
    title: 'Approve Pending',
    description: 'Open the list of pending approval cards read fresh from your computer.',
    uriTemplate: 'harness://intent/approve_pending',
    requiredScope: 'read_approvals',
    iosSurface: 'App Intent / Widget Tap',
    androidSurface: 'Static Shortcut / Notification Tap',
    allowedParams: ['card_id'],
  },
  {
    action: 'share_to_harness',
    title: 'Share to Harness',
    description: 'Pass a cleaned text snippet, link, or file name from the OS share sheet for you to read before sending.',
    uriTemplate: 'harness://intent/share_to_harness?kind=url',
    requiredScope: 'needs_new_scope',
    iosSurface: 'Share Extension (planned Xcode target)',
    androidSurface: 'ACTION_SEND Share Target',
    allowedParams: ['kind', 'privacy'],
  },
  {
    action: 'watch_later',
    title: 'Watch Later',
    description: 'Save a cleaned link or short note to this phone only.',
    uriTemplate: 'harness://intent/watch_later?kind=url',
    requiredScope: 'needs_new_scope',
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
  /** Deep links never change anything without explicit confirmation from you. */
  autoExecute: false;
}

export interface RejectedIntentUri {
  ok: false;
  reason: string;
}

export type IntentParseResult = ParsedIntentUri | RejectedIntentUri;

/** Length caps applied BEFORE any pattern runs to prevent slow regex scans. */
export const MAX_URI_LENGTH = 512;
export const MAX_SHARE_TITLE_INPUT_LENGTH = 240;
export const MAX_SHARE_TEXT_INPUT_LENGTH = 2000;
export const MAX_SHARE_TEXT_LENGTH = 1000;
export const MAX_SHARE_URL_LENGTH = 512;
export const MAX_WATCH_LATER_ITEMS = 50;
export const MAX_WATCH_LATER_TITLE_LENGTH = 120;
export const MAX_PUSH_PAYLOAD_BYTES = 256;

/** Query/fragment parameter names that must never appear in a link. */
const FORBIDDEN_PARAM_NAMES = new Set([
  'token',
  'auth',
  'authorization',
  'access_token',
  'refresh_token',
  'id_token',
  'api_key',
  'apikey',
  'access_key',
  'accesskey',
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
  'session_id',
  'ticket',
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

/** Common tracking parameters stripped from shared links. */
const TRACKING_PARAM_NAMES = new Set([
  'fbclid',
  'gclid',
  'igshid',
  'si',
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
    label: 'json_secret',
    regex: /"(?:api[_-]?key|access[_-]?key|access[_-]?token|auth[_-]?token|id[_-]?token|refresh[_-]?token|session[_-]?token|session[_-]?id|session|ticket|client[_-]?secret|password|passwd|approval[_-]?code|pairing[_-]?code|pair|token|code|secret)"\s*:\s*"[^"]{3,}"/gi,
  },
  {
    label: 'key_value_secret',
    regex: /\b(?:api[_-]?key|access[_-]?key|access[_-]?token|auth[_-]?token|id[_-]?token|refresh[_-]?token|session[_-]?token|session[_-]?id|session|ticket|client[_-]?secret|password|passwd|approval[_-]?code|pairing[_-]?code|pair|token|code|secret)\s*[:=]\s*[^\s&;,"']{3,}/gi,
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

/**
 * Filesystem paths removed from shared text and titles:
 * - `file://...`
 * - Network shares (`\\server\share\...`)
 * - Windows drive paths with optional spaces and single/doubled backslashes (`C:\Users\My Name\doc.txt`, `C:\\Users\\a\\b`)
 * - Unix system and home paths (`/Users/...`, `/home/...`, `/var/...`, `/private/...`, `/etc/...`, `/opt/...`, `/tmp/...`, `/usr/...`, `/root/...`, `/storage/...`, `/sdcard/...`)
 */
const ABSOLUTE_PATH_PATTERNS: readonly RegExp[] = [
  /file:\/\/[^\s"'<>]+/gi,
  /\\\\[A-Za-z0-9._-]+\\[A-Za-z0-9._$-]+(?:\\[^\\\r\n"'<>:*?|\s]+)*/g,
  /[A-Za-z]:\\{1,2}(?:[^\\/:*?"<>|\r\n]+\\{1,2})+[^\\/:*?"<>|\r\n\s,;]*/g,
  /\/(?:Users|home|var|private|etc|opt|tmp|usr|root|storage|sdcard)(?:\/[^/\s"'<>]+)+/gi,
];

const DEFINITION_BY_ACTION = new Map<string, IntentDefinition>(
  INTENT_DEFINITIONS.map((d) => [d.action, d]),
);

const SAFE_ID_REGEX = /^[A-Za-z0-9_-]{1,64}$/;
const ALLOWED_KINDS = new Set<string>(['text', 'url', 'file_ref']);
/** A link or shared item may only ask for `local_only`, never for less. */
const ALLOWED_PRIVACY = new Set<string>(['local_only']);
const ALLOWED_PUSH_KINDS = new Set<string>(['approval_waiting', 'inbox_update', 'reminder']);
const ALLOWED_PUSH_KEYS = new Set<string>(['kind', 'card_id', 'count']);

export function isNonNegativeWholeNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0;
}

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
    lower.includes('access_key') ||
    lower.includes('accesskey') ||
    lower.includes('credential') ||
    lower.includes('cookie') ||
    lower.includes('signature') ||
    lower.includes('pairing') ||
    lower.includes('session') ||
    lower.includes('ticket')
  ) {
    return true;
  }
  return false;
}

function isTrackingParamName(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.startsWith('utm_') || TRACKING_PARAM_NAMES.has(lower);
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
 * Enforces length cap first, rejects non-`harness://` schemes, userinfo, ports,
 * fragments, control/hidden/tag characters, internal whitespace, path traversal,
 * duplicate query keys, unknown parameters, any `privacy` value other than
 * `local_only`, secrets, and non-normal forms (trimmed input must match the
 * normalized URI exactly). Always returns `autoExecute: false`.
 */
export function parseIntentUri(raw: string): IntentParseResult {
  if (typeof raw !== 'string') {
    return { ok: false, reason: 'Link must be text.' };
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, reason: 'Link is empty.' };
  }
  if (trimmed.length > MAX_URI_LENGTH) {
    return { ok: false, reason: 'Link is too long.' };
  }
  if (/[\t\n\r\s]/.test(trimmed)) {
    return { ok: false, reason: 'Link must not contain spaces, tabs, or new lines.' };
  }
  if (HIDDEN_TEXT_TEST_REGEX.test(trimmed)) {
    return { ok: false, reason: 'Link contains hidden characters.' };
  }
  if (!/^harness:\/\//i.test(trimmed)) {
    return { ok: false, reason: 'Only harness:// links are allowed.' };
  }
  if (trimmed.includes('#')) {
    return { ok: false, reason: 'Link fragments (#...) are not allowed.' };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, reason: 'Link could not be read.' };
  }

  if (parsed.protocol !== 'harness:') {
    return { ok: false, reason: 'Only harness:// links are allowed.' };
  }
  if (parsed.username || parsed.password) {
    return { ok: false, reason: 'Sign-in details are not allowed in links.' };
  }
  if (parsed.port) {
    return { ok: false, reason: 'Port numbers are not allowed in links.' };
  }
  if (parsed.hostname.toLowerCase() !== 'intent') {
    return { ok: false, reason: 'Link host must be "intent".' };
  }

  const rawPath = parsed.pathname;
  if (rawPath.includes('..') || rawPath.includes('\\')) {
    return { ok: false, reason: 'Path traversal is not allowed in links.' };
  }
  const segments = rawPath.split('/').filter(Boolean);
  if (segments.length !== 1) {
    return { ok: false, reason: 'Link path must be harness://intent/<action>.' };
  }

  const action = segments[0].toLowerCase();
  const definition = DEFINITION_BY_ACTION.get(action);
  if (!definition) {
    return { ok: false, reason: `Unknown action: "${segments[0]}".` };
  }

  const params: Record<string, string> = {};
  const allowedSet = new Set(definition.allowedParams);
  const seenKeys = new Set<string>();

  for (const [key, value] of parsed.searchParams.entries()) {
    if (seenKeys.has(key)) {
      return { ok: false, reason: `Parameter "${key}" appears more than once.` };
    }
    seenKeys.add(key);

    if (isForbiddenParamName(key)) {
      return { ok: false, reason: `Parameter "${key}" is not allowed: sign-in details cannot go in a link.` };
    }
    if (looksLikeSecretValue(value)) {
      return { ok: false, reason: `Parameter "${key}" looks like a secret.` };
    }
    if (!allowedSet.has(key)) {
      return { ok: false, reason: `Parameter "${key}" is not allowed for this action.` };
    }
    if (key === 'card_id' && !SAFE_ID_REGEX.test(value)) {
      return { ok: false, reason: 'card_id may only contain letters, numbers, dashes, or underscores.' };
    }
    if (key === 'kind' && !ALLOWED_KINDS.has(value)) {
      return { ok: false, reason: 'kind must be text, url, or file_ref.' };
    }
    if (key === 'privacy' && !ALLOWED_PRIVACY.has(value)) {
      return { ok: false, reason: 'A link may only ask for local_only privacy.' };
    }
    params[key] = value;
  }

  const sortedParams = new URLSearchParams();
  for (const key of Object.keys(params).sort()) {
    sortedParams.set(key, params[key]);
  }
  const query = sortedParams.toString();
  const normalizedUri = query
    ? `harness://intent/${definition.action}?${query}`
    : `harness://intent/${definition.action}`;

  // Accept only canonical normal form (no extra encoding, casing, or trailing slashes).
  if (trimmed !== normalizedUri) {
    return { ok: false, reason: 'Link is not in its normal form.' };
  }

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

/** Return true only when granted scopes include the required scope. */
export function hasRequiredScope(grantedScopes: readonly DeviceScope[], required: DeviceScope): boolean {
  if (required === 'needs_new_scope') return false;
  return grantedScopes.includes(required);
}

export interface SanitizedSharePayload {
  kind: ShareSourceKind;
  title: string;
  text: string;
  url: string | null;
  urlRefused: boolean;
  localOnly: true;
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
  let value = input;
  let count = 0;
  for (const pattern of ABSOLUTE_PATH_PATTERNS) {
    pattern.lastIndex = 0;
    value = value.replace(pattern, (match) => {
      count += 1;
      categories.add('full_path');
      const cleaned = match.replace(/^file:\/\//i, '').replace(/\\+/g, '/');
      const basename = cleaned.split('/').filter(Boolean).at(-1);
      return basename || '[PATH]';
    });
  }
  return { value, count };
}

function sanitizeShareUrl(
  rawUrl: string,
  categories: Set<string>,
): { url: string | null; urlRefused: boolean; strippedParams: string[]; redactedCount: number } {
  const rawTrimmed = rawUrl.trim();
  if (!rawTrimmed) {
    return { url: null, urlRefused: false, strippedParams: [], redactedCount: 0 };
  }
  // Refuse overly long links BEFORE running any regex or URL parser.
  if (rawTrimmed.length > MAX_SHARE_URL_LENGTH) {
    categories.add('url_too_long');
    return { url: null, urlRefused: true, strippedParams: [], redactedCount: 0 };
  }

  const hidden = stripHiddenChars(rawTrimmed);
  let redactedCount = hidden.removed;
  if (hidden.removed > 0) {
    categories.add('hidden_chars');
  }
  const trimmed = hidden.value.trim();
  if (!trimmed) {
    return { url: null, urlRefused: false, strippedParams: [], redactedCount };
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { url: null, urlRefused: true, strippedParams: [], redactedCount };
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    categories.add('unsafe_scheme');
    return { url: null, urlRefused: true, strippedParams: [], redactedCount: redactedCount + 1 };
  }

  if (parsed.username || parsed.password) {
    parsed.username = '';
    parsed.password = '';
    redactedCount += 1;
    categories.add('url_userinfo');
  }

  if (looksLikeSecretValue(parsed.pathname) || looksLikeSecretValue(safeDecode(parsed.pathname))) {
    categories.add('url_path_secret');
    return { url: null, urlRefused: true, strippedParams: [], redactedCount: redactedCount + 1 };
  }

  const strippedParams: string[] = [];
  for (const [key, value] of [...parsed.searchParams.entries()]) {
    if (isForbiddenParamName(key) || isForbiddenParamName(value) || looksLikeSecretValue(value)) {
      parsed.searchParams.delete(key);
      strippedParams.push(key);
      redactedCount += 1;
      categories.add('url_secret_param');
    } else if (isTrackingParamName(key)) {
      parsed.searchParams.delete(key);
      strippedParams.push(key);
      redactedCount += 1;
      categories.add('tracking_param');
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

  const finalUrl = parsed.toString();
  if (finalUrl.length > MAX_SHARE_URL_LENGTH) {
    categories.add('url_too_long');
    return { url: null, urlRefused: true, strippedParams, redactedCount };
  }
  return { url: finalUrl, urlRefused: false, strippedParams, redactedCount };
}

/**
 * Clean an inbound share-sheet item.
 * - Cuts `title` and `text` to fixed bounds BEFORE any regex runs.
 * - Refuses links longer than `MAX_SHARE_URL_LENGTH` instead of cutting them.
 * - Always keeps `localOnly: true` and `sourceTrust: 'untrusted_share'`.
 * - Removes known token shapes, tracking params, hidden characters, and full paths.
 * - A shared link is never fetched by itself.
 */
export function sanitizeSharePayload(input: SharePayloadInput): SanitizedSharePayload {
  const categories = new Set<string>();
  let redactedCount = 0;
  let truncated = false;

  // Lengths first: slice BEFORE any regex runs.
  let rawTitle = typeof input.title === 'string' ? input.title : '';
  if (rawTitle.length > MAX_SHARE_TITLE_INPUT_LENGTH) {
    rawTitle = rawTitle.slice(0, MAX_SHARE_TITLE_INPUT_LENGTH);
    truncated = true;
  }
  let rawText = typeof input.text === 'string' ? input.text : '';
  if (rawText.length > MAX_SHARE_TEXT_INPUT_LENGTH) {
    rawText = rawText.slice(0, MAX_SHARE_TEXT_INPUT_LENGTH);
    truncated = true;
  }

  const cleanTitleHidden = stripHiddenChars(rawTitle);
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

  const cleanTextHidden = stripHiddenChars(rawText);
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
  let urlRefused = false;
  let strippedQueryParams: string[] = [];
  if (typeof input.url === 'string' && input.url.length > 0) {
    const cleanUrl = sanitizeShareUrl(input.url, categories);
    url = cleanUrl.url;
    urlRefused = cleanUrl.urlRefused;
    strippedQueryParams = cleanUrl.strippedParams;
    redactedCount += cleanUrl.redactedCount;
  }

  // Ensure file_ref never retains any leftover directory prefix.
  if (input.kind === 'file_ref' && text) {
    const basename = text.replace(/\\+/g, '/').split('/').filter(Boolean).at(-1) ?? text;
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
    } else if (text) {
      // Preserve a text share's cleaned text as its short Watch Later label when no title was given.
      const firstLine = text.replace(/[\r\n\t]+/g, ' ').trim();
      title = firstLine.slice(0, MAX_WATCH_LATER_TITLE_LENGTH);
    } else {
      title = 'Shared item';
    }
  }

  return {
    kind: input.kind,
    title,
    text,
    url,
    urlRefused,
    localOnly: true,
    sourceTrust: 'untrusted_share',
    autoSubmit: false,
    redactedCount,
    redactedCategories: [...categories].sort(),
    strippedQueryParams,
    truncated,
  };
}

/**
 * Wrap a cleaned share payload inside `<untrusted_shared_content>` tags for
 * composer prefill only (never auto-sent). Any closing or opening tag inside
 * the payload is neutralized so framing cannot break out.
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
  localOnly: true;
}

/**
 * Add a cleaned item to the Watch Later queue on this phone only.
 * Only `id`, `kind`, `title`, `url`, `addedAt`, and `localOnly` are stored —
 * never a separate raw text body or chat transcript.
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
    localOnly: true,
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
 * Safely read and re-clean Watch Later items from localStorage JSON.
 * Drops non-`http(s):` URLs, removes known token shapes/hidden chars/paths,
 * and caps length and count.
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
        typeof item.addedAt === 'string'
      ) {
        const resanitized = sanitizeSharePayload({
          kind: item.kind,
          title: item.title,
          url: item.url ?? undefined,
        });
        safe.push({
          id: item.id,
          kind: item.kind,
          title: resanitized.title,
          url: resanitized.url,
          addedAt: item.addedAt,
          localOnly: true,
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
  description: string;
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
    label: 'Approve',
    requiredScope: 'decide_approvals',
    description: 'Opens the app to review the card freshly read from your computer.',
    requiresExactHash: true,
    requiresSingleUseCode: true,
    autoExecuteFromIntent: false,
    requiresUnlockedForeground: true,
    requiresUserConfirmation: true,
    allowsSecretsInPayload: false,
    notes: 'The approval code is shown only on your computer, so a notification cannot finish an approval by itself. Card text and fingerprint always come from the list just read from your computer, never from the notification.',
  },
  {
    id: 'deny',
    label: 'Deny',
    requiredScope: 'decide_approvals',
    description: 'Opens the app so you can confirm denying the card.',
    requiresExactHash: true,
    requiresSingleUseCode: true,
    autoExecuteFromIntent: false,
    requiresUnlockedForeground: true,
    requiresUserConfirmation: true,
    allowsSecretsInPayload: false,
    notes: 'No receiver or background service decides anything. If the card id is unknown, the full list opens.',
  },
  {
    id: 'quick_reply',
    label: 'Quick reply',
    requiredScope: 'needs_new_scope',
    description: 'Would open the reply box after you unlock your phone.',
    requiresExactHash: false,
    requiresSingleUseCode: false,
    autoExecuteFromIntent: false,
    requiresUnlockedForeground: true,
    requiresUserConfirmation: true,
    allowsSecretsInPayload: false,
    notes: 'Needs a new, narrow phone scope decided separately. The owner sign-in is never stored on a phone.',
  },
] as const;

export interface PushPayloadValidation {
  ok: boolean;
  reason?: string;
}

/**
 * Allowlist validator for push notification payloads.
 * Only allows:
 * - `kind`: one of `approval_waiting`, `inbox_update`, `reminder`
 * - `card_id` (optional): `^[A-Za-z0-9_-]{1,64}$`
 * - `count` (optional): whole number >= 0
 * Total serialized JSON size must be <= `MAX_PUSH_PAYLOAD_BYTES` (256 bytes).
 */
export function validateNotificationPayload(payload: unknown): PushPayloadValidation {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    return { ok: false, reason: 'Push payload must be a plain object.' };
  }

  let serialized: string;
  try {
    serialized = JSON.stringify(payload);
  } catch {
    return { ok: false, reason: 'Push payload could not be serialized.' };
  }
  if (serialized.length > MAX_PUSH_PAYLOAD_BYTES) {
    return { ok: false, reason: `Push payload exceeds ${MAX_PUSH_PAYLOAD_BYTES} bytes.` };
  }

  const record = payload as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (!ALLOWED_PUSH_KEYS.has(key)) {
      return { ok: false, reason: `Push payload field "${key}" is not allowed.` };
    }
  }

  if (typeof record.kind !== 'string' || !ALLOWED_PUSH_KINDS.has(record.kind)) {
    return { ok: false, reason: 'Push payload must include an allowed kind.' };
  }

  if ('card_id' in record) {
    if (typeof record.card_id !== 'string' || !SAFE_ID_REGEX.test(record.card_id)) {
      return { ok: false, reason: 'card_id must match letters, numbers, dashes, or underscores (1-64 chars).' };
    }
  }

  if ('count' in record) {
    if (!isNonNegativeWholeNumber(record.count)) {
      return { ok: false, reason: 'count must be a whole number starting at 0.' };
    }
  }

  return { ok: true };
}

export const MAX_ENVELOPE_JSON_LENGTH = 4096;

export type OsIntentEnvelopeResult =
  | {
      ok: true;
      kind: 'intent_uri';
      intent: ParsedIntentUri;
      autoExecute: false;
    }
  | {
      ok: true;
      kind: 'share';
      share: SanitizedSharePayload;
      autoExecute: false;
      autoSubmit: false;
      autoFetch: false;
    }
  | {
      ok: false;
      reason: string;
    };

/**
 * Strictly re-validate an envelope delivered from native Android/iOS code via
 * `window.__harnessReceiveOsIntent` (defense in depth). Accepts either a JSON
 * string (bounded by `MAX_ENVELOPE_JSON_LENGTH`) or a plain object.
 */
export function parseOsIntentEnvelope(raw: unknown): OsIntentEnvelopeResult {
  let obj: unknown = raw;
  if (typeof raw === 'string') {
    if (raw.length === 0 || raw.length > MAX_ENVELOPE_JSON_LENGTH) {
      return { ok: false, reason: 'OS intent envelope is empty or too long.' };
    }
    try {
      obj = JSON.parse(raw);
    } catch {
      return { ok: false, reason: 'OS intent envelope could not be parsed.' };
    }
  }

  if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
    return { ok: false, reason: 'OS intent envelope must be an object.' };
  }

  const record = obj as Record<string, unknown>;
  const envelopeType = record.envelope_type;

  if (envelopeType === 'intent_uri') {
    if (typeof record.uri !== 'string') {
      return { ok: false, reason: 'intent_uri envelope must include a uri string.' };
    }
    if (record.auto_execute !== undefined && record.auto_execute !== false) {
      return { ok: false, reason: 'intent_uri envelope may not request auto_execute.' };
    }
    const parsed = parseIntentUri(record.uri);
    if (!parsed.ok) {
      return { ok: false, reason: parsed.reason };
    }
    if (record.action !== undefined && record.action !== parsed.action) {
      return { ok: false, reason: 'intent_uri action does not match uri.' };
    }
    return {
      ok: true,
      kind: 'intent_uri',
      intent: parsed,
      autoExecute: false,
    };
  }

  if (envelopeType === 'share') {
    if (record.source_trust !== 'untrusted_share') {
      return { ok: false, reason: 'share envelope must carry source_trust="untrusted_share".' };
    }
    if (record.auto_execute !== undefined && record.auto_execute !== false) {
      return { ok: false, reason: 'share envelope may not request auto_execute.' };
    }
    if (record.auto_submit !== undefined && record.auto_submit !== false) {
      return { ok: false, reason: 'share envelope may not request auto_submit.' };
    }
    if (record.auto_fetch !== undefined && record.auto_fetch !== false) {
      return { ok: false, reason: 'share envelope may not request auto_fetch.' };
    }
    const kind = record.kind;
    if (kind !== 'text' && kind !== 'url' && kind !== 'file_ref') {
      return { ok: false, reason: 'share envelope kind must be text, url, or file_ref.' };
    }
    const sanitized = sanitizeSharePayload({
      kind,
      title: typeof record.title === 'string' ? record.title : undefined,
      text: typeof record.text === 'string' ? record.text : undefined,
      url: typeof record.url === 'string' ? record.url : undefined,
    });
    return {
      ok: true,
      kind: 'share',
      share: sanitized,
      autoExecute: false,
      autoSubmit: false,
      autoFetch: false,
    };
  }

  return { ok: false, reason: 'Unknown OS intent envelope type.' };
}
