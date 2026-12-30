import { useCallback, useEffect, useId, useRef, useState, useSyncExternalStore } from 'react';
import {
  bringIntoView,
  checkingStatus,
  checks,
  isModelList,
  isPickedModel,
  isValidModelPickerNeeds,
  listFailureText,
  parseOptionalPositiveInt,
  readLoads,
  sendGate,
  withControlHeld,
} from './coreHelpers';
import { modelKey } from './EngineHostPanel';
import { AUTOMATIC_WORDS, PINNED_NOTE, type AutoChange, type Effort } from './autoModel';
import { EffortPicker } from './EffortPicker';
import { MAKE_FILTER_OPTIONS, makeBadge, makeWords, matchesMakeFilter, type Make, type MakeFilter } from './modelMake';
import { amountWords, answerWords, type Amount } from './provider-balances/logic';
import { formatCurrencyAmount } from './usage-meter/format';

// Model picker (#117). Owner-only. Shows what the gateway reports about each
// model, with the source of every value, and the automatic choice with its
// reasons. Names and details from engines and files are shown as plain text.

type Source = 'measured' | 'reported' | 'estimated' | 'unknown';

interface Field<T> {
  value: T | null;
  source: Source;
}

interface Sum {
  weights_gb: number | null;
  context_gb: number | null;
  extra_gb: number;
  context_tokens: number;
  total_gb: number | null;
  free_gpu_gb: number | null;
  free_ram_gb: number;
  weights_source: Source;
  shared_pool: boolean;
  free_gb: number;
  kept_free_gb: number | null;
  left_gb: number | null;
  gpu_reading_reliable: boolean;
}

interface Entry {
  provider: string;
  model_id: string;
  endpoint: string | null;
  name: string;
  /** The server TOOL started (#118). */
  hosted?: boolean;
  /** Other keys that mean this same entry. */
  aka: Key[];
  group: 'device' | 'fleet' | 'api';
  device: string;
  disk_gb: Field<number>;
  quant: Field<string>;
  declared_ctx: Field<number>;
  loaded_ctx: Field<number>;
  loaded: Field<boolean>;
  licence: Field<string>;
  tok_per_sec: Field<number>;
  capabilities: Field<string[]>;
  fit: { badge: 'fits' | 'partly_on_gpu' | 'too_large' | 'unknown' | 'not_here'; reason: string; sum: Sum | null };
  memory_gb: Field<number>;
  /** Dense or mixture of experts. Null or absent: nothing is shown. */
  make?: Make | null;
  file_check: { status: 'checked' | 'suspicious' | 'changed' | 'not_checked' | 'unreadable'; detail: string; blocked: boolean } | null;
  running: boolean;
  paid: boolean;
  not_for_chat: string | null;
  split_unknown: boolean;
  price: { input_per_m: number; output_per_m: number } | null;
  allowed_by_privacy: boolean;
  refusals_removed: 'name' | 'header' | null;
  suggested_ctx: { tokens: number | null; reason: string } | null;
  context_short: string | null;
  /** On a paid model: what TOOL has stored; `null` is unknown. */
  balance?: StoredBalance | null;
}

interface StoredBalance {
  amounts?: Amount[];
  measured_at?: string;
  age_seconds?: number;
  old?: boolean;
  entered?: { amount: number; currency: string; date: string };
}

/** One line about the balance, in the words of the balances card. */
function balanceWords(b: StoredBalance | null | undefined): string {
  if (b?.entered) {
    const { amount, currency, date } = b.entered;
    return `Balance: ${formatCurrencyAmount(amount, currency)}, entered by you on ${date}. Spending since then is not taken off.`;
  }
  if (!b?.amounts?.length) return 'Balance: unknown.';
  // A reason is a sentence: its full stop would double the one that follows.
  const amounts = b.amounts.map((a) => {
    const words = amountWords({ ...a, reason: a.reason?.replace(/\.$/, '') });
    return a.label === 'balance' ? words : `${a.label}: ${words}`;
  });
  const age = answerWords({ measured_at: b.measured_at, age_seconds: b.age_seconds, old: b.old === true }, new Date());
  return `Balance: ${amounts.join('; ')}.${age ? ` ${age}` : ''}`;
}

export interface Key {
  provider: string;
  model_id: string;
  hosted?: boolean;
}

interface PickerList {
  privacy_class: string;
  entries: Entry[];
  fleet_note: string;
  notes: string[];
  pin: Key | null;
  pin_error: string | null;
  allow_paid: boolean;
  choice: {
    status: 'pinned' | 'pinned_unavailable' | 'chosen' | 'default' | 'none';
    pick: Key | null;
    reasons: string[];
    runners_up: { model: Key; why_not: string }[];
  };
}

export interface PickedModel {
  provider: string;
  model_id: string;
  hosted?: boolean;
  endpoint: string | null;
  name: string;
}

// ---- Which model the chat uses (pure, no fallback) ----

export interface Selected {
  provider: string;
  model_id: string;
  hosted?: boolean;
  endpoint?: string;
  name?: string;
  /** Taken from the picker, so it need not be in the chat's own list. */
  fromPicker?: boolean;
}

export interface ChatOption {
  provider: string;
  model_id: string;
  label: string;
  residency: string;
  endpoint?: string;
  hosted?: boolean;
  /** A server TOOL started that is not running now (#118). */
  stopped?: boolean;
}

