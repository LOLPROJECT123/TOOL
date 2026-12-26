// What the card holds and does. The list is read when the card is opened and
// after an action of the owner, and at no other time.

import { answerLost, GatewayProblem, onSignOut } from '../../mobile/shell/reach';
import { askNow, readBalances, readLocalOnly, setEnabled, storeKey } from './api';
import { onShownAgain } from '../shownAgain';
import { AIRPLANE_OFF_WORDS, cannotAsk, ENV_OFF_WORDS, LOCAL_ONLY_WORDS, stateWords, takeKey, UNSURE_OFF_WORDS, type Entry } from './logic';

export const KEY_PROVIDER = 'ollama_cloud';
const READING = 'Reading the balances…';

export interface View {
  open: boolean;
  reading: boolean;
  /** `null` until a list was read. */
  providers: Entry[] | null;
  /** Why the last read failed. */
  problem: string;
  localOnly: boolean;
  /** Why nothing is sent, when `localOnly`: it names the switch. */
  offWords: string;
  /** When the list shown was read. */
  readAt: number | null;
  /** By provider: what is being done. */
  busy: Readonly<Record<string, string>>;
  /** By provider: how the last change ended, when that needs saying. */
  said: Readonly<Record<string, string>>;
  /** For the status line. */
  status: string;
}

const CLOSED = { open: false, reading: false, providers: null, problem: '', localOnly: false, offWords: LOCAL_ONLY_WORDS, readAt: null, status: '' };

/** How a change ended: what to say by the provider, and on the status line. */
interface Ended {
  said?: string;
  status: string;
}

const offFor = (locked: boolean | 'airplane' | 'env' | 'unsure') =>
  locked === 'airplane' ? AIRPLANE_OFF_WORDS : locked === 'unsure' ? UNSURE_OFF_WORDS : locked === 'env' ? ENV_OFF_WORDS : LOCAL_ONLY_WORDS;

const reasonOf = (e: unknown) => (e instanceof GatewayProblem ? e.message : '');
const lost = (e: unknown) => answerLost(e instanceof GatewayProblem ? e.status : null);

