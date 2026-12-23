import type { ComponentType, LazyExoticComponent } from 'react';

// The contract for later screens (docs/mobile-shell.md). Plain functions.

export interface Recent {
  id: string;
  title: string;
}

export interface ScreenProps {
  /** The recent item that was picked, else null. */
  itemId: string | null;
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

/**
 * The usable entries of the found modules, by path, so the order is the same
 * every time. A module that does not fit the contract, or repeats an id, is
 * left out.
 */
export function readEntries(modules: Record<string, unknown>): MobileEntry[] {
  const out: MobileEntry[] = [];
  for (const path of Object.keys(modules).sort()) {
    const m = modules[path];
    if (isEntry(m) && !out.some((e) => e.id === m.id)) out.push(m);
  }
  return out;
}
