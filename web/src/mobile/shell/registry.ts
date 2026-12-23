import { readEntries } from './entries';

/** Every `mobile/<name>/entry.tsx` in the build. No list to edit. */
export const ENTRIES = readEntries(import.meta.glob('../*/entry.tsx', { eager: true }));
