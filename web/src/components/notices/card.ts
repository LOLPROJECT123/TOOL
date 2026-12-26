// What the section holds and does. The notices are read when it is opened,
// when the owner asks again and after a change, and at no other time.

import { answerLost, GatewayProblem, getJson, onSignOut, postJson, SIGNED_OUT } from '../../mobile/shell/reach';
import { parseLimits, parseReport, type Notice, type Report } from './logic';

const COULD_NOT = 'Could not read the notices.';

export interface View {
  /** `null` until an answer was read. */
  report: Report | null;
  reading: boolean;
  /** Why the last read failed. */
  problem: string;
  /** How the last change ended, or what is being done. */
  status: string;
  busy: boolean;
  /** Keys of the notices whose details are shown. */
  shown: readonly string[];
}

const CLOSED: View = { report: null, reading: false, problem: '', status: '', busy: false, shown: [] };

const reasonOf = (e: unknown) => (e instanceof GatewayProblem ? e.message : '');
const lost = (e: unknown) => answerLost(e instanceof GatewayProblem ? e.status : null);

export function createNotices() {
  let view: View = CLOSED;
  const listeners = new Set<() => void>();
  const set = (next: Partial<View>) => {
    view = { ...view, ...next };
    for (const listener of listeners) listener();
  };

  let open = false;
  // Raised on close, sign-out and each read, so that a late answer changes nothing.
  let turn = 0;
  // Closings and sign-outs: after one, how a change ended is no longer told.
  let endings = 0;

  async function read(): Promise<void> {
    const mine = ++turn;
    set({ reading: true });
    try {
      const report = parseReport(await getJson<unknown>('/api/notices', COULD_NOT));
      if (mine !== turn) return;
      if (!report) throw new GatewayProblem(200, COULD_NOT);
      set({ report, reading: false, problem: '' });
    } catch (e) {
      if (mine !== turn) return;
      // What was read before may no longer be true, so it goes.
      set({ report: null, reading: false, problem: reasonOf(e) || COULD_NOT });
    }
  }

  const empty = (next: Partial<View>) => {
    turn += 1;
    view = CLOSED;
    set(next);
  };
  const close = () => {
    open = false;
    endings += 1;
    empty({});
  };
  // Another owner may sign in: nothing of this one stays. The section may stay
  // on screen, so it can be asked again.
  onSignOut(() => {
    endings += 1;
    empty(open ? { problem: SIGNED_OUT } : {});
  });

  /** One change at a time, then a fresh read. */
  async function change(doing: string, unsure: string, refused: string, send: () => Promise<string>): Promise<void> {
    if (!open || view.busy) return;
    const asked = endings;
    set({ busy: true, status: doing });
    let status: string;
    try {
      status = await send();
    } catch (e) {
      status = lost(e) ? unsure : `${refused} ${reasonOf(e)}`.trim();
    }
    // How it ended belongs to whoever asked for it, where they asked.
    if (asked !== endings) return;
    set({ busy: false, status });
    await read();
  }

  return {
    get: () => view,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    async open() {
      if (open) return;
      open = true;
      await read();
    },
    close,
    async refresh() {
      if (!open || view.reading) return;
      set({ status: '' });
      await read();
    },
    toggle(key: string) {
      set({ shown: view.shown.includes(key) ? view.shown.filter((k) => k !== key) : [...view.shown, key] });
    },
    putAway(notice: Notice) {
      return change(
        'Putting the notice away…',
        'Could not confirm that the notice was put away.',
        'Could not put the notice away.',
        async () => {
          const answer = await getJson<{ ok?: unknown }>(
            `/api/notices/${encodeURIComponent(notice.key)}/put-away`,
            'The request was refused',
            postJson({ event: notice.event }),
          );
          if (answer.ok !== true) throw new GatewayProblem(200, COULD_NOT);
          return 'The notice was put away.';
        },
      );
    },
    /** An empty `limit` removes the limit. */
    saveLimit(provider: string, currency: string, limit: string) {
      const removing = limit === '';
      return change(
        removing ? 'Removing the limit…' : 'Saving the limit…',
        `Could not confirm that the limit was ${removing ? 'removed' : 'saved'}.`,
        `Could not ${removing ? 'remove' : 'save'} the limit.`,
        async () => {
          const answer = await getJson<{ limits?: unknown }>(
            `/api/notices/low-balance/${encodeURIComponent(provider)}`,
            'The request was refused',
            postJson({ currency, limit }, 'PUT'),
          );
          if (!parseLimits(answer.limits)) throw new GatewayProblem(200, COULD_NOT);
          return removing ? 'The limit was removed.' : 'The limit was saved.';
        },
      );
    },
  };
}

export type Notices = ReturnType<typeof createNotices>;