export const UNAVAILABLE_MESSAGE = 'The chosen model is no longer available. Choose another one.';

/**
 * The wanted model, never another one in its place. `gone` is the key the
 * gateway last refused. `listed` says whether the chat's own list has it.
 */
export function resolveSelection(options: ChatOption[], wanted: Selected, gone: string | null) {
  const found = options.find((m) => modelKey(m) === modelKey(wanted));
  if (found) {
    const model: ChatOption = { ...found, endpoint: found.endpoint ?? wanted.endpoint };
    return { model, problem: found.stopped ? ('stopped' as const) : null, listed: true };
  }
  const missing = !wanted.fromPicker || gone === modelKey(wanted);
  const name = wanted.name ?? wanted.model_id;
  const model: ChatOption = {
    provider: wanted.provider,
    model_id: wanted.model_id,
    hosted: wanted.hosted,
    endpoint: wanted.endpoint,
    label: missing ? `${name} (not available)` : `${name} (chosen in the picker)`,
    residency: '',
  };
  return { model, problem: missing ? ('unavailable' as const) : null, listed: false };
}


interface Props {
  sessionId: string | null;
  privacyClass: string;
  prompt?: string;
  current?: Key;
  /** Called after the gateway has accepted the choice. */
  onChoose?: (model: PickedModel) => void;
  /** Called after a pin was set or removed. */
  onPinChange?: () => void;
  /** Automatic for this chat, where the screen offers it. */
  automatic?: AutomaticControl;
  /** Raised when the list is to be asked for again. */
  reread?: number;
}

export interface AutomaticControl {
  mode: 'auto' | 'fixed';
  effort: Effort;
  problem: string | null;
  pinned: boolean;
  choose: (change: AutoChange) => void;
  /** Set while the chat's setting is not known. */
  unknown?: boolean;
  /** Set when it could not be read. Reads it again. */
  unread?: () => void;
}

/** The entry "Automatic". Effort is offered only while Automatic is in use. */
export function Automatic({ auto, pinned }: { auto: AutomaticControl; pinned: boolean }) {
  const note = useId();
  return (
    <section className="card" aria-label="Automatic">
      <label>
        <input
          type="checkbox"
          aria-describedby={note}
          checked={auto.mode === 'auto'}
          // An empty box would read as "off".
          disabled={!!auto.unknown}
          onChange={(e) => auto.choose({ mode: e.target.checked ? 'auto' : 'fixed' })}
        />{' '}
        <strong>Automatic</strong>
        {auto.unknown ? ' (not known whether it is on)' : ''}
      </label>
      {auto.unread && (
        <button type="button" className="btn sm" onClick={auto.unread}>
          Try again
        </button>
      )}
      <p className="muted-sm" id={note}>
        {AUTOMATIC_WORDS}
        {pinned && ` ${PINNED_NOTE}`}
      </p>
      {auto.problem && <p role="alert">{auto.problem}</p>}
      {auto.mode === 'auto' && !pinned && <EffortPicker effort={auto.effort} onChange={(effort) => auto.choose({ mode: 'auto', effort })} />}
    </section>
  );
}

const BADGE: Record<Entry['fit']['badge'], string> = {
  fits: 'Fits',
  partly_on_gpu: 'Partly on the graphics card',
  too_large: 'Too large for the memory free now',
  unknown: 'Fit unknown',
  not_here: 'Runs elsewhere',
};

const CHECK: Record<string, string> = {
  checked: 'File checked',
  suspicious: 'File looks suspicious',
  changed: 'File changed',
  not_checked: 'File not checked',
  unreadable: 'File check unknown',
};

const GROUPS: { id: Entry['group']; title: string }[] = [
  { id: 'device', title: 'On this device' },
  { id: 'fleet', title: 'Fleet' },
  { id: 'api', title: 'API' },
];

const same = (a: Key | null | undefined, b: Key & { aka?: Key[] }): boolean =>
  !!a && (modelKey(a) === modelKey(b) || !!b.aka?.some((k) => same(a, k)));

function show<T>(label: string, f: Field<T>, format: (v: T) => string = String) {
  return f.value === null ? `${label}: unknown` : `${label}: ${format(f.value)} (${f.source})`;
}

/** How the memory is split, each part with where its value comes from. */
function Split({ sum: s }: { sum: Sum }) {
  const part = (label: string, value: number | null, source: Source) => (
    <li>
      {label}: {value === null ? 'unknown' : `${value} GB (${source})`}
    </li>
  );
  const pool = s.shared_pool
    ? `one memory shared by the system and the graphics processor, ${s.free_gb} GB free (measured)`
    : s.free_gpu_gb === null
      ? `${s.free_ram_gb} GB of memory free (measured)`
      : s.gpu_reading_reliable
        ? `${s.free_gpu_gb} GB free on the graphics card at the last scan and ${s.free_ram_gb} GB of RAM free (measured)`
        : `${s.free_gpu_gb} GB on the graphics card (this reading may be wrong) and ${s.free_ram_gb} GB of RAM free (measured)`;
  return (
    <details className="muted-sm">
      <summary>
        Memory: {s.total_gb === null ? 'need unknown' : `about ${s.total_gb} GB needed (estimated)`}, {pool}
      </summary>
      <ul>
        {part('Model file', s.weights_gb, s.weights_source)}
        {part(`Context memory for ${s.context_tokens} tokens`, s.context_gb, 'estimated')}
        {part('Extra files and engine working memory', s.extra_gb, 'estimated')}
        {s.kept_free_gb === 0 ? (
          <li>The system keeps free: 0 GB (estimated; the scan set nothing aside beyond what is already in use)</li>
        ) : (
          part('The system keeps free', s.kept_free_gb, 'estimated')
        )}
        {s.left_gb !== null && s.left_gb < 0 ? part('Short by', -s.left_gb, 'estimated') : part('Left', s.left_gb, 'estimated')}
      </ul>
    </details>
  );
}

