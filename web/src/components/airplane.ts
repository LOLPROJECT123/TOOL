// Airplane Mode as the pages say it and switch it. The gateway decides what may
// be sent. It is its own switch: while it alone holds everything to this
// computer, the pages keep the level that was chosen.

/** As the gateway last answered. */
export type AirplaneState = 'loading' | 'on' | 'off' | 'unreadable';
/** Only the owner may switch it. `unknown` while that could not be asked. */
export type MaySwitch = 'yes' | 'no' | 'unknown';

/** Said of a switch that is not known, also while it is being read. */
export const TREATED_AS_ON = 'Unknown — treating as on';
export const AIRPLANE_WORDS: Record<AirplaneState, string> = {
  loading: TREATED_AS_ON,
  on: 'On',
  off: 'Off',
  unreadable: TREATED_AS_ON,
};
/** Said where someone may see the switch and not turn it. */
export const AIRPLANE_ELSEWHERE = 'It can only be changed on the computer that runs TOOL.';
export const AIRPLANE_ABOUT =
  'While this is on, TOOL itself sends nothing off this computer. Models on this computer keep working. It stays on after a restart.';
export const AIRPLANE_LIMITS =
  "A reply already being written is finished. A command you or an agent runs can use the network where this computer has no sandbox for commands. Your browser and other programs aren't held. A server on this computer that isn't Ollama may pass a request on, and TOOL can't tell.";
export const AIRPLANE_BADGE = 'Airplane Mode on';
export const AIRPLANE_NOTE = 'Airplane Mode is on: only a model on this computer can answer.';
/** For a Local Only that no switch on the pages turns off. `so` is what that stops. */
export const envOnly = (to: string, so?: string): string =>
  `Local Only is on${so ? `, so ${so}` : ''}. HARNESS_LOCAL_ONLY set it where TOOL is started, not on the page: remove it there and restart TOOL to ${to}.`;
export const AIRPLANE_BUTTON: Record<'on' | 'off', string> = { on: 'Turn off', off: 'Turn on' };
export const airplaneUnconfirmed = (on: boolean): string =>
  `Could not confirm whether Airplane Mode was turned ${on ? 'on' : 'off'}.`;

const wordFor = (value: unknown): 'on' | 'off' | 'unreadable' =>
  typeof value === 'boolean' ? (value ? 'on' : 'off') : 'unreadable';

/** From the answer of `/api/settings/local-only`, which says it apart. */
export const airplaneOf = (answer: unknown) => wordFor((answer as { airplane?: unknown } | null | undefined)?.airplane);

/** Airplane Mode is what holds: neither the environment nor the Local Only setting is on. */
export const airplaneHolds = (answer: unknown): boolean => {
  const a = answer as { enabled?: unknown; source?: unknown } | null | undefined;
  return a?.enabled === true && a.source === 'airplane';
};

export interface SwitchRead {
  state: 'on' | 'off' | 'unreadable';
  may: MaySwitch;
}

const ROUTE = '/api/settings/airplane-mode';
const stateOfSwitch = (data: unknown) => wordFor((data as { enabled?: unknown } | null)?.enabled);
const fresh = (): RequestInit => ({ cache: 'no-store', signal: AbortSignal.timeout(10000) });

/** Reads the switch. Who may not switch it is told only how it stands, if at all. */
export async function readSwitch(fetcher: typeof fetch): Promise<SwitchRead> {
  try {
    const res = await fetcher(ROUTE, fresh());
    if (res.ok) return { state: stateOfSwitch(await res.json()), may: 'yes' };
    if (res.status !== 403) return { state: 'unreadable', may: 'unknown' };
    const lock = await fetcher('/api/settings/local-only', fresh()).catch(() => null);
    const answer = lock?.ok ? await lock.json().catch(() => null) : null;
    return { state: airplaneOf(answer), may: 'no' };
  } catch {
    return { state: 'unreadable', may: 'unknown' };
  }
}

/** Turns it. Anything but a clear answer is said so, and it is read again. */
export async function turnSwitch(fetcher: typeof fetch, on: boolean): Promise<SwitchRead & { problem: string }> {
  try {
    const res = await fetcher(ROUTE, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enabled: on }),
      signal: AbortSignal.timeout(10000),
    });
    const state = stateOfSwitch(await res.json().catch(() => null));
    if (res.ok && state === (on ? 'on' : 'off')) return { state, may: 'yes', problem: '' };
  } catch {
    // Said below, after the read.
  }
  return { ...(await readSwitch(fetcher)), problem: airplaneUnconfirmed(on) };
}
