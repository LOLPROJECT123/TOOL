import { useEffect, useState, useSyncExternalStore } from 'react';
import { getJson } from '../shell/reach';
import { switchLayout } from '../shell/layout';
import { waiting } from '../shell/waiting';
import { ApprovalCardsSheet } from './ApprovalCardsSheet';
import { outcome, parsePhoneApprovals } from './approvalCards';

/** How many approvals wait, or null when that cannot be read. */
const approvalsWaiting = () =>
  getJson<unknown>('/api/phone/approvals', 'Could not load pending approvals.')
    .then((data) => parsePhoneApprovals(data)?.length ?? null)
    .catch(() => null);

/** What needs the owner. A count that could not be read is never shown as 0. */
export function NeedsYou({ active, reachable }: { active: boolean; reachable: boolean }) {
  // Read by one reader with the badges of the shell.
  const state = useSyncExternalStore(waiting.subscribe, waiting.get);
  /** Approvals among `of` waiting requests; `n` is null when that cannot be read. */
  const [read, setRead] = useState<{ of: number; n: number | null } | null>(null);
  const count = state && 'waiting' in state ? state.waiting : 0;
  // Nothing waits, or that is not known: what was read no longer holds.
  if (read && count === 0) setRead(null);
  // While the same count is read again, the last answer stands.
  const review = read !== null && read.of === count && read.n !== 0;
  const [sheetOpen, setSheetOpen] = useState(false);
  const said = useSyncExternalStore(outcome.subscribe, outcome.get);

  useEffect(() => {
    waiting.reach(reachable);
    if (active) waiting.ask();
  }, [active, reachable]);

  // Waiting also counts questions and key requests, which are not reviewed here.
  useEffect(() => {
    if (!active || !reachable || !state || !('waiting' in state) || state.waiting === 0) return;
    let stale = false;
    const of = state.waiting;
    void approvalsWaiting().then((n) => {
      if (!stale) setRead({ of, n });
    });
    return () => {
      stale = true;
    };
  }, [active, reachable, state]);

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
              {review && (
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
        <ApprovalCardsSheet onClose={() => setSheetOpen(false)} onDecided={waiting.askAgain} />
      )}
    </section>
  );
}
