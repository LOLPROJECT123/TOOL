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

/**
 * Screens already provided as native desktop tabs (`agent`, `code`, `settings`).
 * Phone `settings` is excluded from mounting inside desktop because it refers
 * to mobile-only UI ("Change it on Home, under the privacy button").
 */
export const EXCLUDED_MOBILE_IDS: ReadonlySet<string> = new Set(['settings']);

/** Canonical 8 desktop parity slots (mobile-extra screens, not desktop-native tabs). */
export const CANONICAL_SLOTS: readonly CanonicalSlotDef[] = [
  {
    id: 'images',
    title: 'Images',
    icon: 'M5 5h14v14H5zM5 16l4.5-4.5 4 4 2.5-2.5 3 3M15 9h.01',
  },
  {
    id: 'library',
    title: 'Library',
    icon: 'M4 5h6v14H4zM10 5h6v14h-6zM16 7l4-1v13l-4 1z',
  },
  {
    id: 'projects',
    title: 'Projects',
    icon: 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z',
  },
  {
    id: 'artifacts',
    title: 'Artifacts',
    icon: 'M12 3l8 4.5v9L12 21l-8-4.5v-9L12 3Zm0 9 8-4.5M12 12v9M12 12 4 7.5',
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
    id: 'temp-chat',
    title: 'Temporary chat',
    icon: 'M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H9l-5 4V6Z',
  },
] as const;

export interface ParityRegistry {
  slots: ParitySlot[];
  problems: string[];
}

/**
 * Merge discovered mobile `entry.tsx` modules with the canonical mobile-extra
 * parity slots. Slots without a matching valid module remain honestly marked
 * `available: false`. Phone `settings` is excluded from mounting in desktop.
 * Any extra valid discovered entries are appended in deterministic id order.
 * Each discovered entry is validated individually so one bad entry never breaks the rest.
 */
export function buildParitySlots(found: Found[]): ParityRegistry {
  const safeFound: Found[] = [];
  const isolationProblems: string[] = [];

  for (const item of found) {
    try {
      // Probe module properties safely so throwing getters are isolated.
      const mod = item.module;
      if (mod !== null && typeof mod === 'object') {
        const record = mod as Record<string, unknown>;
        void record.id;
        void record.title;
        void record.icon;
        void record.place;
        void record.Component;
      }
      safeFound.push(item);
    } catch (err) {
      const message = err instanceof Error ? err.message : 'failed to read entry';
      isolationProblems.push(`${item.path}: ${message}`);
    }
  }

  const { entries, problems } = readEntries(safeFound);
  const byId = new Map<string, MobileEntry>();
  for (const entry of entries) {
    if (EXCLUDED_MOBILE_IDS.has(entry.id)) continue;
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
    .filter((entry) => !EXCLUDED_MOBILE_IDS.has(entry.id) && !canonicalIds.has(entry.id))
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

  return { slots, problems: [...isolationProblems, ...problems] };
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
    label: `${available} of ${total} screens available`,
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
 * Arrow-key focus movement helper for the desktop parity rail.
 * Returns the next index to focus (does NOT activate/mount the screen),
 * or null if the key is not a navigation key or count <= 0.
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
