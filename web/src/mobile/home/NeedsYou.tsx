import { useCallback, useEffect, useState, useSyncExternalStore } from 'react';
import { getJson, messageOf } from '../shell/reach';
import { switchLayout } from '../shell/layout';
import { ApprovalCardsSheet } from './ApprovalCardsSheet';
import { outcome, parsePhoneApprovals } from './approvalCards';
import { parseInboxLanes } from './normalize';

const EVERY_MS = 20000;

/** How many approvals wait, or null when that cannot be read. */
const approvalsWaiting = () =>
  getJson<unknown>('/api/phone/approvals', 'Could not load pending approvals.')
    .then((data) => parsePhoneApprovals(data)?.length ?? null)
    .catch(() => null);

/** What needs the owner. A count that could not be read is never shown as 0. */
export function NeedsYou({ active, reachable }: { active: boolean; reachable: boolean }) {
  const [state, setState] = useState<{ waiting: number; working: number; approvals: number | null } | { problem: string } | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);
  const said = useSyncExternalStore(outcome.subscribe, outcome.get);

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
        // Waiting also counts questions and key requests, which are not reviewed here.
        const approvals = parsed.waiting > 0 ? await approvalsWaiting() : 0;
        if (!stale && mine === seq) setState({ ...parsed, approvals });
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
              {state.approvals !== 0 && (
                <button type="button" className="m-pill m-strong" onClick={() => setSheetOpen(true)}>
                  Review approvals
                </button>
              )}
              <button type="button" className="m-text-button" onClick={() => switchLayout('full')}>
                Full layout
              </button>
            </span>
          )}
        </>
      )}
      {/* Always there, so a screen reader hears what appears in it. */}
      <div role="status">
        {said.map((one) => (
          <p key={one.id}>
            {one.text}{' '}
            <button type="button" className="m-text-button" onClick={() => outcome.dismiss(one.id)}>
              OK
            </button>
          </p>
        ))}
      </div>
      {sheetOpen && active && reachable && (
        <ApprovalCardsSheet onClose={() => setSheetOpen(false)} onDecided={handleDecided} />
      )}
    </section>
  );
}
