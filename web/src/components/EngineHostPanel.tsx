import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react';

// Start and stop an installed llama.cpp server (#118). Owner-only screen.
// TOOL installs and downloads nothing.

type State = 'stopped' | 'starting' | 'ready' | 'failed' | 'exited';

interface Status {
  state: State;
  reason: string | null;
  output: string | null;
  endpoint: string | null;
  run: { program: string; version: string | null; model_name: string } | null;
  metrics: { context_per_slot: number | null; slots: number | null; tokens_per_second: number | null };
  can_stop: boolean;
  can_restart: boolean;
}

interface Options {
  programs: { path: string; version: string | null }[];
  models: { id: string; name: string; status: string; usable: boolean; note: string | null }[];
  hidden_programs: number;
}

const STATE_LABEL: Record<State, string> = {
  stopped: 'Stopped',
  starting: 'Starting (loading the model)',
  ready: 'Ready',
  failed: 'Did not start',
  exited: 'Stopped by itself',
};

export const HOSTED_STOPPED_MESSAGE =
  'The llama.cpp server that TOOL started is not running. Start it again, or pick another model.';

const POLL_MS = 3000;
/** An answer that takes longer than this counts as none. */
const SLOW_MS = 10000;

async function fetchStatus(): Promise<Status | null> {
  try {
    const res = await fetch('/api/engine-host', { signal: AbortSignal.timeout(SLOW_MS) });
    return res.ok ? await res.json() : null;
  } catch {
    return null;
  }
}

/** The last status the gateway gave. `unknown`: the latest request failed. */
interface Snapshot {
  status: Status | null;
  unknown: boolean;
}

// One poller for the whole page, shared by the chat's model list and the panel.
let snapshot: Snapshot = { status: null, unknown: true };
const listeners = new Set<() => void>();
let timer: number | undefined;
let inFlight = false;
let again = false;

async function poll(): Promise<void> {
  // One request at a time, so an old answer never replaces a newer one.
  if (inFlight) return;
  inFlight = true;
  const status = await fetchStatus();
  inFlight = false;
  snapshot = status ? { status, unknown: false } : { status: snapshot.status, unknown: true };
  listeners.forEach((tell) => tell());
  if (again) {
    again = false;
    await poll();
  }
}

/** After a change: the answer on its way may be from before it, so ask again. */
function refresh(): Promise<void> {
  if (!inFlight) return poll();
  again = true;
  return Promise.resolve();
}

function subscribe(tell: () => void) {
  listeners.add(tell);
  if (listeners.size === 1) {
    void poll();
    timer = window.setInterval(() => void poll(), POLL_MS);
  }
  return () => {
    listeners.delete(tell);
    if (listeners.size === 0) window.clearInterval(timer);
  };
}

const useEngineStatus = () => useSyncExternalStore(subscribe, () => snapshot);

/** The chat model served by the running server. */
export interface HostedModel {
  name: string;
  endpoint: string;
}

/** A failed status request changes nothing here: unknown is not stopped. */
export function useHostedModel(): HostedModel | null {
  const { status } = useEngineStatus();
  const name = status?.state === 'ready' ? status.run?.model_name : undefined;
  const endpoint = status?.endpoint ?? undefined;
  return useMemo(() => (name && endpoint ? { name, endpoint } : null), [name, endpoint]);
}

/**
 * The key a model is selected by. The server TOOL started has its own kind of
 * key, so a detected model with the same name is never taken for it.
 */
export function modelKey(m: { provider: string; model_id: string; hosted?: boolean }) {
  return `${m.provider}::${m.model_id}${m.hosted ? '::tool' : ''}`;
}

/**
 * The model list entry for the server: present while it is ready. A chat that
 * had picked it keeps it, marked as stopped, so nothing is switched silently.
 */
