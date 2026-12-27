import { useCallback, useEffect, useRef, useState } from 'react';
import { onShownAgain } from '../../../components/shownAgain';
import { onPaired, onSignOut } from '../../shell/reach';
import { laterToday, nextChange, readReminders, readTasks, type Read, type Task } from './read';

/** A part that is absent is still being read. */
interface Today {
  reminders?: Read<{ id: string; title: string }[]>;
  tasks?: Read<Task[]>;
}

const SHOWN = 3;
/** Coming back says "visible" and "focus": both within this are one return. */
const ONE_RETURN_MS = 100;
const wrap = { overflowWrap: 'anywhere' } as const;
const clock = (at: Date) => at.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });

/**
 * Due reminders and the tasks of later today, on Home. It reads when it is
 * shown and shown again, and changes nothing. `open` goes to a screen under More.
 */
export function Agenda({ active, reachable, open }: { active: boolean; reachable: boolean; open: (screen: string) => void }) {
  /** `null`: a sign-out took it away. */
  const [today, setToday] = useState<Today | null>({});
  /** The moment "later today" is counted from. */
  const [now, setNow] = useState(() => new Date());
  const asked = useRef(0);
  /** Answers still on their way are no longer wanted. */
  const drop = useCallback(() => void asked.current++, []);

  const look = useCallback(() => {
    const mine = ++asked.current;
    const put = (part: Today) => {
      if (mine === asked.current) setToday((was) => ({ ...was, ...part }));
    };
    void readReminders().then((reminders) => put({ reminders }));
    void readTasks().then((tasks) => put({ tasks }));
  }, []);

  useEffect(
    () =>
      onSignOut(() => {
        drop();
        setToday(null);
      }),
    [drop],
  );

  useEffect(() => {
    if (!active || !reachable) return;
    look();
    let soon: number | undefined;
    const stopShown = onShownAgain(() => {
      window.clearTimeout(soon);
      soon = window.setTimeout(look, ONE_RETURN_MS);
    });
    const stopPaired = onPaired(look);
    return () => {
      drop();
      window.clearTimeout(soon);
      stopShown();
      stopPaired();
    };
  }, [active, reachable, look, drop]);

  // One timer, for when the next task time passes or the day ends. No read.
  const tasks = today?.tasks;
  useEffect(() => {
    if (!active || typeof tasks !== 'object') return;
    const timer = window.setTimeout(() => setNow(new Date()), nextChange(tasks.got, now).getTime() - Date.now());
    return () => window.clearTimeout(timer);
  }, [active, tasks, now]);

  if (!active) return null;
  if (!reachable) {
    return (
      <section aria-label="Today">
        <p>Could not check today: Harness can't be reached.</p>
      </section>
    );
  }
  if (!today) return null;

  const { reminders } = today;
  // A device that may see neither is told so by "What needs you" above.
  if (reminders === 'denied' && tasks === 'denied') return null;

  const part = <T extends { id: string; title: string; at?: Date }>(
    state: Read<T[]> | undefined,
    what: string,
    said: (items: T[]) => [items: T[], words: string],
  ) => {
    if (state === 'denied') return <p>This device may not see {what}.</p>;
    let body;
    if (state === undefined) body = <p>Checking {what}…</p>;
    else if (state === 'failed') body = <p>Could not check {what}.</p>;
    else {
      const [items, words] = said(state.got);
      body = (
        <>
          <p>{words}</p>
          {items.length > 0 && (
            <ul>
              {items.slice(0, SHOWN).map((item) => (
                <li key={item.id} style={wrap}>
                  {item.title}
                  {item.at && `, ${clock(item.at)}`}
                </li>
              ))}
            </ul>
          )}
          {items.length > SHOWN && <p>and {items.length - SHOWN} more</p>}
        </>
      );
    }
    // The button stays whatever was read, so the focus has a place.
    return (
      <>
        {body}
        <button type="button" className="m-text-button" aria-label={`Open Scheduled: ${what}`} onClick={() => open('scheduled')}>
          Open Scheduled
        </button>
      </>
    );
  };

  return (
    <section aria-label="Today">
      <h2 className="m-subhead">Today</h2>
      {part(reminders, 'reminders', (due) => [
        due,
        due.length === 0 ? 'No reminders are due.' : due.length === 1 ? '1 reminder is due' : `${due.length} reminders are due`,
      ])}
      {part(tasks, 'tasks', (all) => {
        const later = laterToday(all, now);
        const count = later.length === 1 ? '1 task has' : `${later.length} tasks have`;
        return [later, later.length === 0 ? 'No tasks have a time later today.' : `${count} a time later today`];
      })}
    </section>
  );
}
