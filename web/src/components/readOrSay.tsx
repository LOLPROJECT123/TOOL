// Reading for a panel so that a read that failed is never taken for an empty one.

import { useEffect, useRef, useState } from 'react';

export type Problem = 'failed' | 'signed-out' | 'not-allowed';

export interface Read<T> {
  /** The last good answer; null before one, and after "signed out" or "not allowed".
   *  It stays after another failure, so look at `problem` before showing it. */
  data: T | null;
  /** Set by a failed read and kept until a later read succeeds. */
  problem: Problem | null;
  /** What the gateway said of the failure, when it said anything. */
  why: string;
  reading: boolean;
  again: () => Promise<void>;
}

export const lists = (body: unknown, ...names: string[]) =>
  names.every((n) => Array.isArray((body as Record<string, unknown> | null)?.[n]));

/** One read, with why it failed. For a panel that keeps its own state. */
export async function readOnce<T>(url: string, fits: (body: unknown) => boolean) {
  let data: T | null = null;
  let problem: Problem | null = null;
  let why = '';
  try {
    const res = await fetch(url);
    const body = await res.json().catch(() => null);
    if (res.ok && fits(body)) data = body as T;
    else {
      problem = res.status === 401 ? 'signed-out' : res.status === 403 ? 'not-allowed' : 'failed';
      if (!res.ok && typeof body?.error === 'string') why = body.error;
    }
  } catch {
    problem = 'failed';
  }
  return { data, problem, why };
}

const NONE = { url: null as string | null, data: null, problem: null, why: '', reading: false };

/** Reads `url` at first and whenever it changes (null: not yet). Only the answer
 *  to the newest read counts; `done` gets it, or null when that read failed. */
export function useRead<T>(url: string | null, fits: (body: unknown) => boolean, done?: (data: T | null) => void): Read<T> {
  const [state, setState] = useState<{ url: string | null; data: T | null; problem: Problem | null; why: string; reading: boolean }>(NONE);
  const newest = useRef(0);
  // An action keeps the `again` of the screen it began on; it must read the
  // address of the screen there is when it ends.
  const current = useRef(url);
  current.current = url;

  const again = async () => {
    const url = current.current;
    if (url === null) return;
    const mine = ++newest.current;
    setState((s) => ({ ...(s.url === url ? s : NONE), url, reading: true }));
    const { data, problem, why } = await readOnce<T>(url, fits);
    if (mine !== newest.current) return;
    setState((s) => ({ url, data: problem === 'failed' ? s.data : data, problem, why, reading: false }));
    done?.(data);
  };

  useEffect(() => {
    void again();
    // A read under way is dropped when the address changes or the page is left.
    return () => {
      newest.current++;
    };
  }, [url]);

  return { ...(state.url === url ? state : NONE), again };
}

/** Reads again, and if the button that asked for it had the keyboard focus and
 *  is gone because the reads succeeded, moves the focus to its section. */
async function readAgain(retry: Read<unknown>[], button: HTMLElement | undefined) {
  const had = !!button && document.activeElement === button;
  const region = button?.closest<HTMLElement>('[role="status"]');
  // Parts that one read brings share its function, which is then asked once.
  await Promise.all([...new Set(retry.map((r) => r.again))].map((again) => again()));
  if (!had || !region) return;
  // After the screen has taken in the answers.
  window.setTimeout(() => {
    if (button.isConnected || document.activeElement !== document.body) return;
    const to = region.parentElement?.querySelector<HTMLElement>('h3, h4') ?? region;
    to.tabIndex = -1;
    to.focus();
  }, 0);
}

/** Says which of these reads failed and offers them again. The status region is
 *  always there, so that what appears in it is announced. `older` is set while
 *  what was read before is still on the screen. */
export function readNote(parts: [name: string, read: Read<unknown>][], older = false, padding?: string) {
  const failed = parts.filter(([, r]) => r.problem);
  const names = failed.map(([name]) => name).join(', ').replace(/, ([^,]*)$/, ' and $1');
  const what = names.charAt(0).toUpperCase() + names.slice(1);
  const has = (problem: Problem) => failed.some(([, r]) => r.problem === problem);
  const retry = failed.filter(([, r]) => r.problem === 'failed');
  const reading = failed.some(([, r]) => r.reading);
  const why = has('signed-out')
    ? ': this browser is not signed in. Sign in again.'
    : has('not-allowed')
      ? ': you are not allowed to see it.'
      : `.${failed[0]?.[1].why ? ` ${failed[0][1].why}` : ''}`;
  return (
    // Always here, so padding goes to the sides only: empty it takes no room.
    <div role="status" style={{ fontSize: 12, padding }}>
      {failed.length > 0 && (
        <p>
          {/* Taken out while reading, so that a second failure is announced too. */}
          {!reading && `${what} could not be read${why}${older && retry.length ? ' What is shown is from the last time it was read.' : ''} `}
          {/* Not `disabled`, which would drop the keyboard focus. */}
          {retry.length > 0 && (
            <button
              type="button"
              className="btn sm"
              aria-disabled={reading}
              onClick={(e) => {
                if (!reading) void readAgain(retry.map(([, r]) => r), e?.currentTarget);
              }}
            >
              {reading ? 'Reading…' : 'Try again'}
            </button>
          )}
        </p>
      )}
    </div>
  );
}