export function hostedModelEntries(live: HostedModel | null, selectedKey: string) {
  const entry = (name: string, label: string, endpoint: string | undefined, stopped: boolean) => ({
    provider: 'llamacpp',
    model_id: name,
    label,
    residency: 'Local',
    endpoint,
    hosted: true,
    stopped,
  });
  const entries = live ? [entry(live.name, `${live.name} (llama.cpp, started by TOOL)`, live.endpoint, false)] : [];
  const picked = /^llamacpp::(.+)::tool$/.exec(selectedKey)?.[1];
  if (picked && picked !== live?.name) entries.push(entry(picked, `${picked} (server not running)`, undefined, true));
  return entries;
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

const danger = { color: 'var(--danger, #b42318)' };
const small = { fontSize: 12, opacity: 0.8, wordBreak: 'break-all' as const };
const column = { display: 'flex', flexDirection: 'column' as const, gap: 6, margin: '8px 0' };
const select = { display: 'block', width: '100%' };

const EMPTY = { program: '', model_id: '', context: '', gpu_layers: '', parallel: '1', kv_type: '' };

const reported = (v: number | null | undefined, unit = '') => (v == null ? 'not reported' : `${v}${unit}`);

export function EngineHostPanel() {
  const { status, unknown } = useEngineStatus();
  const [options, setOptions] = useState<Options>({ programs: [], models: [], hidden_programs: 0 });
  const [form, setForm] = useState(EMPTY);
  const [error, setError] = useState('');
  const [starting, setStarting] = useState(false);
  const [stopping, setStopping] = useState(false);

  const loadOptions = useCallback(async () => {
    try {
      const res = await fetch('/api/engine-host/options');
      if (!res.ok) setError(await errorText(res));
      else setOptions(await res.json());
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void loadOptions();
  }, [loadOptions]);

  // `start` and `restart` answer only after the model check, so Stop stays usable meanwhile.
  const post = async (path: string, body?: unknown) => {
    const setBusy = path === 'stop' ? setStopping : setStarting;
    setBusy(true);
    setError('');
    // The new state shows without waiting for the next poll.
    window.setTimeout(() => void refresh(), 300);
    try {
      const res = await fetch(`/api/engine-host/${path}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      if (!res.ok) setError(await errorText(res));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await refresh();
    }
  };

  const number = (v: string) => (v.trim() === '' ? null : Number(v));
  const start = () =>
    void post('start', {
      program: form.program,
      model_id: form.model_id,
      context: number(form.context),
      gpu_layers: number(form.gpu_layers),
      parallel: number(form.parallel),
      kv_type: form.kv_type || null,
    });

  const field = (key: 'context' | 'gpu_layers' | 'parallel', label: string, min: number, max: number) => (
    <label>
      {label}
      <input
        type="number"
        min={min}
        max={max}
        style={select}
        value={form[key]}
        onChange={(e) => setForm({ ...form, [key]: e.target.value })}
      />
    </label>
  );

  const busy = starting || stopping;
  const running = status?.state === 'starting' || status?.state === 'ready';

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">llama.cpp server</h3>
        <button className="btn sm" disabled={busy} onClick={() => void loadOptions()}>
          Refresh lists
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        Start a llama-server that is already installed on this computer. TOOL installs and downloads nothing. It listens on
        this computer only and requires a new key on every start.
      </p>
      <p style={danger}>
        This server does not run in TOOL's sandbox, because the GPU does not work there. It can read and write what your
        user account can.
      </p>
      {error && (
        <div role="alert" style={danger}>
          {error}
        </div>
      )}

      <div role="status">
        <strong>
          {unknown
            ? `Status unknown${status ? ` (last known: ${STATE_LABEL[status.state]})` : ''}`
            : status && STATE_LABEL[status.state]}
        </strong>
        {status?.run && (
          <div style={small}>
            {status.run.model_name} · {status.run.program} ·{' '}
            {status.run.version ? `says "${status.run.version}" (not verified)` : 'version not reported'}
          </div>
        )}
        {status?.reason && <div style={danger}>{status.reason}</div>}
        {status?.output && (
          <pre style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word', maxHeight: 200, overflow: 'auto' }}>
            {status.output}
          </pre>
        )}
        {status?.state === 'ready' && (
          <div style={small}>
            Context loaded per slot: {reported(status.metrics.context_per_slot, ' tokens')} · Slots:{' '}
            {reported(status.metrics.slots)} · Speed since the last check:{' '}
            {reported(status.metrics.tokens_per_second, ' tokens/s')}
            <br />
            Pick it in the chat's model list. Whether a chat kept a stable prompt prefix is shown with each reply.
          </div>
        )}
      </div>

      <div className="control-group">
        <button className="btn sm" disabled={stopping || !(starting || status?.can_stop)} onClick={() => void post('stop')}>
          Stop
        </button>
        <button className="btn sm" disabled={busy || !status?.can_restart} onClick={() => void post('restart')}>
          Restart
        </button>
      </div>

      <div style={column}>
        {options.hidden_programs > 0 && (
          <div style={small}>
            llama-server inside TOOL's data or working folder is not offered ({options.hidden_programs} found there),
            because agents can write in those folders.
          </div>
        )}
        <label>
          Program
          <select style={select} value={form.program} onChange={(e) => setForm({ ...form, program: e.target.value })}>
            <option value="">
              {options.programs.length === 0 ? 'No llama-server found on this computer' : 'Pick llama-server'}
            </option>
            {options.programs.map((p) => (
              <option key={p.path} value={p.path}>
                {p.path} ({p.version ? `says ${p.version}, not verified` : 'version not reported'})
              </option>
            ))}
          </select>
        </label>
        <label>
          Model file
          <select style={select} value={form.model_id} onChange={(e) => setForm({ ...form, model_id: e.target.value })}>
            <option value="">Pick a model file TOOL has checked</option>
            {options.models.map((m) => (
              <option key={m.id} value={m.id} disabled={!m.usable}>
                {m.name} ({m.note ?? m.status})
              </option>
            ))}
          </select>
        </label>
        {field('context', 'Context size (empty: from the model)', 256, 1048576)}
        {field('gpu_layers', 'GPU layers (empty: automatic)', 0, 999)}
        {field('parallel', 'Parallel slots', 1, 16)}
        <label>
          KV cache type
          <select style={select} value={form.kv_type} onChange={(e) => setForm({ ...form, kv_type: e.target.value })}>
            <option value="">Engine default</option>
            <option value="f16">f16</option>
            <option value="q8_0">q8_0</option>
            <option value="q4_0">q4_0</option>
          </select>
        </label>
        <div>
          <button className="btn sm" disabled={busy || running || !form.program || !form.model_id} onClick={start}>
            Start
          </button>
        </div>
      </div>
    </div>
  );
}
