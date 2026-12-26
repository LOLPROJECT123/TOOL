import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AIRPLANE_ABOUT, AIRPLANE_BUTTON, AIRPLANE_ELSEWHERE, AIRPLANE_LIMITS, AIRPLANE_WORDS, readSwitch, turnSwitch,
  type AirplaneState, type MaySwitch,
} from './airplane.ts';

interface View {
  state: AirplaneState;
  may: MaySwitch;
  problem: string;
}

/**
 * The switch, where Local Only is set. `seen` is what the page around it last
 * read: the switch is read again when that changes. `failed` says that the
 * page's own last read did not work: nothing older is shown as current then.
 */
export function AirplaneSwitch({ className, bodyClass, seen, failed, onChanged }: { className?: string; bodyClass?: string; seen?: string; failed?: boolean; onChanged?: () => void }) {
  const [view, setView] = useState<View>({ state: 'loading', may: 'unknown', problem: '' });
  /** What a turn on its way was asked for. */
  const [busy, setBusy] = useState<boolean | null>(null);
  // An answer to an earlier question changes nothing.
  const asked = useRef(0);

  const read = useCallback(async () => {
    const mine = ++asked.current;
    const now = await readSwitch(fetch);
    if (mine === asked.current) setView((was) => ({ ...now, problem: was.problem }));
  }, []);

  useEffect(() => {
    // Something changed around it: what it said before is not current.
    setView((was) => ({ ...was, state: 'loading' }));
    void read();
  }, [read, seen]);

  const turn = async (on: boolean) => {
    if (busy !== null) return;
    const mine = ++asked.current;
    setBusy(on);
    // How it stood before is not current once a change is on its way.
    setView((was) => ({ ...was, state: 'loading', problem: '' }));
    const now = await turnSwitch(fetch, on);
    setBusy(null);
    if (mine === asked.current) setView(now);
    onChanged?.();
  };

  const { may, problem } = view;
  // While the page is reading again, nothing older is shown as current.
  const state = seen === 'loading' ? 'loading' : failed || seen === 'unreadable' ? 'unreadable' : view.state;
  // Turning it on is offered whenever it is not known to be on. A button that
  // was just pressed keeps its name until the answer is here.
  const next = busy !== null ? (busy ? 'off' : 'on') : state === 'on' ? 'on' : 'off';

  return (
    <div className={className}>
      <div className={bodyClass}>
        <strong>Airplane Mode</strong> <span role="status">{AIRPLANE_WORDS[state]}</span>{' '}
        {may !== 'no' && (
          <button
            type="button"
            className="btn sm"
            // Not `disabled`: that would take the keyboard off the button.
            aria-disabled={busy !== null || undefined}
            aria-label={`${AIRPLANE_BUTTON[next]} Airplane Mode`}
            onClick={() => void turn(next === 'off')}
          >
            {AIRPLANE_BUTTON[next]}
          </button>
        )}
        {state === 'unreadable' && (
          <button
            type="button"
            className="btn sm"
            onClick={() => {
              // The owner asked again: what a failed switch said is past.
              setView((was) => ({ ...was, state: 'loading', problem: '' }));
              void read();
              onChanged?.();
            }}
          >
            Retry
          </button>
        )}
        {may === 'no' && <small className="muted-sm" style={{ display: 'block' }}>{AIRPLANE_ELSEWHERE}</small>}
        <small className="muted-sm" style={{ display: 'block' }}>{AIRPLANE_ABOUT}</small>
        <small className="muted-sm" style={{ display: 'block' }}>{AIRPLANE_LIMITS}</small>
        {problem && <small role="alert" style={{ display: 'block', color: 'var(--danger-text)' }}>{problem}</small>}
      </div>
    </div>
  );
}
