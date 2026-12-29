// What the page says of saved provider keys, and the owner's check for them.

import { useRef, useState } from 'react';
import type { ApiProviderStatus } from '../types';

export const CHECK_BUTTON = 'Check for saved keys';
export const CHECK_AGAIN = 'Check again';
export const MAY_ASK = 'Your system may ask for a password.';
export const NOT_CONFIRMED = 'Could not confirm which keys are saved. You can check again.';

export interface Looked {
  found: string[];
  not_found: string[];
  not_checked: string[];
}

/** A provider's badge. `missing` names those a check here found no saved key for. */
export function keyWords(ap: ApiProviderStatus, missing: string[]): string {
  if (ap.auth_source === 'env_var') return 'Key from environment';
  if (ap.auth_source === 'memory') return 'Key in memory only, gone after a restart';
  if (ap.configured) return 'Key saved';
  if (missing.includes(ap.provider)) return 'No saved key found';
  if (ap.auth_source === 'not_checked') return 'Not checked yet';
  return 'Not configured';
}

const names = (v: unknown): v is string[] => Array.isArray(v) && v.every((n) => typeof n === 'string');

/** Asks the gateway to look in the key store. `null` when no answer can be read. */
export async function checkSavedKeys(): Promise<Looked | null> {
  try {
    const res = await fetch('/api/providers/saved-keys/check', { method: 'POST' });
    if (!res.ok) return null;
    const body = await res.json();
    return names(body?.found) && names(body.not_found) && names(body.not_checked) ? body : null;
  } catch {
    return null;
  }
}

/** What came of a check, with the names that were not checked said. */
export function lookedWords(looked: Looked, providers: ApiProviderStatus[]): string {
  const named = (ids: string[]) =>
    ids
      .map((id) => providers.find((p) => p.provider === id)?.display_name ?? (id === 'ollama_cloud' ? 'Ollama Cloud' : id))
      .join(', ');
  const said = [
    looked.found.length ? `Found saved keys: ${named(looked.found)}.` : '',
    looked.not_checked.length ? `Not checked: ${named(looked.not_checked)}. You can check again.` : '',
  ].filter(Boolean);
  return said.join(' ') || 'Checked. No saved key found.';
}

/** One check at a time. `after` reads what may have changed again. */
export function useSavedKeys(after: () => void) {
  const [state, setState] = useState<{ checking: boolean; said: string; missing: string[] }>({
    checking: false,
    said: '',
    missing: [],
  });
  /** Checks that have ended, answered or not. */
  const [done, setDone] = useState(0);
  const busy = useRef(false);

  const check = async (providers: ApiProviderStatus[]) => {
    if (busy.current) return;
    busy.current = true;
    setState({ checking: true, said: '', missing: [] });
    const looked = await checkSavedKeys();
    busy.current = false;
    setState({
      checking: false,
      said: looked ? lookedWords(looked, providers) : NOT_CONFIRMED,
      missing: looked?.not_found ?? [],
    });
    setDone((n) => n + 1);
    after();
  };

  return { ...state, done, check };
}
