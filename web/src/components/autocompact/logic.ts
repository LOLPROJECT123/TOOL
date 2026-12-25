// What the gateway says about one chat's automatic compaction, and the words
// for it. Plain functions. The routes are in gateway/src/autocompact/routes.rs.

const STATES = ['off', 'unknown_window', 'ok', 'soon', 'next_message', 'cannot_help'] as const;
export type OutlookState = (typeof STATES)[number];

export const MAX_LIMIT = 10_000_000;

/** A chat's own row: `null` means "as for every chat". */
export interface Setting {
  enabled: boolean | null;
  limit_tokens: number | null;
}

export interface Status {
  enabled: boolean;
  paused: boolean;
  own: Setting;
  /** The setting for all chats. */
  all: Setting;
  state: OutlookState;
  /** The gateway's own words about the next send. */
  message: string;
  window: { kind: 'exact' | 'estimated' | 'unknown'; value: number | null; source: string | null };
  /** Where shortening starts, when the window is known. */
  threshold: number | null;
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const unreadable = () => new Error('Could not read the compaction settings from Harness.');

const count = (v: unknown): number | null => {
  if (v === null) return null;
  if (typeof v !== 'number' || !Number.isFinite(v) || v < 1) throw unreadable();
  return v;
};

const setting = (v: unknown): Setting => {
  if (!isRecord(v) || (v.enabled !== null && typeof v.enabled !== 'boolean')) throw unreadable();
  return { enabled: v.enabled, limit_tokens: count(v.limit_tokens) };
};

/** `GET /api/sessions/{id}/autocompact`. Throws on anything unclear. */
export function parseStatus(data: unknown): Status {
  if (!isRecord(data) || typeof data.enabled !== 'boolean' || typeof data.paused !== 'boolean') throw unreadable();
  const outlook = data.outlook;
  if (!isRecord(outlook) || !isRecord(outlook.window)) throw unreadable();
  const state = STATES.find((s) => s === outlook.state);
  if (!state || typeof outlook.message !== 'string' || !outlook.message.trim()) throw unreadable();
  const kind = outlook.window.kind;
  if (kind !== 'exact' && kind !== 'estimated' && kind !== 'unknown') throw unreadable();
  const value = kind === 'unknown' ? null : count(outlook.window.value);
  if (kind !== 'unknown' && value === null) throw unreadable();
  return {
    enabled: data.enabled,
    paused: data.paused,
    own: setting(data.chat),
    all: setting(data.global),
    state,
    message: outlook.message,
    window: { kind, value, source: typeof outlook.window.source === 'string' ? outlook.window.source : null },
    threshold: count(outlook.threshold),
  };
}

const number = (n: number) => n.toLocaleString('en-US');

export function windowText(w: Status['window']): string {
  if (w.value === null) return "The model's window size is unknown.";
  const from = w.source ? `, ${w.source}` : '';
  return w.kind === 'exact'
    ? `The model's window is ${number(w.value)} tokens (exact${from}).`
    : `The model's window is about ${number(w.value)} tokens (estimated${from}).`;
}

export const thresholdText = (threshold: number | null): string | null =>
  threshold === null ? null : `Shortening starts at ${number(threshold)} tokens.`;

export const headline = (s: Pick<Status, 'enabled' | 'paused'>): string =>
  s.paused ? 'Paused for this chat.' : s.enabled ? 'On for this chat.' : 'Off for this chat.';

export type Saving = 'turnOn' | 'turnOff' | 'asAll' | 'limit' | 'goOn';

const SAVING: Record<Saving, ['choice' | 'limit' | 'goOn', string, string]> = {
  turnOn: ['choice', 'turn on shortening', 'shortening was turned on'],
  turnOff: ['choice', 'turn off shortening', 'shortening was turned off'],
  asAll: ['choice', 'set shortening as in all chats', 'shortening was set as in all chats'],
  limit: ['limit', 'save the shortening limit', 'the shortening limit was saved'],
  goOn: ['goOn', 'go on shortening', 'shortening goes on'],
};

/** Long names in a failure, cut for the eye. */
export const cutNames = (text: string): string =>
  text.replace(/"([^"]*)"/g, (whole, name: string) => {
    const letters = Array.from(name);
    return letters.length > 20 ? `"${letters.slice(0, 19).join('').trimEnd()}…"` : whole;
  });

