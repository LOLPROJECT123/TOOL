// "Check what this model can do" (#118): what the page reads, says and sends.

import { errorText } from './engineSettings.ts';

export type Outcome = 'works' | 'does_not_work' | 'not_supported' | 'not_tested' | 'reported';
export type Standing = 'current' | 'no_server' | 'other_file' | 'other_program' | 'other_settings';
export type RunState = 'running' | 'done' | 'cancelled' | 'ended_early';

export interface CheckResult {
  check: string;
  outcome: Outcome;
  note: string;
  tries: number;
  differed: boolean;
}

export interface CheckRun {
  id: string;
  model_name: string;
  program: string;
  version: string | null;
  state: RunState;
  standing: Standing;
  started_at: string;
  results: CheckResult[];
}

export interface CheckView {
  server: { model_name: string; sha256: string; program: string; version: string | null } | null;
  running: string | null;
  runs: CheckRun[];
  /** Older ones that are stored and not listed. */
  more: number;
}

export const CHECK_NAMES: Record<string, string> = {
  plain: 'Plain reply',
  stream: 'Reply in parts (streaming)',
  json: 'JSON by a given form',
  one_tool: 'One tool call',
  several_tools: 'Several tool calls',
  limit: 'Stops at the limit',
  embeddings: 'Embeddings',
  pictures: 'Pictures',
  context_floor_64k: 'Context',
};

export const OUTCOME_TEXT: Record<Outcome, string> = {
  works: 'Works',
  does_not_work: 'Does not work',
  not_supported: 'Refused by the engine as it was started',
  not_tested: 'Not tested',
  reported: 'Reported by the server',
};

/** Stored results that judged the context as working or not read as a figure too. */
export function asReported(r: CheckResult): CheckResult {
  if (r.check !== 'context_floor_64k' || (r.outcome !== 'works' && r.outcome !== 'does_not_work')) return r;
  const read = /is (\d+) tokens/.exec(r.note)?.[1];
  if (read === undefined) return { ...r, outcome: 'reported' };
  const tokens = Number(read);
  const usual = tokens < 64_000 ? ', less than the 64,000 that coding agents usually want' : '';
  return { ...r, outcome: 'reported', note: `Context: ${tokens.toLocaleString('en-US')} tokens${usual}.` };
}

export const STANDING_TEXT: Record<Standing, string> = {
  current: 'For the server that runs now',
  no_server: 'No server runs now',
  other_file: 'Checked with another model file',
  other_program: 'Checked with another program',
  other_settings: 'Checked with other settings',
};

export const STATE_TEXT: Record<RunState, string> = {
  running: 'Checking',
  done: 'Finished',
  cancelled: 'Cancelled',
  ended_early: 'Ended early',
};

type Tried = Pick<CheckResult, 'outcome' | 'tries' | 'differed'>;

/** The result itself. It says so when only one of two tries worked. */
export function outcomeText(r: Tried): string {
  return r.outcome === 'works' && r.differed && r.tries > 1 ? 'Worked in 1 of 2 tries' : OUTCOME_TEXT[r.outcome];
}

/** What to add to the note when the tries differed and the result does not say it. */
export function triesText(r: Tried): string {
  return r.outcome !== 'works' && r.differed && r.tries > 1 ? 'The two tries ended differently' : '';
}

export const STANDING_UNKNOWN = 'Not known whether this is for the server that runs now';

/** After a failed read, what was current may not be any more. */
export function standingText(standing: Standing, unknown: boolean): string {
  return unknown ? STANDING_UNKNOWN : STANDING_TEXT[standing];
}

/** The one line that says where things are. */
export function statusText({ data, unknown }: Pick<CheckPage, 'data' | 'unknown'>): string {
  if (unknown) return 'Could not read the check results.';
  if (!data) return 'Reading the check results.';
  if (data.running) return 'Checking. This can take a few minutes.';
  const last = data.runs[0];
  const ended = last ? `The last check ${END_TEXT[last.state]}. ` : '';
  return (
    ended +
    (data.server ? `Ready to check ${data.server.model_name}.` : 'Start the llama.cpp server above and wait until it is ready.')
  );
}

const END_TEXT: Record<RunState, string> = {
  // A row still marked running while nothing runs was cut off.
  running: 'ended early',
  done: 'finished',
  cancelled: 'was cancelled',
  ended_early: 'ended early',
};

export const START_UNCONFIRMED = 'Could not confirm that the check was started.';
export const CANCEL_UNCONFIRMED = 'Could not confirm that the check was cancelled.';
export const DELETE_UNCONFIRMED = 'Could not confirm that the result was deleted.';

/** An answer that takes longer than this counts as none. */
const WAIT_MS = 10000;

type Send = (url: string, init: RequestInit) => Promise<Response>;

export interface CheckPage {
  /** The last answer the gateway gave. */
  data: CheckView | null;
  /** The latest read failed. */
  unknown: boolean;
  error: string;
  busy: boolean;
}

export function engineCheckStore(send: Send = (url, init) => fetch(url, init), waitMs = WAIT_MS) {
  let view: CheckPage = { data: null, unknown: false, error: '', busy: false };
  const listeners = new Set<() => void>();
  const set = (next: Partial<CheckPage>) => {
    view = { ...view, ...next };
    listeners.forEach((tell) => tell());
  };
  const ask = (path: string, method: string, body?: unknown) =>
    send(`/api/engine-check${path}`, {
      method,
      headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(waitMs),
    });

  // One read at a time, so an old answer never replaces a newer one. A read
  // asked for meanwhile is made afterwards.
  let reading: Promise<void> | null = null;
  let again = false;
  const read = async () => {
    do {
      again = false;
      try {
        const res = await ask('', 'GET');
        const data = res.ok ? await res.json() : null;
        const runs = Array.isArray(data?.runs)
          ? (data.runs as CheckRun[]).map((run) => ({ ...run, results: run.results.map(asReported) }))
          : null;
        set(runs ? { data: { ...data, runs }, unknown: false } : { unknown: true });
      } catch {
        set({ unknown: true });
      }
    } while (again);
    reading = null;
  };
  const refresh = () => {
    if (reading) again = true;
    else reading = read();
    return reading;
  };

  const act = async (path: string, method: string, unconfirmed: string, body?: unknown) => {
    if (view.busy) return;
    set({ busy: true, error: '' });
    try {
      const res = await ask(path, method, body);
      if (!res.ok) set({ error: await errorText(res) });
    } catch {
      set({ error: unconfirmed });
    } finally {
      await refresh();
      set({ busy: false });
    }
  };

  return {
    get: () => view,
    subscribe(tell: () => void) {
      listeners.add(tell);
      return () => {
        listeners.delete(tell);
      };
    },
    refresh,
    start: () => {
      const sha256 = view.data?.server?.sha256;
      return sha256 ? act('', 'POST', START_UNCONFIRMED, { sha256 }) : Promise.resolve();
    },
    cancel: () => act('/cancel', 'POST', CANCEL_UNCONFIRMED),
    remove: (id: string) => act(`/${encodeURIComponent(id)}`, 'DELETE', DELETE_UNCONFIRMED),
  };
}
