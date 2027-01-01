import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import {
  CACHE_NOT_COUNTED,
  changes,
  EMPTY_SETTINGS,
  errorText,
  fileSize,
  isReady,
  picturesText,
  NO_PICTURES_IN_CHAT,
  VISION_GONE,
  visionChange,
  visionName,
  layersText,
  focusIfUntouched,
  modelSettingsStore,
  READ_FAILED,
  processorWarning,
  SAMPLING,
  settingTexts,
  sizeText,
  toSettings,
  valueLine,
  type SettingsForm,
  type VisionFile,
} from './engineSettings';
import { statusLabel } from './modelIntegrity';

// Start and stop an installed llama.cpp server (#118). Owner-only screen.
// This panel installs and downloads nothing.

type State = 'stopped' | 'starting' | 'ready' | 'failed' | 'exited';

interface Status {
  state: State;
  reason: string | null;
  output: string | null;
  endpoint: string | null;
  run: {
    program: string;
    version: string | null;
    model_name: string;
    cache_ram_mib: number | null;
    settings: { model_id: string };
    vision?: { file: string; size: number } | null;
  } | null;
  metrics: {
    context_per_slot: number | null;
    slots: number | null;
    tokens_per_second: number | null;
    waiting_requests: number | null;
    prompt_tokens_per_second: number | null;
    layers_on_gpu: number | null;
    layers_total: number | null;
    vision?: boolean | null;
  };
  can_stop: boolean;
  can_restart: boolean;
}