/** For a screen reader only: out of sight, taking no room. */
const HEARD_ONLY = {
  position: 'absolute',
  width: 1,
  height: 1,
  margin: -1,
  overflow: 'hidden',
  clipPath: 'inset(50%)',
  whiteSpace: 'nowrap',
} as const;

/** An error, brought into view: the button that caused it may be far away. */
function Problem({ text }: { text: string }) {
  const line = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    bringIntoView(line.current);
  }, [text]);
  return (
    <p ref={line} role="alert">
      {text}
    </p>
  );
}

// ---- Load and unload. Only what the engine reports counts as loaded. ----

type Engine = 'ollama' | 'llamacpp';

interface EngineWork {
  busy: { model: string; action: 'load' | 'unload' | 'start' | 'stop' } | null;
  last: { model: string; action: string; result: string; message: string } | null;
}

interface Resident {
  model: string;
  memory_gb: number | null;
  gpu_memory_gb: number | null;
  until: string | null;
  in_use: 'no' | 'maybe' | 'yes';
}

interface LoadsView {
  predictive: boolean;
  /** `loaded` is null when Ollama did not answer. */
  ollama: EngineWork & { loaded: Resident[] | null };
  llamacpp: EngineWork & {
    server: { state: string; model: string | null; reason: string | null; in_use: 'no' | 'maybe' | 'yes' };
  };
}

/** What the gateway asked the owner to confirm before it goes on. */
interface Question {
  url: string;
  body: Record<string, unknown>;
  needs: 'confirm_too_large' | 'replace' | 'confirm_in_use' | 'program';
  why: string;
  programs?: { path: string; version: string | null }[];
}

const ANSWER: Record<Exclude<Question['needs'], 'program'>, { label: string; field: string }> = {
  confirm_too_large: { label: 'Load anyway', field: 'confirm_too_large' },
  replace: { label: 'Stop it and start this one', field: 'replace' },
  confirm_in_use: { label: 'Unload anyway', field: 'confirm_in_use' },
};

const LOADS_EVERY_MS = 3000;
const SWITCH_EVERY_MS = 30000;
const DISCOVERY_MS = 30000;

// ---- Whether typing may load a model. Off until the gateway says otherwise. ----

let typingLoads = false;
const typingListeners = new Set<() => void>();
let typingTimer: number | undefined;

function setTypingLoads(on: boolean) {
  if (on === typingLoads) return;
  typingLoads = on;
  typingListeners.forEach((tell) => tell());
}

async function readTypingLoads() {
  try {
    const res = await fetch('/api/model-picker/predictive', { signal: AbortSignal.timeout(10000) });
    setTypingLoads(res.ok && (await res.json()).predictive === true);
  } catch {
    setTypingLoads(false);
  }
}

// Read at the start, on return to the window and now and then; never on typing.
function watchTypingLoads(tell: () => void) {
  typingListeners.add(tell);
  if (typingListeners.size === 1) {
    void readTypingLoads();
    window.addEventListener('focus', readTypingLoads);
    typingTimer = window.setInterval(readTypingLoads, SWITCH_EVERY_MS);
  }
  return () => {
    typingListeners.delete(tell);
    if (typingListeners.size === 0) {
      window.removeEventListener('focus', readTypingLoads);
      window.clearInterval(typingTimer);
    }
  };
}

export const useTypingLoads = () => useSyncExternalStore(watchTypingLoads, () => typingLoads);

const sameName = (a: string, b: string) => {
  const full = (s: string) => (s.split('/').pop()!.includes(':') ? s : `${s}:latest`).toLowerCase();
  return full(a) === full(b);
};

function untilText(until: string | null) {
  if (!until) return 'how long it stays is unknown';
  const at = new Date(until);
  if (Number.isNaN(at.getTime())) return 'how long it stays is unknown';
  // Ollama reports "until unloaded" as a date centuries away.
  if (at.getTime() - Date.now() > 365 * 24 * 3600 * 1000) return 'stays until you unload it';
  return `stays until ${at.toLocaleTimeString()} unless used again`;
}

