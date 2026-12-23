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
 * Explicit allowlist of mobile screen ids approved to mount inside the
 * desktop/web parity hub. Phone-only screens (`agent`, `os-integration`,
 * `voice`, `settings`, `projects`, and any future phone-only screen) are
 * intentionally excluded by default.
 */
export const DESKTOP_ALLOWED_IDS: readonly string[] = [
  'temp-chat',
  'images',
  'library',
  'artifacts',
  'scheduled',
  'plugins',
] as const;

const DESKTOP_ALLOWED_ID_SET: ReadonlySet<string> = new Set(DESKTOP_ALLOWED_IDS);

/** Canonical desktop parity slots matching `DESKTOP_ALLOWED_IDS`. */
export const CANONICAL_SLOTS: readonly CanonicalSlotDef[] = [
  {
    id: 'temp-chat',
    title: 'Temporary chat',
    icon: 'M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H9l-5 4V6Z',
  },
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
] as const;

export interface ParityRegistry {
  slots: ParitySlot[];
  problems: string[];
}

export type ModuleLoader = () => Promise<unknown>;

/**
 * Load all discovered entry modules asynchronously via `Promise.allSettled`
 * so a top-level throw or rejected dynamic import in any one `entry.tsx` is
 * isolated and never blanks the hub.
 */
export async function loadParityRegistry(
  modules: Record<string, ModuleLoader>,
): Promise<ParityRegistry> {
  const paths = Object.keys(modules);
  const results = await Promise.allSettled(
    paths.map((path) => {
      try {
        return Promise.resolve(modules[path]());
      } catch (err) {
        return Promise.reject(err);
      }
    }),
  );

  const found: Found[] = [];
  const loadProblems: string[] = [];

  for (let i = 0; i < paths.length; i += 1) {
    const path = paths[i];
    const result = results[i];
    if (result.status === 'fulfilled') {
      found.push({ path, module: result.value });
    } else {
      const message =
        result.reason instanceof Error ? result.reason.message : 'failed to load';
      loadProblems.push(`${path}: ${message}`);
    }
  }

  const built = buildParitySlots(found);
  return {
    slots: built.slots,
    problems: [...loadProblems, ...built.problems],
  };
}

/**
 * Merge discovered mobile `entry.tsx` modules with the explicit desktop
 * allowlist (`DESKTOP_ALLOWED_IDS`). Slots without a matching valid module
 * remain honestly marked `available: false`. Any entry whose id is not in
 * `DESKTOP_ALLOWED_IDS` is ignored so phone-only screens never mount inside
 * the desktop hub.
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
    if (!DESKTOP_ALLOWED_ID_SET.has(entry.id)) continue;
    byId.set(entry.id, entry);
  }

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