interface Options {
  programs: { path: string; version: string | null; cache_ram: boolean | null; sampling?: string[] | null }[];
  models: {
    id: string;
    name: string;
    status: string;
    usable: boolean;
    note: string | null;
    vision_files?: VisionFile[];
  }[];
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


const danger = { color: 'var(--danger, #b42318)' };
const small = { fontSize: 12, opacity: 0.8, wordBreak: 'break-all' as const };
const column = { display: 'flex', flexDirection: 'column' as const, gap: 6, margin: '8px 0' };
const select = { display: 'block', width: '100%' };


const reported = (v: number | null | undefined, unit = '') => (v == null ? 'not reported' : `${v}${unit}`);
const known = (v: number | null | undefined, unit = '') => (v == null ? 'unknown' : `${v}${unit}`);


export function EngineHostPanel() {
  const { status, unknown } = useEngineStatus();
  const offered = useRead<Options>('/api/engine-host/options', (b) => lists(b, 'programs', 'models'));
  // Null while not known: not read yet, or the read failed.
  const found = offered.problem ? null : offered.data;
  const options = found ?? { programs: [], models: [], hidden_programs: 0 };
  const [program, setProgram] = useState('');
  const [starting, setStarting] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [store] = useState(() => modelSettingsStore());
  const view = useSyncExternalStore(store.subscribe, store.get);
  const { model, typed, vision, stored, error } = view;
  const valueList = useRef<HTMLUListElement>(null);
  const page = useRef(new AbortController());
  useEffect(() => {
    const open = new AbortController();
    page.current = open;
    return () => open.abort();
  }, []);

  // The pressed button turns off or goes away, and focus would be lost with it.
  const change = (how: 'save' | 'remove') =>
    focusIfUntouched(document, store[how], () => valueList.current, page.current.signal);
  // `start` and `restart` answer only after the model check, so Stop stays usable meanwhile.
  const post = async (path: string, body?: unknown, about: string | null = null) => {
    const setBusy = path === 'stop' ? setStopping : setStarting;
    setBusy(true);
    store.report('');
    // The new state shows without waiting for the next poll.
    window.setTimeout(() => void refresh(), 300);
    try {
      const res = await fetch(`/api/engine-host/${path}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      if (!res.ok) store.refused(about, await errorText(res));
    } catch (e) {
      store.report(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await refresh();
    }
  };

  const ready = isReady(view);
  // Only a list that was read can say that the picked model is not usable.
  const picked = found?.models.find((m) => m.id === model);
  const blocked = picked && !picked.usable ? (picked.note ?? statusLabel(picked.status)) : null;
  const saving = view.saving.includes(model);
  const start = () =>
    void post(
      'start',
      { program, model_id: model, ...toSettings(typed), sha256: stored?.sha256 ?? null, vision_sha256: vision || null },
      model,
    );
  const restart = () => {
    const running = status?.run?.settings.model_id ?? null;
    void post('restart', { sha256: stored && running === stored.model ? stored.sha256 : null }, running);
  };

  const field = (key: keyof SettingsForm, label: string, min: number, max: number) => (
    <label>
      {label}
      <input
        type="number"
        disabled={!ready}
        min={min}
        max={max}
        style={select}
        value={typed[key]}
        onChange={(e) => store.type(key, e.target.value)}
      />
    </label>
  );

  const choice = (key: keyof SettingsForm, label: string, unset: string, values: string[]) => (
    <label>
      {label}
      <select
        style={select}
        disabled={!ready}
        value={typed[key]}
        onChange={(e) => store.type(key, e.target.value)}
      >
        <option value="">{unset}</option>
        {values.map((v) => (
          <option key={v} value={v}>
            {v}
          </option>
        ))}
      </select>
    </label>
  );

  const busy = starting || stopping;
  const running = status?.state === 'starting' || status?.state === 'ready';

  const defaults = {
    file_context: stored?.file_context ?? null,
    default_cache_ram_mib: stored?.default_cache_ram_mib ?? null,
    no_cache_ram: options.programs.find((p) => p.path === program)?.cache_ram === false,
    unread: model !== '' && !stored,
  };
  // What the picked program's help lists; null or missing: not known.
  const listed = options.programs.find((p) => p.path === program)?.sampling;
  const next = toSettings(typed);
  const visionFiles = picked?.vision_files ?? [];
  const visionLine = stored ? visionChange(stored.saved_vision ?? '', vision, visionFiles) : null;
  const changed = stored ? changes(stored.saved ?? toSettings(EMPTY_SETTINGS), next, defaults) : [];
  if (visionLine) changed.push(visionLine);
  const metrics = status?.metrics;
  const spill = processorWarning(metrics?.layers_on_gpu, metrics?.layers_total);
  const total =
    metrics?.context_per_slot != null && metrics.slots != null ? metrics.context_per_slot * metrics.slots : null;

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">llama.cpp server</h3>
        <button className="btn sm" disabled={busy} onClick={() => void offered.again()}>
          Refresh lists
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        Start a llama-server that is already installed on this computer. This panel installs and downloads nothing. It listens on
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

      {readNote([['the list of programs and model files', offered]])}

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
        {status?.run?.vision && running && (
          <div style={small}>
            {unknown ? 'Pictures: not known' : picturesText(status.run.vision.file, status.metrics.vision)}
            <br />
            {NO_PICTURES_IN_CHAT}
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
            Context in all: {total == null ? 'unknown' : `${sizeText(total)} tokens`} · Prompt speed:{' '}
            {known(status.metrics.prompt_tokens_per_second, ' tokens/s')} · Waiting requests:{' '}
            {known(status.metrics.waiting_requests)} · Layers on the graphics card:{' '}
            {layersText(status.metrics.layers_on_gpu, status.metrics.layers_total)} · Prompt cache in RAM:{' '}
            {status.run?.cache_ram_mib == null ? 'unknown' : `up to ${status.run.cache_ram_mib} MiB`}
            <br />
            {CACHE_NOT_COUNTED}
            {spill && <div style={danger}>{spill}</div>}
            <br />
            Pick it in the chat's model list. Whether a chat kept a stable prompt prefix is shown with each reply.
          </div>
        )}
      </div>

      <div className="control-group">
        <button className="btn sm" disabled={stopping || !(starting || status?.can_stop)} onClick={() => void post('stop')}>
          Stop
        </button>
        <button className="btn sm" disabled={busy || !status?.can_restart} onClick={restart}>
          Restart
        </button>
      </div>
      <div style={small}>Restart uses the choices of the last start, not settings saved since.</div>

      <div style={column}>
        {options.hidden_programs > 0 && (
          <div style={small}>
            llama-server inside TOOL's data or working folder is not offered ({options.hidden_programs} found there),
            because agents can write in those folders.
          </div>
        )}
        <label>
          Program
          <select style={select} value={program} onChange={(e) => setProgram(e.target.value)}>
            <option value="">
              {!found
                ? 'Which programs are installed is not known'
                : options.programs.length === 0
                  ? 'No llama-server found on this computer'
                  : 'Pick llama-server'}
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
          <select style={select} value={model} onChange={(e) => void store.pick(e.target.value)}>
            <option value="">Pick a model file TOOL has checked</option>
            {options.models.map((m) => (
              <option key={m.id} value={m.id} disabled={!m.usable}>
                {m.name} ({m.note ?? m.status})
              </option>
            ))}
          </select>
        </label>
        {(visionFiles.length > 0 || vision !== '') && (
          <label>
            Vision file (lets the model take pictures)
            <select style={select} disabled={!ready} value={vision} onChange={(e) => store.pickVision(e.target.value)}>
              <option value="">Off</option>
              {visionFiles.map((f) => (
                <option key={f.sha256} value={f.sha256} disabled={!f.usable}>
                  {f.name}, {fileSize(f.size)}
                  {f.usable ? '' : ` (${statusLabel(f.status)})`}
                </option>
              ))}
              {vision !== '' && !visionFiles.some((f) => f.sha256 === vision) && (
                <option value={vision}>{VISION_GONE}</option>
              )}
            </select>
          </label>
        )}
        {(visionFiles.length > 0 || vision !== '') && (
          <div style={small}>
            {NO_PICTURES_IN_CHAT} The model picker's memory estimate counts the largest vision file beside a model, whether
            or not one is picked here.
          </div>
        )}
        {field('context', 'Context size in all, shared by the slots (empty: from the model)', 256, 1048576)}
        {field('parallel', 'Parallel slots (empty: 1)', 1, 16)}
        {field('gpu_layers', 'GPU layers (empty: automatic)', 0, 999)}
        {choice('flash_attention', 'Flash attention (auto is off on older builds)', 'Engine default', [
          'auto',
          'on',
          'off',
        ])}
        {choice('kv_type_k', 'KV cache type K', 'Engine default', ['f16', 'q8_0', 'q4_0'])}
        {choice('kv_type_v', 'KV cache type V (q8_0 and q4_0 need flash attention)', 'Engine default', [
          'f16',
          'q8_0',
          'q4_0',
        ])}
        {field(
          'cache_ram_mib',
          `Prompt cache in RAM, MiB (empty: TOOL's default${
            defaults.default_cache_ram_mib == null ? '' : `, ${defaults.default_cache_ram_mib}`
          })`,
          0,
          32768,
        )}
        <div style={small}>{CACHE_NOT_COUNTED}</div>
        <div style={small}>
          Sampling defaults of the server. A change counts from the next start of the server. TOOL sends its own temperature
          with each message, so temperature isn't offered here.
        </div>
        {SAMPLING.map((p) => {
          const missing = listed != null && !listed.includes(p.key);
          return (
            <label key={p.key}>
              {p.label}, {p.min} to {p.max} (empty: as the server has it)
              {missing && ` - this program's help does not list ${p.flag}`}
              <input
                type="number"
                // A value already there can still be cleared.
                disabled={!ready || (missing && typed[p.key] === '')}
                min={p.min}
                max={p.max}
                step={p.step}
                style={select}
                value={typed[p.key]}
                onChange={(e) => store.type(p.key, e.target.value)}
              />
            </label>
          );
        })}
        <ul ref={valueList} tabIndex={-1} style={{ ...small, margin: 0, paddingLeft: 18 }} aria-label="What a start would use">
          {settingTexts(next, defaults).map(([label, text]) => (
            <li key={label}>{valueLine(label, text, next, defaults)}</li>
          ))}
          {(visionFiles.length > 0 || vision !== '') && (
            <li>Vision file: {stored ? visionName(vision, visionFiles) : 'not known'}</li>
          )}
        </ul>
        {view.readFailed && (
          <div role="alert" style={danger}>
            {READ_FAILED}{' '}
            <button className="btn sm" onClick={() => void store.retry()}>
              Try again
            </button>
          </div>
        )}
        {view.unusable && (
          <div>
            <button className="btn sm" disabled={saving} onClick={() => void change('remove')}>
              Remove saved settings
            </button>
          </div>
        )}
        {stored && (
          <div>
            {changed.length > 0 && (
              <div style={small}>
                Saving would change:
                {changed.map((line) => (
                  <div key={line}>{line}</div>
                ))}
              </div>
            )}
            <div className="control-group">
              <button className="btn sm" disabled={!ready || changed.length === 0} onClick={() => void change('save')}>
                Save for this model
              </button>
              <button className="btn sm" disabled={!ready || !stored.saved} onClick={() => void change('remove')}>
                Remove saved settings
              </button>
            </div>
          </div>
        )}
        <div>
          <button
            className="btn sm"
            disabled={busy || running || !ready || !program || blocked !== null}
            aria-describedby={blocked === null ? undefined : 'engine-start-blocked'}
            onClick={start}
          >
            Start
          </button>
          <div role="status" id="engine-start-blocked" style={danger}>
            {blocked !== null && `The picked model cannot be started: ${blocked}`}
          </div>
        </div>
      </div>
    </div>
  );
}
