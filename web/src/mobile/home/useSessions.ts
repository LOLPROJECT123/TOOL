import { useCallback, useEffect, useRef, useState } from 'react';
import { getJson, messageOf } from '../shell/reach';
import type { SessionRecord } from '../../types';

const COULD_NOT = 'Could not load your chats.';

/** The chat list. Kept in memory only: nothing of it is stored on the device. */
/** `onFirst` is given the first list that arrives. */
export function useSessions(reachable: boolean, onFirst: (list: SessionRecord[]) => void) {
  const first = useRef<typeof onFirst | null>(onFirst);
  const [sessions, setSessions] = useState<SessionRecord[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);

  const refresh = useCallback(
    () =>
      getJson<SessionRecord[]>('/api/sessions', COULD_NOT).then(
        (list) => {
          first.current?.(list);
          first.current = null;
          setSessions(list);
          setProblem(null);
        },
        (e) => setProblem(messageOf(e, COULD_NOT)),
      ),
    [],
  );

  useEffect(() => {
    if (reachable) void refresh();
  }, [reachable, refresh]);

  return { sessions, problem, refresh };
}
