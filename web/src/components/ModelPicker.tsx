import { useCallback, useEffect, useRef, useState } from 'react';
import { modelKey } from './EngineHostPanel';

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
  file_check: { status: 'checked' | 'suspicious' | 'changed' | 'not_checked' | 'unreadable'; detail: string; blocked: boolean } | null;
  running: boolean;
  paid: boolean;
  not_for_chat: string | null;
  split_unknown: boolean;
  price: { input_per_m: number; output_per_m: number } | null;
  allowed_by_privacy: boolean;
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

function sumText(s: Sum) {
  const gb = (n: number | null) => (n === null ? 'unknown' : `${n} GB`);
  const free = s.free_gpu_gb === null ? `${s.free_ram_gb} GB of memory free` : `${s.free_gpu_gb} GB free on the graphics card at the last scan, ${s.free_ram_gb} GB of RAM free`;
  return `Estimate: model ${gb(s.weights_gb)} + context memory for ${s.context_tokens} tokens ${gb(s.context_gb)} + extra ${s.extra_gb} GB = ${gb(s.total_gb)}, against ${free}.`;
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

export function ModelPicker({ sessionId, privacyClass, prompt, current, onChoose, onPinChange }: Props) {
  // A list belongs to the chat it was asked for.
  const [loaded, setLoaded] = useState<{ chat: string | null; list: PickerList } | null>(null);
  const data = loaded && loaded.chat === sessionId ? loaded.list : null;
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [search, setSearch] = useState('');
  const [quant, setQuant] = useState('');
  const [licence, setLicence] = useState('');
  const [capability, setCapability] = useState('');
  const [maxSize, setMaxSize] = useState('');
  const [minContext, setMinContext] = useState('');
  const [onlyFits, setOnlyFits] = useState(false);

  // Only the newest request for the list may change the panel.
  const newest = useRef(0);

  const send = useCallback(async (url: string, method: string, body: unknown, wanted: () => boolean = () => true): Promise<unknown> => {
    setError('');
    try {
      const res = await fetch(url, { method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
      if (!res.ok) {
        const why = await errorText(res);
        if (wanted()) setError(why);
        return null;
      }
      const reply = await res.json();
      return wanted() ? reply : null;
    } catch {
      if (wanted()) setError('The gateway could not be reached.');
      return null;
    }
  }, []);

  const load = useCallback(async () => {
    const mine = ++newest.current;
    const wanted = () => mine === newest.current;
    setBusy(true);
    const request = { session_id: sessionId, privacy_class: privacyClass, prompt, current };
    const d = await send('/api/model-picker', 'POST', request, wanted);
    if (!wanted()) return;
    if (d) setLoaded({ chat: sessionId, list: d as PickerList });
    setBusy(false);
    // The prompt and current model are read when asked, not on each keystroke.
    // eslint-disable-next-line react-hooks/exhaustive-deps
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

  const stillShown = () => {
    const chat = sessionId;
    return () => shownChat.current === chat;
  };

  const pin = async (model: Key | null) => {
    const request = { session_id: sessionId, privacy_class: privacyClass, model };
    if (await send('/api/model-picker/pin', 'PUT', request, stillShown())) {
      onPinChange?.();
      await latestLoad.current();
    }
  };

  const use = async (model: Key) => {
    const { provider, model_id, hosted } = model;
    const request = { session_id: sessionId, privacy_class: privacyClass, provider, model_id, hosted };
    const d = await send('/api/model-picker/use', 'POST', request, stillShown());
    if (d) onChoose?.(d as PickedModel);
  };

  const allowPaid = async (allow: boolean) => {
    if (await send('/api/model-picker/allow-paid', 'PUT', { allow })) await latestLoad.current();
  };

  const entries = data?.entries ?? [];
  const options = (values: (string | null | undefined)[]) => [...new Set(values.filter((v): v is string => !!v))].sort();
  const visible = entries.filter((e) => {
    const ctx = e.loaded_ctx.value ?? e.declared_ctx.value;
    return (
      `${e.name} ${e.provider}`.toLowerCase().includes(search.toLowerCase()) &&
      (!quant || e.quant.value === quant) &&
      (!licence || e.licence.value === licence) &&
      (!capability || !!e.capabilities.value?.includes(capability)) &&
      (!maxSize || (e.disk_gb.value !== null && e.disk_gb.value <= Number(maxSize))) &&
      (!minContext || (ctx !== null && ctx >= Number(minContext))) &&
      (!onlyFits || e.fit.badge === 'fits')
    );
  });
  const nameOf = (k: Key) => entries.find((e) => same(k, e))?.name ?? k.model_id;

  const filter = (label: string, value: string, set: (v: string) => void, values: string[]) => (
    <select className="select-pill" aria-label={label} value={value} onChange={(e) => set(e.target.value)}>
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
      {error && <p role="alert">{error}</p>}
      {data && (
        <>
          <section aria-label="Automatic choice">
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
              {data.choice.reasons.map((r) => (
                <li key={r}>{r}</li>
              ))}
            </ul>
            {data.choice.runners_up.map((r) => (
              <p className="muted-sm" key={modelKey(r.model)}>
                Not {nameOf(r.model)}: {r.why_not}
              </p>
            ))}
            {data.choice.pick && onChoose && (
              <button type="button" className="btn sm" onClick={() => use(data.choice.pick!)}>
                Use this model
              </button>
            )}
            {(data.pin || data.pin_error) && (
              <button type="button" className="btn sm" onClick={() => pin(null)}>
                Remove the pin
              </button>
            )}
            <label className="kv-row">
              <span>Let the automatic choice pick paid models</span>
              <input type="checkbox" checked={data.allow_paid} onChange={(e) => allowPaid(e.target.checked)} />
            </label>
          </section>

          <div className="control-group" style={{ flexWrap: 'wrap' }}>
            <input className="select-pill" aria-label="Search models" placeholder="Search" value={search} onChange={(e) => setSearch(e.target.value)} />
            <input className="select-pill" aria-label="Largest size in GB" type="number" min="0" placeholder="Max size GB" value={maxSize} onChange={(e) => setMaxSize(e.target.value)} />
            <input className="select-pill" aria-label="Smallest context in tokens" type="number" min="0" placeholder="Min context" value={minContext} onChange={(e) => setMinContext(e.target.value)} />
            {filter('Quantisation', quant, setQuant, options(entries.map((e) => e.quant.value)))}
            {filter('Licence', licence, setLicence, options(entries.map((e) => e.licence.value)))}
            {filter('Capability', capability, setCapability, options(entries.flatMap((e) => e.capabilities.value ?? [])))}
            <label>
              <input type="checkbox" checked={onlyFits} onChange={(e) => setOnlyFits(e.target.checked)} /> Fits this computer
            </label>
          </div>

          {data.notes.map((n) => (
            <p className="muted-sm" key={n}>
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
                  return (
                    <div className="card" key={modelKey(e)} style={{ overflowWrap: 'anywhere' }}>
                      <div className="card-header">
                        <strong>{e.name}</strong>
                        <span className="badge">{e.loaded.value === true && e.fit.badge === 'fits' ? 'Loaded' : BADGE[e.fit.badge]}</span>
                      </div>
                      <p className="muted-sm">
                        {e.provider} · {e.device} · {show('size on disk', e.disk_gb, (v) => `${v} GB`)} · {show('memory needed', e.memory_gb, (v) => `${v} GB`)} ·{' '}
                        {show('quantisation', e.quant)} · {show('context the model allows', e.declared_ctx)} · {show('context loaded', e.loaded_ctx)} ·{' '}
                        {show('loaded', e.loaded, (v) => (v ? 'yes' : 'no'))} · {show('licence', e.licence)} · {show('speed', e.tok_per_sec, (v) => `${v} tokens/s`)} ·{' '}
                        {show('can', e.capabilities, (v) => v.join(', '))}
                      </p>
                      <p className="muted-sm">
                        {e.fit.reason}
                        {e.fit.sum && ` ${sumText(e.fit.sum)}`}
                      </p>
                      {e.paid && (
                        <p className="muted-sm">
                          {e.price ? `Price: $${e.price.input_per_m} in / $${e.price.output_per_m} out per million tokens.` : 'Price: unknown.'}
                        </p>
                      )}
                      {e.file_check && (
                        <p className="muted-sm">
                          {CHECK[e.file_check.status]}: {e.file_check.detail}
                        </p>
                      )}
                      {e.not_for_chat && <p className="muted-sm">{e.not_for_chat}</p>}
                      {e.split_unknown && <p className="muted-sm">TOOL could not tell whether this model is split over several files.</p>}
                      {!e.running && <p className="muted-sm">Start it in your engine first.</p>}
                      {!e.allowed_by_privacy && (
                        <p className="muted-sm">
                          {e.device === 'Location unknown' ? 'Ollama did not say where it runs.' : 'The privacy level does not allow this model.'}
                        </p>
                      )}
                      {onChoose && (
                        <button type="button" className="btn sm" disabled={!usable || !e.running} onClick={() => use(e)}>
                          Use
                        </button>
                      )}
                      {sessionId && (
                        <button type="button" className="btn sm" disabled={!usable && !pinned} onClick={() => pin(pinned ? null : { provider: e.provider, model_id: e.model_id, hosted: e.hosted })}>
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
