import type { ComponentType, LazyExoticComponent } from 'react';

// The contract for later screens (docs/mobile-shell.md). Plain functions.

export interface Recent {
  id: string;
  title: string;
}

export interface ScreenProps {
  /** The recent item that was picked, else null. */
  itemId: string | null;
  /** Shows a chat on Home, with a way back to this screen. */
  openChat?: (id: string) => void;
}

export interface MobileEntry {
  id: string;
  title: string;
  /** SVG path data drawn in a 24 x 24 box with a stroke. */
  icon: string;
  place: 'tab' | 'tile';
  Component: LazyExoticComponent<ComponentType<ScreenProps>>;
  /** Optional: what a long press on this screen's tab lists. */
  recents?: () => Promise<Recent[]>;
}

/** The only tabs a later screen can fill. */
export const SCREEN_TABS = ['agent', 'images'] as const;
const RESERVED = ['home', 'more'];

const isEntry = (value: unknown): value is MobileEntry => {
  if (!value || typeof value !== 'object') return false;
  const e = value as Partial<MobileEntry>;
  return (
    typeof e.id === 'string' &&
    /^[a-z][a-z0-9-]{0,31}$/.test(e.id) &&
    !RESERVED.includes(e.id) &&
    typeof e.title === 'string' &&
    e.title.trim().length > 0 &&
    typeof e.icon === 'string' &&
    !!e.Component &&
    (e.place === 'tile' || (e.place === 'tab' && (SCREEN_TABS as readonly string[]).includes(e.id)))
  );
};

const safely = (value: unknown): value is MobileEntry => {
  try {
    return isEntry(value);
  } catch {
    return false;
  }
};

/** What importing one `entry.tsx` gave. */
export interface Found {
  path: string;
  /** The module, or null when it could not be loaded. */
  module: unknown;
}

/**
 * The usable entries, by path, so the order is the same every time, and a
 * plain sentence for each one that was left out.
 */
export function readEntries(found: Found[]): { entries: MobileEntry[]; problems: string[] } {
  const entries: MobileEntry[] = [];
  const problems: string[] = [];
  const folders = new Map<string, string>();
  const folder = (path: string) => path.split('/').at(-2) ?? path;
  for (const { path, module } of [...found].sort((a, b) => (a.path < b.path ? -1 : 1))) {
    const name = folder(path);
    if (module === null) problems.push(`The screen in "${name}" could not be loaded and is left out.`);
    else if (!safely(module)) problems.push(`The screen in "${name}" does not fit and is left out.`);
    else if (folders.has(module.id)) problems.push(`The screens in "${folders.get(module.id)}" and "${name}" share an id. Only the first is shown.`);
    else {
      folders.set(module.id, name);
      entries.push(module);
    }
  }
  return { entries, problems };
}

/** A screen's recent items, checked. Rejects when it does not give a list. */
export function readRecents(entry: MobileEntry): Promise<Recent[]> {
  return Promise.resolve()
    .then(() => entry.recents?.() ?? [])
    .then((items: unknown) => {
      if (!Array.isArray(items)) throw new Error('not a list');
      return items.filter((r): r is Recent => typeof r?.id === 'string' && typeof r?.title === 'string');
    });
}