/** A lost answer leaves it open whether the save happened. */
export function failureWords(saving: Saving, of: string) {
  const [action, ask, done] = SAVING[saving];
  return { action, failed: `Could not ${ask} for ${of}`, lost: `Could not confirm that ${done} for ${of}` };
}

/** Whose choice makes this chat on or off, or why it pauses. On unless turned off. */
export function sourceText(s: Pick<Status, 'own' | 'all' | 'paused'>): string {
  if (s.paused) return 'Because you put messages back.';
  if (s.own.enabled !== null) return "From this chat's own choice.";
  if (s.all.enabled !== null) return 'From the setting for all chats.';
  return 'From the usual setting: on.';
}

export type Choice = 'all' | 'on' | 'off';

export const chatChoice = (own: Setting): Choice => (own.enabled === null ? 'all' : own.enabled ? 'on' : 'off');

/** Said when a limit for all chats is set too. */
export function everyChatText(s: Pick<Status, 'all'>): string | null {
  const all = s.all.limit_tokens;
  if (all === null) return null;
  return `A limit of ${number(all)} tokens for all chats also applies. The lower one counts.`;
}

/** The field's text as a limit: empty means none, `undefined` is not a limit. */
export function parseLimit(text: string): number | null | undefined {
  const t = text.trim();
  if (!t) return null;
  if (!/^\d+$/.test(t)) return undefined;
  const n = Number(t);
  return n >= 1 && n <= MAX_LIMIT ? n : undefined;
}

export const LIMIT_PROBLEM = 'Type a whole number from 1 to 10,000,000, or leave it empty.';

// The gateway replaces the whole row and reads a missing field as "usual", so
// both fields are always sent, the other one as last read.

export const turn = (row: Setting, enabled: boolean | null): Setting => ({ enabled, limit_tokens: row.limit_tokens });

export const withLimit = (row: Setting, limit_tokens: number | null): Setting => ({ enabled: row.enabled, limit_tokens });

/** The gateway ends a pause whenever a chat's row says "on", also when saving a limit. */
export const limitEndsPause = (s: Pick<Status, 'paused' | 'own'>): boolean => s.paused && s.own.enabled === true;

/** `GET /api/autocompact`, the setting for all chats. */
export const parseSetting = (data: unknown): Setting => setting(data);

/** Newest first, and from two on where each stands: "1 of 2: ". */
export const numbered = (of: [string, string][]) =>
  [...of].reverse().map(([key, text], i) => ({ key, text, place: of.length > 1 ? `${i + 1} of ${of.length}: ` : null }));

/**
 * A failure that was not in the list before scrolls its area to the top.
 * Returns what is in the list now.
 */
export function showNewest(area: { scrollTop: number } | null, known: Set<string>, of: [string, string][]) {
  const now = of.map(([key, text]) => `${key} ${text}`);
  if (area && now.some((entry) => !known.has(entry))) area.scrollTop = 0;
  return new Set(now);
}

/** A tap that went down on one notice's × and came up on another's. */
export const tappedElsewhere = (down: string | null, key: string) => down !== null && down !== key;

/**
 * A notice's button goes away with it, and the focus would fall to the page.
 * It goes to the next notice; else to Close in a sheet, and on the page to the
 * button at its top (not the message box, which would open the keyboard).
 */
export function focusAfter(button: HTMLElement, page: ParentNode = document) {
  const sheet = button.closest('dialog');
  const next = [...page.querySelectorAll<HTMLElement>('.ac-dismiss')].find((b) => b !== button && b.closest('dialog') === sheet);
  (next ?? (sheet ?? page).querySelector<HTMLElement>(sheet ? '.m-sheet-head button' : '.m-head button'))?.focus();
}