export function createCard(now: () => number = Date.now) {
  let view: View = { ...CLOSED, busy: {}, said: {} };
  const listeners = new Set<() => void>();
  const set = (next: Partial<View>) => {
    view = { ...view, ...next };
    for (const listener of listeners) listener();
  };

  // Raised on close, so that an answer for a closed card changes nothing.
  let opening = 0;
  // Orders reads against each other and against confirmed changes.
  let tick = 0;
  let applied = 0;
  let waiting = 0;
  // Orders the reads of the two switches.
  let lockAsked = 0;
  const confirmed: Record<string, number> = {};
  // Raised on sign-out: nothing said about an earlier change is kept.
  let signOuts = 0;

  async function read(): Promise<void> {
    const mine = opening;
    const started = ++tick;
    const lockMine = ++lockAsked;
    waiting += 1;
    set({ reading: true });
    const [list, lock] = await Promise.allSettled([readBalances(), readLocalOnly()]);
    if (mine !== opening) return;
    waiting -= 1;
    if (started < applied) return set({ reading: waiting > 0 });
    applied = started;
    // A lock that could not be read counts as on.
    const locked = lock.status === 'fulfilled' ? lock.value : 'unsure';
    if (list.status === 'rejected') {
      const problem = reasonOf(list.reason) || 'Could not read the balances.';
      // After a change, how it ended stays in front.
      const after = view.status && view.status !== READING ? `${view.status} ` : '';
      // Not twice, when the change already ended with these words.
      const status = view.status.endsWith(problem) ? view.status : `${after}${problem}`;
      // A switch that holds is shown even when the list could not be read.
      const held = locked && lockMine === lockAsked ? { localOnly: true, offWords: offFor(locked) } : {};
      return set({ reading: waiting > 0, problem, status, ...held });
    }
    // A change confirmed after this read began is newer than the read.
    const providers = list.value.map(
      (entry) => ((confirmed[entry.provider] ?? 0) > started && view.providers?.find((p) => p.provider === entry.provider)) || entry,
    );
    // The gateway's own sentence where it refused a provider.
    const held = providers.find((p) => p.held);
    const localOnly = Boolean(locked) || Boolean(held);
    const offWords = held ? held.state : offFor(locked);
    // The switches read again meanwhile are newer than this read of them.
    const lockNow = lockMine === lockAsked ? { localOnly, offWords } : {};
    set({ reading: waiting > 0, providers, problem: '', ...lockNow, readAt: now() });
  }

  /** Shown again: the switches are not known until read. No provider is asked. */
  async function lockAgain(): Promise<void> {
    if (!view.open) return;
    const mine = opening;
    const read = ++lockAsked;
    set({ localOnly: true, offWords: UNSURE_OFF_WORDS });
    const locked = await readLocalOnly().catch(() => 'unsure' as const);
    if (mine !== opening || read !== lockAsked) return;
    set({ localOnly: Boolean(locked), offWords: offFor(locked) });
  }
  let stopLooking: (() => void) | null = null;

  const nameOf = (provider: string) => view.providers?.find((p) => p.provider === provider)?.name ?? provider;

  /** One change of a provider at a time, then one read if the card is open. */
  async function change(provider: string, doing: string, send: (apply: (entry: Entry) => void) => Promise<Ended>) {
    if (!view.open || view.busy[provider]) return;
    const mine = opening;
    const signed = signOuts;
    set({ busy: { ...view.busy, [provider]: doing }, said: { ...view.said, [provider]: '' }, status: doing });
    const apply = (entry: Entry) => {
      if (mine !== opening) return;
      confirmed[provider] = ++tick;
      set({ providers: view.providers?.map((p) => (p.provider === provider ? entry : p)) ?? null });
    };
    let ended: Ended;
    try {
      ended = await send(apply);
    } finally {
      // Free for the next change while the list is read, which can be slow.
      const busy = { ...view.busy };
      delete busy[provider];
      set({ busy });
    }
    if (signed !== signOuts) return;
    // Kept also for a card closed meanwhile: it is shown when opened again.
    set({ said: { ...view.said, [provider]: ended.said ?? '' }, ...(view.open && { status: ended.status }) });
    if (view.open) await read();
  }

  const failure = (e: unknown, unsure: string, refused: string): Ended => {
    const said = lost(e) ? unsure : `${refused} ${reasonOf(e)}`.trim();
    return { said, status: said };
  };

  const close = () => {
    opening += 1;
    waiting = 0;
    set({ ...CLOSED, said: {} });
  };
  // Also empties an unsent key: its field goes with the list.
  onSignOut(() => {
    signOuts += 1;
    close();
  });

  return {
    get: () => view,
    subscribe(listener: () => void) {
      listeners.add(listener);
      stopLooking ??= onShownAgain(() => void lockAgain());
      return () => {
        listeners.delete(listener);
        if (listeners.size > 0) return;
        stopLooking?.();
        stopLooking = null;
      };
    },
    async open() {
      if (view.open) return;
      set({ open: true, status: READING });
      const mine = opening;
      await read();
      if (mine === opening && view.status === READING) set({ status: 'The balances were read.' });
    },
    close,
    /** The owner asks for the list again after it could not be read. */
    async retry() {
      if (!view.open || view.reading) return;
      set({ status: READING });
      const mine = opening;
      await read();
      if (mine === opening && !view.problem) set({ status: 'The balances were read.' });
    },
    setEnabled(provider: string, on: boolean) {
      const name = nameOf(provider);
      const to = on ? 'on' : 'off';
      return change(provider, `Turning ${name} ${to}…`, async (apply) => {
        try {
          const entry = await setEnabled(provider, on);
          apply(entry);
          return { status: `${name} is ${entry.enabled ? 'on' : 'off'}.` };
        } catch (e) {
          return failure(e, `Could not confirm that ${name} was turned ${to}.`, `Could not turn ${name} ${to}.`);
        }
      });
    },
    ask(provider: string) {
      const entry = view.providers?.find((p) => p.provider === provider);
      // The button stays focusable, so the refusal is here.
      if (!entry || cannotAsk(entry, view.localOnly)) return Promise.resolve();
      const name = entry.name;
      return change(provider, `Asking about ${name}…`, async (apply) => {
        try {
          const entry = await askNow(provider);
          apply(entry);
          return { status: `${name}: ${stateWords(entry.state)}` };
        } catch (e) {
          return failure(e, `Could not confirm that ${name} was asked.`, `Could not ask ${name}.`);
        }
      });
    },
    /** `field` is emptied at once, and the key is held only for the request. */
    async saveKey(field: { value: string }) {
      if (!view.open || view.busy[KEY_PROVIDER]) return;
      const key = takeKey(field);
      if (!key) return;
      await change(KEY_PROVIDER, 'Storing the key…', async () => {
        try {
          const said = await storeKey(KEY_PROVIDER, key);
          return { said, status: said };
        } catch (e) {
          return failure(e, 'Could not confirm that the key was stored.', 'Could not store the key.');
        }
      });
    },
  };
}

export type Card = ReturnType<typeof createCard>;
