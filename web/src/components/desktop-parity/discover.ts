import { buildParitySlots, type Found, type ParityRegistry } from './registry.ts';

/**
 * Browser-only discovery module.
 * Vite statically rewrites bare `import.meta.glob(...)` calls — do NOT wrap
 * this in a runtime type-check guard or Vite will skip it.
 */
const DISCOVERED_MODULES: Record<string, unknown> = import.meta.glob(
  '../../mobile/*/entry.tsx',
  { eager: true },
);

let cachedRegistry: ParityRegistry | null = null;

export function getDesktopParityRegistry(): ParityRegistry {
  if (!cachedRegistry) {
    const found: Found[] = [];
    const loadProblems: string[] = [];

    for (const [path, module] of Object.entries(DISCOVERED_MODULES)) {
      try {
        found.push({ path, module });
      } catch (err) {
        const message = err instanceof Error ? err.message : 'failed to load';
        loadProblems.push(`${path}: ${message}`);
      }
    }

    const built = buildParitySlots(found);
    cachedRegistry = {
      slots: built.slots,
      problems: [...loadProblems, ...built.problems],
    };
  }
  return cachedRegistry;
}
