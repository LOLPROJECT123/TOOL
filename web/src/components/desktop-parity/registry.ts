import {
  readEntries,
  readRecents,
  type Found,
  type MobileEntry,
  type Recent,
  type ScreenProps,
} from '../../mobile/shell/entries.ts';

export type { Found, MobileEntry, Recent, ScreenProps };
export { readEntries, readRecents };

export interface CanonicalSlotDef {
  id: string;
  title: string;
  /** SVG path data drawn in a 24 x 24 box with a stroke. */
  icon: string;
}

export interface ParitySlot extends CanonicalSlotDef {
  available: boolean;
  entry: MobileEntry | null;
  isExtra: boolean;
}

/** Canonical 8 desktop/web parity slots in order. */
export const CANONICAL_SLOTS: readonly CanonicalSlotDef[] = [
  {
    id: 'agent',
    title: 'Agent',
    icon: 'M12 3v3M7 8h10a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2ZM9 13h.01M15 13h.01',
  },
  {
    id: 'code',
    title: 'Code',
    icon: 'm8 8-4 4 4 4m8-8 4 4-4 4m-3-11-2 14',
  },
  {
    id: 'images',
    title: 'Images',
    icon: 'M5 5h14v14H5zM5 16l4.5-4.5 4 4 2.5-2.5 3 3M15 9h.01',
  },
  {
    id: 'projects',
    title: 'Projects',
    icon: 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z',
  },
  {
    id: 'scheduled',
    title: 'Scheduled',
    icon: 'M12 6v6l4 2M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z',
  },
  {
    id: 'plugins',
    title: 'Plugins',
    icon: 'M9 3v4m6-4v4M6 7h12v4a6 6 0 0 1-12 0V7Zm6 10v4',
  },
  {
    id: 'voice',
    title: 'Voice',
    icon: 'M12 3a3 3 0 0 1 3 3v6a3 3 0 0 1-6 0V6a3 3 0 0 1 3-3ZM5 11a7 7 0 0 0 14 0M12 18v3',
  },
  {
    id: 'settings',
    title: 'Settings',
    icon: 'M4 7h9M17 7h3M15 5v4M4 17h3M11 17h9M9 15v4',
  },
] as const;

export interface ParityRegistry {
  slots: ParitySlot[];
  problems: string[];
}

/**
 * Merge discovered mobile `entry.tsx` modules with the canonical 8 parity slots.
 * Slots without a matching valid module remain honestly marked `available: false`.
 * Any extra valid discovered entries (e.g. `library`, `artifacts`, `temp-chat`)
 * are appended in deterministic id order.
 */
export function buildParitySlots(found: Found[]): ParityRegistry {
  const { entries, problems } = readEntries(found);
  const byId = new Map<string, MobileEntry>();
  for (const entry of entries) {
    byId.set(entry.id, entry);
  }

  const canonicalIds = new Set(CANONICAL_SLOTS.map((slot) => slot.id));
  const slots: ParitySlot[] = CANONICAL_SLOTS.map((slot) => {
    const entry = byId.get(slot.id) ?? null;
    return {
      id: slot.id,
      title: entry ? entry.title : slot.title,
      icon: entry && entry.icon.trim().length > 0 ? entry.icon : slot.icon,
      available: entry !== null,
      entry,
      isExtra: false,
    };
  });

  const extras = entries
    .filter((entry) => !canonicalIds.has(entry.id))
    .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));

  for (const entry of extras) {
    slots.push({
      id: entry.id,
      title: entry.title,
      icon: entry.icon,
      available: true,
      entry,
      isExtra: true,
    });
  }

  return { slots, problems };
}

export interface AvailabilitySummary {
  available: number;
  total: number;
  label: string;
}

export function getAvailableSlots(slots: readonly ParitySlot[]): ParitySlot[] {
  return slots.filter((slot) => slot.available);
}

export function getUnavailableSlots(slots: readonly ParitySlot[]): ParitySlot[] {
  return slots.filter((slot) => !slot.available);
}

export function filterParitySlots(
  slots: readonly ParitySlot[],
  query: string,
): ParitySlot[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return [...slots];
  return slots.filter(
    (slot) =>
      slot.title.toLowerCase().includes(normalized) ||
      slot.id.toLowerCase().includes(normalized),
  );
}

export function summarizeAvailability(
  slots: readonly ParitySlot[],
): AvailabilitySummary {
  const total = slots.length;
  const available = slots.reduce((count, slot) => count + (slot.available ? 1 : 0), 0);
  return {
    available,
    total,
    label: `${available} of ${total} screens in this build`,
  };
}

export function resolveInitialSlotId(
  slots: readonly ParitySlot[],
  initialScreenId?: string,
): string {
  if (initialScreenId && slots.some((slot) => slot.id === initialScreenId)) {
    return initialScreenId;
  }
  const firstAvailable = slots.find((slot) => slot.available);
  if (firstAvailable) return firstAvailable.id;
  return slots[0]?.id ?? '';
}

/**
 * Arrow-key navigation helper for the desktop parity rail.
 * Returns the next index, or null if the key is not a navigation key or count <= 0.
 */
export function nextNavIndex(
  currentIndex: number,
  key: string,
  count: number,
): number | null {
  if (count <= 0) return null;
  const safeCurrent = currentIndex >= 0 && currentIndex < count ? currentIndex : 0;
  switch (key) {
    case 'ArrowDown':
    case 'ArrowRight':
      return (safeCurrent + 1) % count;
    case 'ArrowUp':
    case 'ArrowLeft':
      return (safeCurrent - 1 + count) % count;
    case 'Home':
      return 0;
    case 'End':
      return count - 1;
    default:
      return null;
  }
}

/**
 * Every `mobile/<name>/entry.tsx` in the build. No list to edit.
 * Guarded so Node `--test` can import this module for pure unit tests.
 */
const DISCOVERED_MODULES: Record<string, unknown> =
  typeof import.meta.glob === 'function'
    ? import.meta.glob('../../mobile/*/entry.tsx', { eager: true })
    : {};

let cachedRegistry: ParityRegistry | null = null;

export function getDesktopParityRegistry(): ParityRegistry {
  if (!cachedRegistry) {
    const found: Found[] = Object.entries(DISCOVERED_MODULES).map(([path, module]) => ({
      path,
      module,
    }));
    cachedRegistry = buildParitySlots(found);
  }
  return cachedRegistry;
}