function useLoads() {
  const [view, setView] = useState<LoadsView | null>(null);
  /** Why there is no view. */
  const [problem, setProblem] = useState('');
  const [error, setError] = useState('');
  const [question, setQuestion] = useState<Question | null>(null);
  const [gate] = useState(sendGate);

  const refresh = useCallback(async () => {
    const read = await readLoads(() => fetch('/api/model-picker/loads', { signal: AbortSignal.timeout(10000) }));
    const next = read.view as LoadsView | null;
    if (next) setTypingLoads(next.predictive);
    setView(next);
    setProblem(read.problem);
  }, []);

  useEffect(() => {
    let stopped = false;
    let timer: number | undefined;
    // The next look starts after this one ended, so answers stay in order.
    const tick = async () => {
      await refresh();
      if (!stopped) timer = window.setTimeout(tick, LOADS_EVERY_MS);
    };
    void tick();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [refresh]);

  const send = async (url: string, body: Record<string, unknown>, method = 'POST') => {
    const done = gate(url, body);
    if (!done) return;
    setError('');
    setQuestion(null);
    try {
      const res = await fetch(url, {
        method,
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
      if (!res.ok) {
        const d = (await res.json().catch(() => null)) ?? {};
        if (isValidModelPickerNeeds(d.needs)) {
          setQuestion({ url, body, needs: d.needs, why: typeof d.error === 'string' ? d.error : 'Please confirm.', programs: d.programs });
        } else {
          setError(typeof d.error === 'string' ? d.error : `Request failed (HTTP ${res.status}).`);
        }
      }
    } catch {
      setError('The gateway could not be reached.');
    } finally {
      done();
    }
    await refresh();
  };

  return { view, problem, error, question, send, dismiss: () => setQuestion(null) };
}

type Loading = ReturnType<typeof useLoads>;

function Asking({ loading }: { loading: Loading }) {
  const q = loading.question;
  const box = useRef<HTMLDivElement>(null);
  const descId = useId();
  // The question can appear far from the button: go to it, and back after.
  useEffect(() => {
    if (!q) return;
    const before = document.activeElement as HTMLElement | null;
    box.current?.focus();
    return () => {
      if (before?.isConnected) before.focus();
    };
  }, [q]);
  if (!q) return null;
  const go = (extra: Record<string, unknown>) => void loading.send(q.url, { ...q.body, ...extra });
  return (
    <div
      ref={box}
      tabIndex={-1}
      role="alertdialog"
      aria-label="Please confirm"
      aria-describedby={descId}
      className="card"
      onKeyDown={(e) => {
        if (e.key === 'Escape' && !e.nativeEvent.isComposing && e.keyCode !== 229) {
          e.preventDefault();
          loading.dismiss();
        }
      }}
    >
      <p id={descId}>{q.why}</p>
      {q.needs === 'program' ? (
        q.programs?.map((p) => (
          <button type="button" className="btn sm" key={p.path} style={{ overflowWrap: 'anywhere' }} onClick={() => go({ program: p.path })}>
            {p.path} ({p.version ? `says ${p.version}, not verified` : 'version not reported'})
          </button>
        ))
      ) : (
        (() => {
          const answer = ANSWER[q.needs];
          return (
            <button type="button" className="btn sm" onClick={() => go({ [answer.field]: true })}>
              {answer.label}
            </button>
          );
        })()
      )}
      <button type="button" className="btn sm" onClick={loading.dismiss}>
        Cancel
      </button>
    </div>
  );
}

/** What is loaded and what TOOL is doing about it. */
function Memory({ loading }: { loading: Loading }) {
  const { view, problem, error, send } = loading;
  // What a load or unload said or asks stays, also when the view cannot be read.
  return (
    <div style={{ overflowWrap: 'anywhere' }}>
      {error && <Problem text={error} />}
      <Asking loading={loading} />
      {view ? (
        <Reported view={view} send={send} />
      ) : problem ? (
        <p role="alert">{problem}</p>
      ) : (
        <p className="muted-sm">TOOL could not tell what is loaded.</p>
      )}
    </div>
  );
}

function Reported({ view, send }: { view: LoadsView; send: Loading['send'] }) {
  const { ollama, llamacpp } = view;
  const server = llamacpp.server;
  const serving = server.state === 'ready' || server.state === 'starting';
  const cancel = (engine: Engine) => (
    <button type="button" className="btn sm" onClick={() => void send('/api/model-picker/cancel', { engine })}>
      Cancel
    </button>
  );
  return (
    <>
      <div role="status">
        {ollama.busy && (
          <p>
            Ollama: {ollama.busy.action === 'load' ? 'loading' : 'unloading'} {ollama.busy.model}…{' '}
            {ollama.busy.action === 'load' && cancel('ollama')}
          </p>
        )}
        {(llamacpp.busy || server.state === 'starting') && (
          <p>
            llama.cpp: {llamacpp.busy?.action === 'stop' ? 'stopping' : 'loading'} {llamacpp.busy?.model.split(/[\\/]/).pop() ?? server.model}…{' '}
            {llamacpp.busy?.action !== 'stop' && cancel('llamacpp')}
          </p>
        )}
        {[ollama, llamacpp].map(
          (e, i) =>
            !e.busy &&
            e.last && (
              <p className="muted-sm" key={i}>
                {e.last.model.split(/[\\/]/).pop()}: {e.last.message}
              </p>
            ),
        )}
        {(server.state === 'failed' || server.state === 'exited') && server.reason && (
          <p className="muted-sm">llama.cpp: {server.reason}</p>
        )}
      </div>
      {ollama.loaded === null && <p className="muted-sm">Ollama did not answer, so TOOL cannot tell what it has loaded.</p>}
      <ul>
        {ollama.loaded?.map((m) => (
          <li key={m.model}>
            {m.model} (Ollama): {m.memory_gb === null ? 'memory unknown' : `${m.memory_gb} GB`}
            {m.gpu_memory_gb !== null && `, ${m.gpu_memory_gb} GB on the graphics card`} (reported), {untilText(m.until)}
            {m.in_use === 'yes' && ', answering now'}
            {m.in_use === 'maybe' && ', may still be answering'}{' '}
            <button
              type="button"
              className="btn sm"
              disabled={!!ollama.busy || m.in_use === 'yes'}
              onClick={() => void send('/api/model-picker/unload', { provider: 'ollama', model_id: m.model })}
            >
              Unload
            </button>
          </li>
        ))}
        {serving && (
          <li>
            {server.model ?? 'A model'} (llama.cpp, started by TOOL): {server.state === 'ready' ? 'loaded' : 'loading'}
            {server.in_use === 'yes' && ', answering now'}{' '}
            <button
              type="button"
              className="btn sm"
              disabled={!server.model || !!llamacpp.busy || server.in_use === 'yes'}
              onClick={() => void send('/api/model-picker/unload', { provider: 'llamacpp', model_id: server.model, hosted: true })}
            >
              Stop
            </button>
          </li>
        )}
      </ul>
      {ollama.loaded?.length === 0 && !serving && <p className="muted-sm">Ollama and TOOL's llama.cpp server report no loaded model.</p>}
      <label className="kv-row">
        <span>Load an Ollama model while I type (uses memory)</span>
        <input type="checkbox" checked={view.predictive} onChange={(e) => void send('/api/model-picker/predictive', { on: e.target.checked }, 'PUT')} />
      </label>
    </>
  );
}

/** The loaded models, for screens outside the picker. */
export function ModelsInMemory() {
  return <Memory loading={useLoads()} />;
}

const KEEP = [
  ['default', "Ollama's own time"],
  ['five_minutes', '5 minutes'],
  ['thirty_minutes', '30 minutes'],
  ['until_unload', 'Until I unload it'],
] as const;

/** Load controls for one entry of the list. */
function LoadControls({ entry, loading }: { entry: Entry; loading: Loading }) {
  const [keep, setKeep] = useState<string>('default');
  const [context, setContext] = useState('');
  const [contextError, setContextError] = useState('');
  const view = loading.view;
  if (entry.provider === 'lmstudio') return <p className="muted-sm">Load it in LM Studio.</p>;
  if (entry.group !== 'device' || entry.not_for_chat || entry.file_check?.blocked || entry.file_check?.status === 'unreadable') return null;
  if (entry.provider === 'ollama') {
    const busy = view?.ollama.busy;
    const listed = view?.ollama.loaded?.some((r) => sameName(r.model, entry.model_id));
    const state =
      busy && sameName(busy.model, entry.model_id)
        ? busy.action === 'load'
          ? 'loading'
          : 'unloading'
        : listed === undefined
          ? 'could not tell'
          : listed
            ? 'loaded'
            : 'not loaded';
    return (
      <p className="muted-sm">
        In memory: {state}.{' '}
        <select
          className="select-pill"
          style={{ maxWidth: '100%' }}
          aria-label={`Keep ${entry.name} loaded for`}
          value={keep}
          onChange={(e) => setKeep(e.target.value)}
        >
          {KEEP.map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>{' '}
        <button
          type="button"
          className="btn sm"
          disabled={!!busy}
          onClick={() => void loading.send('/api/model-picker/load', { provider: 'ollama', model_id: entry.model_id, keep })}
        >
          {listed ? 'Keep loaded' : 'Load'}
        </button>
      </p>
    );
  }
  // A model file TOOL can start. The running server is listed with its own controls above.
  if (entry.provider !== 'llamacpp' || entry.hosted || entry.endpoint) return null;
  const suggested = entry.suggested_ctx?.tokens;
  const limit = entry.declared_ctx.value;
  const trimmedContext = context.trim();
  const parsedContext = trimmedContext === '' ? null : Number(trimmedContext);
  const startLlama = () => {
    if (trimmedContext !== '') {
      if (parsedContext === null || !Number.isInteger(parsedContext) || parsedContext < 256 || parsedContext > 1048576) {
        setContextError('Enter a whole number between 256 and 1,048,576 tokens, or leave blank for automatic.');
        return;
      }
    }
    setContextError('');
    void loading.send('/api/model-picker/load', {
      provider: 'llamacpp',
      model_id: entry.model_id,
      context: parsedContext,
    });
  };
  return (
    <p className="muted-sm">
      <label>
        Context size{' '}
        <input
          className="select-pill"
          style={{ maxWidth: '100%' }}
          type="number"
          min="256"
          max="1048576"
          placeholder={suggested ? `${suggested} (suggested)` : 'automatic'}
          value={context}
          onChange={(e) => {
            setContext(e.target.value);
            if (contextError) setContextError('');
          }}
        />
      </label>{' '}
      <button type="button" className="btn sm" disabled={!!view?.llamacpp.busy} onClick={startLlama}>
        Start with llama.cpp
      </button>
      {contextError && (
        <span role="alert" style={{ display: 'block', color: 'var(--danger-text)' }}>
          {contextError}
        </span>
      )}
      {!contextError && limit !== null && parsedContext !== null && Number.isFinite(parsedContext) && parsedContext > limit && (
        <span role="status" style={{ display: 'block' }}>
          That is above the model's own limit of {limit} tokens. It may not start, or answer badly past the limit.
        </span>
      )}
    </p>
  );
}

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

export function ModelPicker({ sessionId, privacyClass, prompt, current, onChoose, onPinChange, automatic, reread }: Props) {
  // A list belongs to the chat it was asked for.
  const [loaded, setLoaded] = useState<{ chat: string | null; list: PickerList } | null>(null);
  const data = loaded && loaded.chat === sessionId ? loaded.list : null;
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [search, setSearch] = useState('');
  const [quant, setQuant] = useState('');
  const [licence, setLicence] = useState('');
  const [capability, setCapability] = useState('');
  const [architecture, setArchitecture] = useState<MakeFilter>('');
  const [maxSize, setMaxSize] = useState('');
  const [minContext, setMinContext] = useState('');
  const [onlyFits, setOnlyFits] = useState(false);

  // Only the newest request for the list may change the panel.
  const newest = useRef(0);
  const promptRef = useRef(prompt);
  const currentRef = useRef(current);
  const [pinBusy, setPinBusy] = useState(false);
  const [paidBusy, setPaidBusy] = useState(false);
  /** The Use button whose choice the gateway is checking. */
  const [checking, setChecking] = useState<string | null>(null);
  const [uses] = useState(() => checks(setChecking));

  useEffect(() => {
    promptRef.current = prompt;
    currentRef.current = current;
  }, [prompt, current]);

  const send = useCallback(
    async (
      url: string,
      method: string,
      body: unknown,
      wanted: () => boolean = () => true,
      signal?: AbortSignal,
    ): Promise<unknown> => {
      setError('');
      let answered = false;
      try {
        const res = await fetch(url, {
          method,
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
          signal,
        });
        answered = true;
        if (!res.ok) {
          const why = await errorText(res);
          if (wanted()) setError(why);
          return null;
        }
        const reply = await res.json();
        // `null` means the failure was already said; an answer of `null` is
        // still an answer, and an unreadable one.
        return wanted() ? (reply ?? false) : null;
      } catch {
        // Only the list request has a time limit.
        if (wanted()) setError(listFailureText(signal, answered));
        return null;
      }
    },
    [],
  );

  const load = useCallback(async () => {
    const mine = ++newest.current;
    const wanted = () => mine === newest.current;
    setBusy(true);
    const request = { session_id: sessionId, privacy_class: privacyClass, prompt: promptRef.current, current: currentRef.current };
    const d = await send('/api/model-picker', 'POST', request, wanted, AbortSignal.timeout(DISCOVERY_MS));
    if (!wanted()) return;
    if (isModelList(d)) setLoaded({ chat: sessionId, list: d as PickerList });
    else if (d !== null) setError('TOOL could not read the model list.');
    setBusy(false);
  }, [send, sessionId, privacyClass]);

  // The chat shown now and its loader, for replies that arrive after a switch.
  const shownChat = useRef(sessionId);
  const latestLoad = useRef(load);

  useEffect(() => {
    shownChat.current = sessionId;
    latestLoad.current = load;
    setLoaded(null);
    load();
  }, [load, sessionId]);

  useEffect(() => {
    if (reread) void latestLoad.current();
  }, [reread]);

  const loading = useLoads();
  const working = !!(loading.view?.ollama.busy || loading.view?.llamacpp.busy || loading.view?.llamacpp.server.state === 'starting');
  const wasWorking = useRef(false);
  useEffect(() => {
    if (wasWorking.current && !working) void latestLoad.current();
    wasWorking.current = working;
  }, [working]);

  const stillShown = () => {
    const chat = sessionId;
    return () => shownChat.current === chat;
  };

  // What the gateway accepted shows at once: the control is free before the
  // list has reloaded, and the next press must start from the new value.
  const accepted = (change: Partial<PickerList>) =>
    setLoaded((now) => now && { ...now, list: { ...now.list, ...change } });

  const pin = (model: Key | null) =>
    withControlHeld(
      setPinBusy,
      async () => {
        const shown = stillShown();
        const request = { session_id: sessionId, privacy_class: privacyClass, model };
        if (!(await send('/api/model-picker/pin', 'PUT', request, shown))) return false;
        accepted({ pin: model, pin_error: null });
        onPinChange?.();
        return true;
      },
      () => latestLoad.current(),
    );

  // Closing the picker, or a model taken from the chat's own list, counts as a
  // newer press: an older Use must not put the owner back on a model they left.
  // So does turning Automatic on or off.
  useEffect(() => () => uses.drop(), [uses, current?.provider, current?.model_id, current?.hosted, automatic?.mode]);

  // A button of this chat, so another chat does not show its check.
  const spot = (button: string) => `${sessionId}|${button}`;
  const labelFor = (button: string, idle: string) => (checking === spot(button) ? 'Checking… keep this open' : idle);

  // The newest press wins, also when the answers come back in the other order.
  const use = async (model: Key, button: string) => {
    const check = uses.start(spot(button));
    const shown = stillShown();
    const { provider, model_id, hosted } = model;
    const request = { session_id: sessionId, privacy_class: privacyClass, provider, model_id, hosted };
    const d = await send('/api/model-picker/use', 'POST', request, () => check.newest() && shown());
    check.done();
    // `send` has already said why there is no answer.
    if (d === null) return;
    if (isPickedModel(d)) onChoose?.(d as PickedModel);
    else setError('TOOL could not read the answer.');
  };

  const allowPaid = (allow: boolean) =>
    withControlHeld(
      setPaidBusy,
      async () => {
        if (!(await send('/api/model-picker/allow-paid', 'PUT', { allow }))) return false;
        accepted({ allow_paid: allow });
        return true;
      },
      () => latestLoad.current(),
    );

  const entries = data?.entries ?? [];
  const options = (values: (string | null | undefined)[]) => [...new Set(values.filter((v): v is string => !!v))].sort();
  const maxSizeGb = parseOptionalPositiveInt(maxSize);
  const minContextTokens = parseOptionalPositiveInt(minContext);
  const visible = entries.filter((e) => {
    const ctx = e.loaded_ctx.value ?? e.declared_ctx.value;
    return (
      `${e.name} ${e.provider}`.toLowerCase().includes(search.toLowerCase()) &&
      (!quant || e.quant.value === quant) &&
      (!licence || e.licence.value === licence) &&
      (!capability || !!e.capabilities.value?.includes(capability)) &&
      matchesMakeFilter(e.make, architecture) &&
      (maxSizeGb === null || (e.disk_gb.value !== null && e.disk_gb.value <= maxSizeGb)) &&
      (minContextTokens === null || (ctx !== null && ctx >= minContextTokens)) &&
      (!onlyFits || e.fit.badge === 'fits')
    );
  });
  const nameOf = (k: Key) => entries.find((e) => same(k, e))?.name ?? k.model_id;

  const filter = (label: string, value: string, set: (v: string) => void, values: string[]) => (
    <select className="select-pill" style={{ maxWidth: '100%' }} aria-label={label} value={value} onChange={(e) => set(e.target.value)}>
      <option value="">{label}: any</option>
      {values.map((v) => (
        <option key={v} value={v}>
          {v}
        </option>
      ))}
    </select>
  );

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Choose a model</h3>
        <button type="button" className="btn sm" onClick={load} disabled={busy}>
          {busy ? 'Looking…' : 'Refresh'}
        </button>
      </div>
      {/* Always here: words put into a line that is already there are read out. */}
      <p role="status" style={HEARD_ONLY}>
        {checkingStatus(checking, sessionId)}
      </p>
      {error && <Problem text={error} />}
      {automatic && <Automatic auto={automatic} pinned={automatic.pinned || !!data?.pin} />}
      {data && (
        <>
          <section aria-label="Automatic choice">
            {/* With Automatic in use a suggestion for one model says nothing. */}
            {!(automatic?.mode === 'auto' && !automatic.pinned && !data.pin) && (
            <>
            <p>
              <strong>
                {data.choice.status === 'pinned' && 'Pinned: '}
                {data.choice.status === 'pinned_unavailable' && 'The pinned model cannot be used.'}
                {data.choice.status === 'chosen' && 'Suggested: '}
                {data.choice.status === 'default' && 'Default: '}
                {data.choice.status === 'none' && 'No suggestion.'}
                {data.choice.pick && nameOf(data.choice.pick)}
              </strong>
            </p>
            <ul>
              {data.choice.reasons.map((r, i) => (
                <li key={`${r}-${i}`}>{r}</li>
              ))}
            </ul>
            {data.choice.runners_up.map((r) => (
              <p className="muted-sm" key={modelKey(r.model)}>
                Not {nameOf(r.model)}: {r.why_not}
              </p>
            ))}
            {data.choice.pick && onChoose && (
              <button type="button" className="btn sm" onClick={() => use(data.choice.pick!, 'choice')}>
                {labelFor('choice', 'Use this model')}
              </button>
            )}
            </>
            )}
            {(data.pin || data.pin_error) && (
              <button type="button" className="btn sm" disabled={pinBusy} onClick={() => pin(null)}>
                Remove the pin
              </button>
            )}
            <label className="kv-row">
              <span>Let the automatic choice pick paid models</span>
              <input type="checkbox" checked={data.allow_paid} disabled={paidBusy} onChange={(e) => allowPaid(e.target.checked)} />
            </label>
          </section>

          <section aria-label="Models in memory">
            <h4>In memory now</h4>
            <Memory loading={loading} />
          </section>

          <div className="control-group" style={{ flexWrap: 'wrap' }}>
            <input className="select-pill" style={{ maxWidth: '100%' }} aria-label="Search models" placeholder="Search" value={search} onChange={(e) => setSearch(e.target.value)} />
            <input className="select-pill" style={{ maxWidth: '100%' }} aria-label="Largest size in GB" type="number" min="0" placeholder="Max size GB" value={maxSize} onChange={(e) => setMaxSize(e.target.value)} />
            <input className="select-pill" style={{ maxWidth: '100%' }} aria-label="Smallest context in tokens" type="number" min="0" placeholder="Min context" value={minContext} onChange={(e) => setMinContext(e.target.value)} />
            {filter('Quantisation', quant, setQuant, options(entries.map((e) => e.quant.value)))}
            {filter('Licence', licence, setLicence, options(entries.map((e) => e.licence.value)))}
            {filter('Capability', capability, setCapability, options(entries.flatMap((e) => e.capabilities.value ?? [])))}
            <select
              className="select-pill"
              style={{ maxWidth: '100%' }}
              aria-label="Architecture"
              value={architecture}
              onChange={(e) => setArchitecture(e.target.value as MakeFilter)}
            >
              {MAKE_FILTER_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
            <label>
              <input type="checkbox" checked={onlyFits} onChange={(e) => setOnlyFits(e.target.checked)} /> Fits this computer
            </label>
          </div>

          {data.notes.map((n, i) => (
            <p className="muted-sm" key={`${n}-${i}`}>
              {n}
            </p>
          ))}

          {GROUPS.map((g) => (
            <section key={g.id} aria-label={g.title}>
              <h4>{g.title}</h4>
              {g.id === 'fleet' && <p className="muted-sm">{data.fleet_note}</p>}
              {visible
                .filter((e) => e.group === g.id)
                .map((e) => {
                  const blocked = !!e.file_check?.blocked;
                  const usable =
                    !blocked && e.file_check?.status !== 'unreadable' && !e.not_for_chat && e.allowed_by_privacy && e.group !== 'fleet';
                  const pinned = same(data.pin, e);
                  const archBadge = makeBadge(e.make);
                  return (
                    <div className="card" key={modelKey(e)} style={{ overflowWrap: 'anywhere' }}>
                      <div className="card-header">
                        <strong>{e.name}</strong>
                        <span style={{ display: 'inline-flex', gap: '0.35rem', flexWrap: 'wrap', justifyContent: 'flex-end' }}>
                          {archBadge && <span className="badge">{archBadge}</span>}
                          <span className="badge">{e.loaded.value === true && e.fit.badge === 'fits' ? 'Loaded' : BADGE[e.fit.badge]}</span>
                        </span>
                      </div>
                      <p className="muted-sm">
                        {e.provider} · {e.device} · {show('size on disk', e.disk_gb, (v) => `${v} GB`)} · {show('memory needed', e.memory_gb, (v) => `${v} GB`)} ·{' '}
                        {show('quantisation', e.quant)} · {show('context the model allows', e.declared_ctx)} · {show('context loaded', e.loaded_ctx)} ·{' '}
                        {show('loaded', e.loaded, (v) => (v ? 'yes' : 'no'))} · {show('licence', e.licence)} · {show('speed', e.tok_per_sec, (v) => `${v} tokens/s`)} ·{' '}
                        {show('can', e.capabilities, (v) => v.join(', '))}
                      </p>
                      {e.refusals_removed && (
                        <p>
                          <span className="badge">Changed so it refuses less. TOOL has not tested it.</span>{' '}
                          <span className="muted-sm">
                            Recognised by its {e.refusals_removed === 'name' ? 'name' : 'file header'}. It is only used when you choose it.
                          </span>
                        </p>
                      )}
                      {makeWords(e.make) && <p className="muted-sm">{makeWords(e.make)}</p>}
                      <p className="muted-sm">{e.fit.reason}</p>
                      {e.fit.sum && <Split sum={e.fit.sum} />}
                      {e.suggested_ctx && (
                        <p className="muted-sm">
                          Suggested context size: {e.suggested_ctx.tokens === null ? '' : `${e.suggested_ctx.tokens} tokens (estimated). `}
                          {e.suggested_ctx.reason}
                        </p>
                      )}
                      {e.context_short && <p role="note">{e.context_short}</p>}
                      {e.paid && (
                        <p className="muted-sm">
                          {e.price ? `Price: $${e.price.input_per_m} in / $${e.price.output_per_m} out per million tokens.` : 'Price: unknown.'}
                        </p>
                      )}
                      {e.paid && <p className="muted-sm">{balanceWords(e.balance)}</p>}
                      {e.file_check && (
                        <p className="muted-sm">
                          {e.provider === 'ollama' && e.file_check.status === 'not_checked' ? 'Not checked by TOOL' : CHECK[e.file_check.status]}: {e.file_check.detail}
                        </p>
                      )}
                      {e.not_for_chat && <p className="muted-sm">{e.not_for_chat}</p>}
                      {e.split_unknown && <p className="muted-sm">TOOL could not tell whether this model is split over several files.</p>}
                      {!e.running && (e.provider !== 'llamacpp' || !!e.endpoint) && e.provider !== 'lmstudio' && (
                        <p className="muted-sm">Start it in your engine first.</p>
                      )}
                      <LoadControls entry={e} loading={loading} />
                      {!e.allowed_by_privacy && (
                        <p className="muted-sm">
                          {e.device === 'Location unknown' ? 'Ollama did not say where it runs.' : 'The privacy level does not allow this model.'}
                        </p>
                      )}
                      {onChoose && (
                        <button type="button" className="btn sm" disabled={!usable || !e.running} onClick={() => use(e, modelKey(e))}>
                          {labelFor(modelKey(e), 'Use')}
                        </button>
                      )}
                      {sessionId && (
                        <button type="button" className="btn sm" disabled={pinBusy || (!usable && !pinned)} onClick={() => pin(pinned ? null : { provider: e.provider, model_id: e.model_id, hosted: e.hosted })}>
                          {pinned ? 'Unpin' : 'Pin to this chat'}
                        </button>
                      )}
                    </div>
                  );
                })}
            </section>
          ))}
        </>
      )}
    </div>
  );
}
