import {
  loadParityRegistry,
  type ModuleLoader,
  type ParityRegistry,
} from './registry.ts';

/**
 * Browser-only discovery module.
 * Vite statically rewrites bare `import.meta.glob(...)` calls — do NOT wrap
 * this in a runtime type-check guard or Vite will skip it.
 * Intentionally non-eager so each entry loads in its own chunk and a top-level
 * throw in one `entry.tsx` is isolated by `Promise.allSettled`.
 */
const DISCOVERED_MODULES: Record<string, ModuleLoader> = import.meta.glob(
  '../../mobile/*/entry.tsx',
);

let cachedPromise: Promise<ParityRegistry> | null = null;

export function loadDesktopParityRegistry(): Promise<ParityRegistry> {
  if (!cachedPromise) {
    cachedPromise = loadParityRegistry(DISCOVERED_MODULES);
  }
  return cachedPromise;
}
