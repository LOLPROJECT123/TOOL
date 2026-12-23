import { useEffect, useState } from 'react';
import { readEntries, type MobileEntry } from './entries';

/** Every `mobile/<name>/entry.tsx` in the build. No list to edit. */
const MODULES = import.meta.glob('../*/entry.tsx');

export interface Registry {
  entries: MobileEntry[];
  problems: string[];
  loaded: boolean;
}

/** Each entry is loaded on its own, so a broken one takes nothing else down. */
const registry = Promise.allSettled(Object.values(MODULES).map((load) => load())).then((results) =>
  readEntries(
    Object.keys(MODULES).map((path, i) => {
      const result = results[i];
      return { path, module: result.status === 'fulfilled' ? result.value : null };
    }),
  ),
);

export function useRegistry(): Registry {
  const [state, setState] = useState<Registry>({ entries: [], problems: [], loaded: false });
  useEffect(() => {
    let stale = false;
    void registry.then((found) => {
      if (!stale) setState({ ...found, loaded: true });
    });
    return () => {
      stale = true;
    };
  }, []);
  return state;
}
