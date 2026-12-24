import { useCallback, useEffect, useRef, useState } from 'react';
import { getJson, messageOf } from '../shell/reach';
import type { SessionRecord } from '../../types';
import { normalizeSessions } from './normalize';

const COULD_NOT = 'Could not load your chats.';

/** The chat list. Kept in memory only: nothing of it is stored on the device. */
/** `onFirst` is given the first list that arrives. */
export function useSessions(reachable: boolean, onFirst: (list: SessionRecord[]) => void) {
  const first = useRef<typeof onFirst | null>(onFirst);
  const mountedRef = useRef(true);
  const reqSeqRef = useRef(0);
  const [sessions, setSessions] = useState<SessionRecord[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const refresh = useCallback(() => {
    const req = ++reqSeqRef.current;
    return getJson<SessionRecord[]>('/api/sessions', COULD_NOT).then(
      (raw) => {
        if (!mountedRef.current || req !== reqSeqRef.current) return;
        const list = normalizeSessions(raw);
        if (!list) {
          setProblem(COULD_NOT);
          return;
        }
        first.current?.(list);
        first.current = null;
        setSessions(list);
        setProblem(null);
      },
      (e) => {
        if (!mountedRef.current || req !== reqSeqRef.current) return;
        setProblem(messageOf(e, COULD_NOT));
      },
    );
  }, []);

  useEffect(() => {
    if (!reachable) return;
    let cancelled = false;
    const req = ++reqSeqRef.current;
    void getJson<SessionRecord[]>('/api/sessions', COULD_NOT).then(
      (raw) => {
        if (cancelled || !mountedRef.current || req !== reqSeqRef.current) return;
        const list = normalizeSessions(raw);
        if (!list) {
          setProblem(COULD_NOT);
          return;
        }
        first.current?.(list);
        first.current = null;
        setSessions(list);
        setProblem(null);
      },
      (e) => {
        if (cancelled || !mountedRef.current || req !== reqSeqRef.current) return;
        setProblem(messageOf(e, COULD_NOT));
      },
    );
    return () => {
      cancelled = true;
    };
  }, [reachable]);

  return { sessions, problem, refresh };
}
