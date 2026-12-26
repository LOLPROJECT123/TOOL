// What the card holds and does. It reads when it is opened, on Refresh and
// after a change, and at no other time.

import { answerLost, GatewayProblem, getJson, onSignOut, postJson } from '../../mobile/shell/reach';
import { parseStatus, type Status } from './logic';

export const ROUTE = '/api/plan-usage';
export const OWNER_ONLY = 'Only the owner can see this.';
export const UNCONFIRMED = 'Could not confirm the change.';
export const NOT_UNDERSTOOD = 'Unreadable: the answer from TOOL could not be understood.';
const READING = 'Reading the plan report…';
const COULD_NOT_READ = 'Could not read the plan report';
const WAS_READ = 'The plan report was read.';

export type Copied = { which: 'block' | 'line'; ok: boolean };

export interface View {
  /** `null` until an answer was understood. */
  data: Status | null;
  /** When `data` was last read. */
  readAt: number | null;
  reading: boolean;
  changing: boolean;
  /** Why the last read failed. */
  problem: string;
  /** For the status line. */
  status: string;
  /** The owner switched it off here. */
  wantedOff: boolean;
  /** Whether the setup is unfolded; `null` while it is off. */
  setupOpen: boolean | null;
  /** To "do you already have a status line?". */
  answer: 'no' | 'yes' | null;
  copied: Copied | null;
}

const START: View = {
  data: null,
  readAt: null,
  reading: false,
  changing: false,
  problem: '',
  status: '',
  wantedOff: false,
  setupOpen: null,
  answer: null,
  copied: null,
};

type Write = (text: string) => Promise<void>;
/** Absent outside a secure page; the call then fails and is said. */
const toClipboard: Write = async (text) => navigator.clipboard.writeText(text);

/** An answer that is not in the known form counts as none. */
async function ask(init?: RequestInit): Promise<Status> {
  let raw: unknown;
  try {
    raw = await getJson<unknown>(ROUTE, COULD_NOT_READ, init);
  } catch (e) {
    if (e instanceof GatewayProblem && e.status === 200) throw new GatewayProblem(200, NOT_UNDERSTOOD);
    throw e;
  }
  const status = parseStatus(raw);
  if (!status) throw new GatewayProblem(200, NOT_UNDERSTOOD);
  return status;
}

const statusOf = (e: unknown) => (e instanceof GatewayProblem ? e.status : null);
const reasonOf = (e: unknown) => (e instanceof GatewayProblem ? e.message : `${COULD_NOT_READ}.`);
const refusedToSee = (status: number | null) => status === 401 || status === 403;

export function createCard(write: Write = toClipboard, now: () => number = Date.now) {
  let view: View = START;
  const listeners = new Set<() => void>();
  const set = (next: Partial<View>) => {
    view = { ...view, ...next };
    for (const listener of listeners) listener();
  };

  let opened = false;
  // Raised on close, so that an answer for a closed card changes nothing.
  let opening = 0;
  // Orders reads against each other and against changes.
  let tick = 0;
  let applied = 0;
  let waiting = 0;

  const apply = (data: Status) => {
    const same = JSON.stringify(data.setup) === JSON.stringify(view.data?.setup);
    set({
      data,
      readAt: now(),
      problem: '',
      // Decided once per switching on, so that a later read folds nothing away.
      setupOpen: data.enabled ? (view.setupOpen ?? !data.reported) : null,
      ...(!same && { copied: null }),
    });
  };

  const failed = (e: unknown) => {
    const status = statusOf(e);
    if (refusedToSee(status)) {
      const words = status === 403 ? OWNER_ONLY : reasonOf(e);
      set({ data: null, problem: words, status: words, copied: null });
    } else {
      set({ problem: reasonOf(e) });
    }
  };

  /** True when this read's answer is the one now shown. */
  async function read(): Promise<boolean> {
    const mine = opening;
    const started = ++tick;
    waiting += 1;
    set({ reading: true });
    let outcome: { data: Status } | { error: unknown };
    try {
      outcome = { data: await ask() };
    } catch (error) {
      outcome = { error };
    }
    if (mine !== opening) return false;
    waiting -= 1;
    set({ reading: waiting > 0 });
    if (started < applied) return false;
    applied = started;
    if ('error' in outcome) {
      failed(outcome.error);
      return false;
    }
    apply(outcome.data);
    return true;
  }

  /** A read whose outcome is told on the status line, after `before`. */
  async function readAndSay(before: string, done: string) {
    const mine = opening;
    set({ status: before ? before : READING });
    const ok = await read();
    if (mine !== opening) return;
    if (ok) {
      if (done) set({ status: done });
    } else if (view.problem && !view.status.endsWith(view.problem)) {
      set({ status: before ? `${before} ${view.problem}` : view.problem });
    }
  }

  const close = () => {
    opened = false;
    opening += 1;
    waiting = 0;
    // A change still on its way stays busy, so that it is not sent twice.
    view = { ...START, changing: view.changing };
    set({});
  };

  /** A change that ended after the card was left: free again, and read anew. */
  async function endedLate() {
    set({ changing: false });
    if (opened) await readAndSay('', WAS_READ);
  }
  // What was read belonged to the owner who was signed in.
  onSignOut(() => {
    const was = opened;
    close();
    opened = was;
  });

  return {
    get: () => view,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    /** The clock the read time is told by. */
    now,
    async open() {
      if (opened) return;
      opened = true;
      await readAndSay('', WAS_READ);
    },
    close,
    async refresh() {
      if (view.reading || view.changing) return;
      await readAndSay('', WAS_READ);
    },
    async setOn(on: boolean) {
      const data = view.data;
      if (view.changing || !data || on === data.enabled) return;
      if (on && (!data.available || data.setup === null)) return;
      const mine = opening;
      set({ changing: true, wantedOff: !on, copied: null, status: on ? 'Turning on…' : 'Turning off…' });
      try {
        const next = await ask(postJson({ enabled: on }, 'PUT'));
        if (mine !== opening) return endedLate();
        // Reads begun before this answer are older than it.
        applied = ++tick;
        apply(next);
        set({ changing: false, status: `Plan usage reported by Claude Code is ${next.enabled ? 'on' : 'off'}.` });
      } catch (e) {
        if (mine !== opening) return endedLate();
        applied = ++tick;
        const status = statusOf(e);
        if (refusedToSee(status)) {
          set({ changing: false });
          failed(e);
        } else if (answerLost(status)) {
          await readAndSay(UNCONFIRMED, '');
          // Also when the card was left during that read.
          set({ changing: false });
        } else {
          set({ changing: false, wantedOff: false, status: `Could not turn it ${on ? 'on' : 'off'}. ${reasonOf(e)}` });
        }
      }
    },
    choose(answer: 'no' | 'yes') {
      set({ answer, copied: null });
    },
    unfold(open: boolean) {
      if (view.setupOpen !== null && view.setupOpen !== open) set({ setupOpen: open });
    },
    /** `select` marks the text, for copying by hand when the clipboard fails. */
    async copy(which: Copied['which'], text: string, select: () => void) {
      const mine = opening;
      set({ copied: null });
      let ok = true;
      try {
        await write(text);
      } catch {
        ok = false;
      }
      if (mine !== opening) return;
      set({ copied: { which, ok } });
      if (!ok) select();
    },
  };
}

export type Card = ReturnType<typeof createCard>;
