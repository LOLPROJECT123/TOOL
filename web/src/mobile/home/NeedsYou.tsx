import { useEffect, useState } from 'react';
import { getJson, messageOf } from '../shell/reach';
import { switchLayout } from '../shell/layout';

interface Lane {
  key: string;
  count: number;
}

const EVERY_MS = 20000;

/** What needs the owner. A count that could not be read is never shown as 0. */
export function NeedsYou({ active, reachable }: { active: boolean; reachable: boolean }) {
  const [state, setState] = useState<{ waiting: number; working: number } | { problem: string } | null>(null);

  useEffect(() => {
    if (!active) return;
    if (!reachable) return;
    let stale = false;
    const look = async () => {
      try {
        const { lanes } = await getJson<{ lanes: Lane[] }>('/api/inbox/lanes', 'Could not check what needs you.');
        const count = (key: string) => lanes.find((l) => l.key === key)?.count;
        const waiting = count('waiting');
        const working = count('working');
        if (waiting === undefined || working === undefined) throw new Error('lanes');
        if (!stale) setState({ waiting, working });
      } catch (e) {
        if (!stale) setState({ problem: messageOf(e, 'Could not check what needs you.') });
      }
    };
    void look();
    const timer = window.setInterval(look, EVERY_MS);
    return () => {
      stale = true;
      window.clearInterval(timer);
    };
  }, [active, reachable]);

  return (
    <section className="m-strip" aria-label="What needs you">
      {!reachable ? (
        <span>What needs you is not known: Harness can't be reached.</span>
      ) : !state ? (
        <span>Checking what needs you…</span>
      ) : 'problem' in state ? (
        <span>{state.problem}</span>
      ) : (
        <>
          <span>
            <strong>{state.waiting}</strong> waiting for you · <strong>{state.working}</strong> working
          </span>
          {state.waiting > 0 && (
            <button type="button" className="m-text-button" onClick={() => switchLayout('full')}>
              Answer in the full layout
            </button>
          )}
        </>
      )}
    </section>
  );
}
