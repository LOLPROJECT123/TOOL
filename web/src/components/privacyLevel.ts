// The privacy levels as the page names them, and the words for the gateway's
// Local Only lock. The gateway decides what may be sent; this only says it.

/** The levels the page offers, strictest first. */
export type Level = 'local_only' | 'self_hosted' | 'api_ok';
/** What a chat may have recorded. `fleet` is not offered: no device can be linked yet. */
export type StoredLevel = Level | 'fleet';

const ORDER: readonly string[] = ['local_only', 'fleet', 'self_hosted', 'api_ok'];
export const OFFERED: readonly Level[] = ['local_only', 'self_hosted', 'api_ok'];

// Spaces and capitals do not matter, as for the gateway.
const wordOf = (word: unknown): string => (typeof word === 'string' ? word.trim().toLowerCase() : '');
export const isLevel = (word: unknown): boolean => ORDER.includes(wordOf(word));

/** A word the page does not know counts as Local Only, as the gateway counts it. */
export const levelOf = (word: unknown): StoredLevel =>
  isLevel(word) ? (wordOf(word) as StoredLevel) : 'local_only';

/** How such a word is named where a chat's level is shown. */
export const UNKNOWN_LEVEL = 'Privacy unknown';

export function stricter(a: unknown, b: unknown): StoredLevel {
  const x = levelOf(a);
  const y = levelOf(b);
  return ORDER.indexOf(x) <= ORDER.indexOf(y) ? x : y;
}

/** The names where a level is chosen. Outside providers are named by each screen. */
const CHOICE: Record<Exclude<StoredLevel, 'api_ok'>, string> = {
  local_only: 'Local Only (this computer)',
  fleet: 'Linked devices: this computer until devices can be linked',
  self_hosted: 'My own computers (this computer and your home network)',
};
export const choiceName = (level: unknown, outside = 'API allowed (BYOK)'): string => {
  const known = levelOf(level);
  return known === 'api_ok' ? outside : CHOICE[known];
};

const NAMES: Record<StoredLevel, string> = {
  local_only: 'Local Only',
  fleet: CHOICE.fleet,
  self_hosted: 'My own computers',
  api_ok: 'API allowed',
};
export const levelName = (level: unknown): string => (isLevel(level) ? NAMES[levelOf(level)] : UNKNOWN_LEVEL);

/** For a row in the chat list. */
const SHORT: Record<StoredLevel, string> = {
  local_only: 'Local',
  fleet: 'Linked devices',
  self_hosted: 'My computers',
  api_ok: 'API OK',
};
export const shortName = (level: unknown): string => (isLevel(level) ? SHORT[levelOf(level)] : UNKNOWN_LEVEL);

/** The Local Only lock as the gateway last answered. Never the page's own level. */
export type LockState = 'loading' | 'on' | 'off' | 'unreadable';

export const LOCK_WORDS: Record<LockState, string> = {
  loading: 'Checking…',
  on: 'On',
  off: 'Off',
  unreadable: 'Could not read whether the lock is on.',
};

export const lockStateOf = (answer: unknown): 'on' | 'off' | 'unreadable' => {
  const enabled = (answer as { enabled?: unknown } | null | undefined)?.enabled;
  return typeof enabled === 'boolean' ? (enabled ? 'on' : 'off') : 'unreadable';
};

/** What a message is sent as: the lock overrides the choice, and does not change it. */
export const sendAs = (chosen: Level, lock: LockState): Level => (lock === 'on' ? 'local_only' : chosen);

/** Said where Local Only is chosen: a choice covers less than the lock. */
export const ONLY_HERE = 'Only for the messages you send from here. Bots and other parts of TOOL follow the Local Only lock.';

/** Said when a turn of the lock's switch did not work, or cannot be known to have. */
export const lockNotTurned = (on: boolean, said?: unknown): string =>
  `The lock was not turned ${on ? 'on' : 'off'}.${typeof said === 'string' && said.trim() ? ` ${said.trim()}` : ''}`;
export const lockUnconfirmed = (on: boolean): string => `Could not confirm whether the lock was turned ${on ? 'on' : 'off'}.`;
export const LOCK_BUTTON: Record<'on' | 'off', string> = { on: 'Turn off', off: 'Turn on' };

export const LOCK_RULES = 'The Local Only lock is on for the whole gateway: everything stays on this computer.';

/**
 * The words of the badge for the level in use. A lock that is on is named as
 * the lock. `chat` is the level the open chat has recorded, if there is one.
 */
export function badgeWords(level: unknown, lock: LockState, chat?: unknown): string {
  if (lock === 'on') return 'Local Only lock on';
  if (chat !== undefined && chat !== null && !isLevel(chat)) return UNKNOWN_LEVEL;
  return levelName(level);
}

/** Where unticking "Local Only" goes: back, and never by itself to outside providers. */
export const untickedLevel = (before: Level | null): Level => before ?? 'self_hosted';

/** Said at the control when the open chat keeps a stricter level than the choice. */
export function chatNote(chosen: Level, chat: unknown, lock: LockState): string | null {
  if (lock === 'on') return LOCK_RULES;
  if (chat === undefined || chat === null) return null;
  if (!isLevel(chat)) return UNKNOWN_CHAT_NOTE;
  if (stricter(chosen, chat) === chosen) return null;
  return `This chat was started as ${choiceName(chat)} and stays so. A new chat uses your choice.`;
}

export const UNKNOWN_CHAT_NOTE = "This chat's privacy level is unknown, so it counts as Local Only.";

export const NEW_CHAT_HINT = 'Choose My own computers, then start a new chat.';
export const AGAIN_HINT = 'Send it again.';
export const START_NEW_HINT = 'Start a new chat.';
export const CHOOSE_HINT = 'Choosing My own computers is enough: this chat allows it.';
export const LOCK_HINT = 'Local Only is locked for the whole gateway; turn the lock off first.';

/**
 * The line under a refusal for an address on the owner's network, from the
 * `privacy_refused` of the gateway's answer. Null for every other refusal, and
 * while the lock cannot be told. `chosen` is the level the page has chosen and
 * `chat` the one the chat has recorded: a chat that allows My own computers
 * needs no new one.
 */
export function refusalHint(refused: unknown, lock: LockState, chosen: Level, chat?: unknown): string | null {
  const r = refused as { class?: unknown; destination?: unknown } | null | undefined;
  if (!r || r.destination !== 'your_network') return null;
  const level = levelOf(r.class);
  if (level !== 'local_only' && level !== 'fleet') return null;
  if (lock === 'on') return LOCK_HINT;
  if (lock !== 'off') return null;
  const allows = stricter(chat, 'self_hosted') === 'self_hosted';
  if (chosen === 'local_only') return allows ? CHOOSE_HINT : NEW_CHAT_HINT;
  return allows ? AGAIN_HINT : START_NEW_HINT;
}

/** The full layout's header badge. It names outside providers only where the lock is known to be off. */
export function headerBadge(used: StoredLevel, lock: LockState, chat?: unknown): string {
  if (used === 'api_ok' && lock === 'off') return 'Local + BYOK API';
  if (lock !== 'on' && lock !== 'off' && used !== 'local_only') return UNKNOWN_LEVEL;
  return badgeWords(used, lock, chat);
}
