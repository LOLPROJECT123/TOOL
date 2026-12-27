import { useCallback, useEffect, useState } from 'react';
import { getJson, messageOf } from '../shell/reach';
import { switchLayout } from '../shell/layout';
import { ApprovalCardsSheet } from './ApprovalCardsSheet';
import { parseInboxLanes } from './normalize';

const EVERY_MS = 20000;

/** What needs the owner. A count that could not be read is never shown as 0. */
export function NeedsYou({ active, reachable }: { active: boolean; reachable: boolean }) {
  const [state, setState] = useState<{ waiting: number; working: number } | { problem: string } | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);

  const handleDecided = useCallback(() => {
    setRefreshTick((t) => t + 1);
  }, []);

  useEffect(() => {
    if (!active) return;
    if (!reachable) return;
    let stale = false;
    let seq = 0;
    const look = async () => {
      const mine = ++seq;
      try {
        const data = await getJson<unknown>('/api/inbox/lanes', 'Could not check what needs you.');
        const parsed = parseInboxLanes(data);
        if (!parsed) throw new Error('lanes');
        if (!stale && mine === seq) setState(parsed);
      } catch (e) {
        if (!stale && mine === seq) setState({ problem: messageOf(e, 'Could not check what needs you.') });
      }
    };
    void look();
    const timer = window.setInterval(look, EVERY_MS);
    return () => {
      stale = true;
      window.clearInterval(timer);
    };
  }, [active, reachable, refreshTick]);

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
            <span style={{ display: 'inline-flex', flexWrap: 'wrap', gap: '0.5rem', alignItems: 'center' }}>
              <button type="button" className="m-pill m-strong" onClick={() => setSheetOpen(true)}>
                Review approvals
              </button>
              <button type="button" className="m-text-button" onClick={() => switchLayout('full')}>
                Full layout
              </button>
            </span>
          )}
        </>
      )}
      {sheetOpen && active && reachable && (
        <ApprovalCardsSheet onClose={() => setSheetOpen(false)} onDecided={handleDecided} />
      )}
    </section>
  );
}
