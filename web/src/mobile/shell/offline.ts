import { useEffect, useState } from 'react';

const WHEN_DOWN_MS = 4000;
const WHEN_UP_MS = 20000;

/** False while the gateway does not answer. */
export function useReachable(): boolean {
  const [reachable, setReachable] = useState(true);
  useEffect(() => {
    let stopped = false;
    let timer: number | undefined;
    let looking = false;
    const look = async () => {
      if (looking || stopped) return;
      looking = true;
      window.clearTimeout(timer);
      let ok = false;
      try {
        const res = await fetch('/api/health', { signal: AbortSignal.timeout(8000) });
        // A refusal is an answer; a proxy's "nobody there" is not.
        ok = res.status < 500;
      } catch {
        ok = false;
      }
      looking = false;
      if (stopped) return;
      setReachable(ok);
      timer = window.setTimeout(look, ok ? WHEN_UP_MS : WHEN_DOWN_MS);
    };
    void look();
    window.addEventListener('online', look);
    window.addEventListener('offline', look);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      window.removeEventListener('online', look);
      window.removeEventListener('offline', look);
    };
  }, []);
  return reachable;
}

/**
 * The existing service worker stores only what is fetched while it controls
 * the page. The first visit's files were fetched before that, so fetch them
 * once more: the shell can then open without the gateway.
 */
export function keepShellFiles() {
  const worker = navigator.serviceWorker;
  if (!worker || worker.controller) return;
  worker.addEventListener(
    'controllerchange',
    () => {
      for (const { name } of performance.getEntriesByType('resource')) {
        const url = new URL(name, window.location.origin);
        if (url.origin === window.location.origin && url.pathname.startsWith('/assets/')) {
          void fetch(url.pathname).catch(() => {});
        }
      }
    },
    { once: true },
  );
}
