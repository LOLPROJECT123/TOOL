// "Check for saved keys", under a list of providers and their keys.

import type { ApiProviderStatus } from '../types';
import { CHECK_AGAIN, CHECK_BUTTON, MAY_ASK, type useSavedKeys } from './savedKeys';

interface Props {
  providers: ApiProviderStatus[];
  keys: ReturnType<typeof useSavedKeys>;
}

export function SavedKeysCheck({ providers, keys }: Props) {
  // It stays after a check here: a closed password dialog can answer as if
  // there were no key.
  const checked = keys.done > 0;
  return (
    <div style={{ marginBottom: 10 }}>
      {(checked || providers.some((p) => p.auth_source === 'not_checked')) && (
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, alignItems: 'center' }}>
          <button
            type="button"
            className="btn sm"
            aria-disabled={keys.checking || undefined}
            onClick={() => void keys.check(providers)}
          >
            {keys.checking ? 'Checking…' : checked ? CHECK_AGAIN : CHECK_BUTTON}
          </button>
          <span className="muted-sm">{MAY_ASK}</span>
        </div>
      )}
      <p role="status" className="muted-sm">
        {keys.said}
      </p>
    </div>
  );
}
