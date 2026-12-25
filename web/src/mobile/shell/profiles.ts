// Local profiles: a name, pins and the last screen, on this device only.
// They change how the app looks. Nothing here is sent anywhere, and no chat
// text or title is stored. Plain functions.

export type TabId = 'home' | 'agent' | 'images' | 'more';

export interface LastScreen {
  tab: TabId;
  /** A More screen that was open. */
  screen: string | null;
  /** The open chat's id. */
  chatId: string | null;
}

export interface Profile {
  id: string;
  name: string;
  /** Pinned More tiles, in the order shown. */
  pins: string[];
  /** More screens opened lately, newest first. */
  recent: string[];
  last: LastScreen;
}

export interface Profiles {
  active: string;
  list: Profile[];
}

export const PROFILES_KEY = 'harness-mobile-profiles';
export const MAX_PINS = 6;
export const MAX_PROFILES = 8;
const MAX_NAME = 40;
const MAX_RECENT = 5;
const TABS: TabId[] = ['home', 'agent', 'images', 'more'];
const HOME: LastScreen = { tab: 'home', screen: null, chatId: null };

export const newProfile = (id: string, name: string): Profile => ({
  id,
  name: name.trim().slice(0, MAX_NAME) || 'Me',
  pins: [],
  recent: [],
  last: HOME,
});

const text = (v: unknown): string | null => (typeof v === 'string' && v.length > 0 && v.length <= 80 ? v : null);
const ids = (v: unknown, max: number): string[] =>
  Array.isArray(v) ? [...new Set(v.map(text).filter((s): s is string => s !== null))].slice(0, max) : [];

/** What was stored, repaired. Anything unreadable starts over with one profile. */
export function readProfiles(raw: string | null): Profiles {
  let data: { active?: unknown; list?: unknown } | null = null;
  try {
    data = raw ? JSON.parse(raw) : null;
  } catch {
    data = null;
  }
  const list: Profile[] = [];
  for (const p of Array.isArray(data?.list) ? data.list : []) {
    const id = text(p?.id);
    const name = text(p?.name);
    if (!id || !name || list.some((o) => o.id === id) || list.length >= MAX_PROFILES) continue;
    list.push({
      ...newProfile(id, name),
      pins: ids(p.pins, MAX_PINS),
      recent: ids(p.recent, MAX_RECENT),
      last: {
        tab: TABS.includes(p.last?.tab) ? p.last.tab : 'home',
        screen: text(p.last?.screen),
        chatId: text(p.last?.chatId),
      },
    });
  }
  if (list.length === 0) list.push(newProfile('me', 'Me'));
  const active = list.some((p) => p.id === data?.active) ? (data?.active as string) : list[0].id;
  return { active, list };
}

export const activeProfile = (all: Profiles): Profile => all.list.find((p) => p.id === all.active) ?? all.list[0];

export const changeActive = (all: Profiles, change: (p: Profile) => Profile): Profiles => ({
  ...all,
  list: all.list.map((p) => (p.id === all.active ? change(p) : p)),
});

/** Closes a chat that no longer exists, wherever it was left open. */
export const forgetChat = (all: Profiles, chatId: string): Profiles => ({
  ...all,
  list: all.list.map((p) => (p.last.chatId === chatId ? { ...p, last: { ...p.last, chatId: null } } : p)),
});

export function addProfile(all: Profiles, id: string, name: string): Profiles {
  if (!name.trim() || all.list.length >= MAX_PROFILES) return all;
  return { active: id, list: [...all.list, newProfile(id, name)] };
}

/** The last profile cannot be removed. */
export function removeProfile(all: Profiles, id: string): Profiles {
  const list = all.list.filter((p) => p.id !== id);
  if (list.length === 0) return all;
  return { active: list.some((p) => p.id === all.active) ? all.active : list[0].id, list };
}

/** Pin or unpin. `full` says why nothing changed. */
export function togglePin(pins: string[], id: string): { pins: string[]; full: boolean } {
  if (pins.includes(id)) return { pins: pins.filter((p) => p !== id), full: false };
  if (pins.length >= MAX_PINS) return { pins, full: true };
  return { pins: [...pins, id], full: false };
}

export function movePin(pins: string[], id: string, step: -1 | 1): string[] {
  const at = pins.indexOf(id);
  const to = at + step;
  if (at < 0 || to < 0 || to >= pins.length) return pins;
  const next = [...pins];
  [next[at], next[to]] = [next[to], next[at]];
  return next;
}

export const opened = (recent: string[], id: string): string[] => [id, ...recent.filter((r) => r !== id)].slice(0, MAX_RECENT);

/**
 * The tiles to show: pinned first, in the owner's order. A pin whose screen
 * is not in this build is kept in storage but not shown.
 */
export function arrangeTiles<T extends { id: string }>(tiles: T[], pins: string[]): { pinned: T[]; rest: T[] } {
  return {
    pinned: pins.map((id) => tiles.find((t) => t.id === id)).filter((t): t is T => !!t),
    rest: tiles.filter((t) => !pins.includes(t.id)),
  };
}
