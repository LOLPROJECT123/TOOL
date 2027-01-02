// Words and values for the llama.cpp load settings (#118).

/** As the gateway saves them: `null` is "not set". */
export interface Settings {
  context: number | null;
  parallel: number | null;
  gpu_layers: number | null;
  flash_attention: string | null;
  kv_type_k: string | null;
  kv_type_v: string | null;
  cache_ram_mib: number | null;
  top_k: number | null;
  top_p: number | null;
  min_p: number | null;
  repeat_penalty: number | null;
}

/**
 * Sampling defaults of the server, each with its allowed range. There is no
 * temperature: TOOL sends its own with each message.
 */
export const SAMPLING = [
  { key: 'top_k', label: 'Top-k', flag: '--top-k', min: 0, max: 1000, step: 1 },
  { key: 'top_p', label: 'Top-p', flag: '--top-p', min: 0, max: 1, step: 'any' },
  { key: 'min_p', label: 'Min-p', flag: '--min-p', min: 0, max: 1, step: 'any' },
  { key: 'repeat_penalty', label: 'Repeat penalty', flag: '--repeat-penalty', min: 0.5, max: 2, step: 'any' },
] as const;

const AS_SERVER = 'as the server has it';
const NOT_KNOWN = 'not known';

/** The same as the form holds them: an empty text is "not set". */
export type SettingsForm = Record<keyof Settings, string>;

export const EMPTY_SETTINGS: SettingsForm = {
  context: '',
  parallel: '',
  gpu_layers: '',
  flash_attention: '',
  kv_type_k: '',
  kv_type_v: '',
  cache_ram_mib: '',
  top_k: '',
  top_p: '',
  min_p: '',
  repeat_penalty: '',
};

/** What a model has when nothing is saved for it. */
export interface Defaults {
  file_context: number | null;
  default_cache_ram_mib: number | null;
  /** The picked program has no `--cache-ram`, so TOOL passes no default. */
  no_cache_ram?: boolean;
  /** A model is picked and what is saved for it has not been read. */
  unread?: boolean;
}

const NO_CACHE_FLAG = "the engine's own (this build has no --cache-ram)";

/** Shown beside the prompt cache figure. */
export const CACHE_NOT_COUNTED = "This memory is not counted in the model picker's estimate.";

const number = (v: string) => (v.trim() === '' ? null : Number(v));

export function toSettings(f: SettingsForm): Settings {
  return {
    context: number(f.context),
    parallel: number(f.parallel),
    gpu_layers: number(f.gpu_layers),
    flash_attention: f.flash_attention || null,
    kv_type_k: f.kv_type_k || null,
    kv_type_v: f.kv_type_v || null,
    cache_ram_mib: number(f.cache_ram_mib),
    top_k: number(f.top_k),
    top_p: number(f.top_p),
    min_p: number(f.min_p),
    repeat_penalty: number(f.repeat_penalty),
  };
}

export function toForm(s: Partial<Settings> | null): SettingsForm {
  const form = { ...EMPTY_SETTINGS };
  for (const key of Object.keys(form) as (keyof Settings)[]) form[key] = String(s?.[key] ?? '');
  return form;
}

export const sizeText = (n: number) => (n > 0 && n % 1024 === 0 ? `${n / 1024}K` : String(n));

/** The engine may shrink a context that was left unset, so it is "up to". */
function contextText(s: Settings, d: Defaults) {
  if (s.context != null) return sizeText(s.context);
  return d.file_context == null ? 'from the model file' : `up to ${sizeText(d.file_context)}`;
}

/** Every setting in words, as it would be used. */
export function settingTexts(s: Settings, d: Defaults): [string, string][] {
  const slots = s.parallel ?? 1;
  const total = s.context ?? d.file_context;
  const cache = s.cache_ram_mib ?? (d.no_cache_ram ? null : d.default_cache_ram_mib);
  return [
    ['Context', contextText(s, d)],
    [
      'Context per slot',
      total == null || slots < 1
        ? 'unknown'
        : `${s.context == null ? 'up to ' : ''}${sizeText(Math.floor(total / slots))}`,
    ],
    ['Parallel slots', String(slots)],
    ['GPU layers', s.gpu_layers == null ? 'automatic' : String(s.gpu_layers)],
    [
      'Flash attention',
      s.flash_attention == null
        ? 'engine default (auto; off on older builds)'
        : s.flash_attention === 'auto'
          ? 'auto (off on older builds)'
          : s.flash_attention,
    ],
    ['KV cache type K', s.kv_type_k ?? 'engine default'],
    ['KV cache type V', s.kv_type_v ?? 'engine default'],
    ['Prompt cache in RAM', cache != null ? `${cache} MiB` : d.no_cache_ram ? NO_CACHE_FLAG : "TOOL's default"],
    ...SAMPLING.map((p): [string, string] => [p.label, d.unread ? NOT_KNOWN : String(s[p.key] ?? AS_SERVER)]),
  ];
}

/** Where a value comes from. */
export function sourceText(label: string, s: Settings, d: Defaults): string {
  // Per slot: the owner's if they set the total or the number of slots.
  if (label === 'Context per slot') {
    if ((s.context ?? d.file_context) == null) return 'unknown';
    return s.context == null && s.parallel == null ? 'from the model file' : 'you set it';
  }
  const sampling = SAMPLING.find((p) => p.label === label);
  if (sampling) return d.unread ? NOT_KNOWN : s[sampling.key] != null ? 'you set it' : AS_SERVER;
  const set: Record<string, unknown> = {
    Context: s.context,
    'Parallel slots': s.parallel,
    'GPU layers': s.gpu_layers,
    'Flash attention': s.flash_attention,
    'KV cache type K': s.kv_type_k,
    'KV cache type V': s.kv_type_v,
    'Prompt cache in RAM': s.cache_ram_mib,
  };
  if (set[label] != null) return 'you set it';
  if (label === 'Prompt cache in RAM' && d.no_cache_ram) return "the engine's default";
  return label === 'Context' ? 'from the model file' : "TOOL's default";
}

/** A value and where it comes from, without saying the same twice. */
export function valueLine(label: string, text: string, s: Settings, d: Defaults): string {
  const source = sourceText(label, s, d);
  const said = text.includes(source) || text.startsWith('engine default') || text.startsWith("the engine's own");
  return said ? `${label}: ${text}` : `${label}: ${text} (${source})`;
}

/** The setting behind each line; the context per slot follows from two. */
const KEYS: Record<string, keyof Settings> = {
  Context: 'context',
  'Parallel slots': 'parallel',
  'GPU layers': 'gpu_layers',
  'Flash attention': 'flash_attention',
  'KV cache type K': 'kv_type_k',
  'KV cache type V': 'kv_type_v',
  'Prompt cache in RAM': 'cache_ram_mib',
  ...Object.fromEntries(SAMPLING.map((p) => [p.label, p.key])),
};

/**
 * What saving would change, for example "Context: 32K -> 64K". The stored values
 * are compared, so choosing what is the default anyway is listed too.
 */
export function changes(saved: Settings, next: Settings, d: Defaults): string[] {
  const after = settingTexts(next, d);
  return settingTexts(saved, d).flatMap(([label, before], i) => {
    const now = after[i][1];
    const key = KEYS[label];
    if (key ? saved[key] === next[key] : before === now) return [];
    if (before !== now) return [`${label}: ${before} -> ${now}`];
    return [`${label}: ${before} (${sourceText(label, saved, d)}) -> ${now} (${sourceText(label, next, d)})`];
  });
}

/** How long a settings request may take before it counts as unanswered. */
export const SETTINGS_WAIT_MS = 10000;
export const READ_FAILED = 'Could not read the saved settings for this model.';
export const SAVE_UNCONFIRMED = 'Could not confirm that the settings were saved.';
export const REMOVE_UNCONFIRMED = 'Could not confirm that the saved settings were removed.';

/** What the gateway holds for one model file. */
export interface Stored {
  model: string;
  /** Of the file as it was opened; sent back with every change and start. */
  sha256: string;
  saved: Settings | null;
  /** SHA-256 of the saved vision file; null: none. */
  saved_vision?: string | null;
  file_context: number | null;
  default_cache_ram_mib: number;
}

/** A vision file recorded beside a model file, as the gateway offers it. */
export interface VisionFile {
  sha256: string;
  name: string;
  size: number;
  status: string;
  usable: boolean;
}

export const fileSize = (bytes: number) =>
  bytes >= 1024 ** 3
    ? `${(bytes / 1024 ** 3).toFixed(1)} GiB`
    : bytes >= 1024 ** 2
      ? `${Math.round(bytes / 1024 ** 2)} MiB`
      : `${bytes} bytes`;

export const VISION_GONE = 'The saved vision file is not beside this model';

export const NO_PICTURES_IN_CHAT = "TOOL's chats can't send pictures yet; for now only Check this model uses it.";

/** The picked vision file by name; empty: off. */
export const visionName = (sha: string, files: VisionFile[]) =>
  sha === '' ? 'Off' : (files.find((f) => f.sha256 === sha)?.name ?? VISION_GONE);

/** What saving would change about the vision file; null: nothing. */
export function visionChange(saved: string, next: string, files: VisionFile[]): string | null {
  if (saved === next) return null;
  return `Vision file: ${visionName(saved, files)} -> ${visionName(next, files)}`;
}

/**
 * Pictures, by what the running server reports. `reported` is `null` when it
 * says nothing about them.
 */
export function picturesText(file: string, reported: boolean | null | undefined): string {
  if (reported === true) return `Pictures: on, ${file}`;
  const no = reported === false ? ': the server reports that it takes no pictures' : '';
  return `Pictures: asked for (${file}), not confirmed${no}`;
}

export interface ModelSettings {
  /** The model file picked; empty: none. */
  model: string;
  typed: SettingsForm;
  /** SHA-256 of the vision file picked; empty: none. */
  vision: string;
  stored: Stored | null;
  /** What is saved cannot be used and can only be removed. */
  unusable: boolean;
  readFailed: boolean;
  /** The models with a save or removal on its way. */
  saving: readonly string[];
  error: string;
}

/** The fields, Save and Start work only then, so nothing typed is written over. */
export const isReady = (v: ModelSettings) => v.stored !== null && v.stored.model === v.model && !v.saving.includes(v.model);

/** The refusals that say the model file is another one now. */
export const saysFileChanged = (why: string) => why.includes('Open the model again') || why.includes('pick the file again');

export async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

type Send = (url: string, init: RequestInit) => Promise<Response>;

/** The picked model, its fields and what is saved for it. */
export function modelSettingsStore(send: Send = (url, init) => fetch(url, init), waitMs = SETTINGS_WAIT_MS) {
  const closed = { typed: EMPTY_SETTINGS, vision: '', stored: null, unusable: false, readFailed: false };
  let view: ModelSettings = { model: '', ...closed, saving: [], error: '' };
  const listeners = new Set<() => void>();
  const set = (next: Partial<ModelSettings>) => {
    view = { ...view, ...next };
    listeners.forEach((tell) => tell());
  };
  const ask = (model: string, method: string, body?: unknown) =>
    send(`/api/engine-host/settings/${encodeURIComponent(model)}`, {
      method,
      headers: body ? { 'Content-Type': 'application/json' } : undefined,
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(waitMs),
    });
  const show = (model: string, answer: Omit<Stored, 'model'>) =>
    set({
      stored: { ...answer, model },
      typed: toForm(answer.saved),
      vision: answer.saved_vision ?? '',
      unusable: false,
      readFailed: false,
    });

  // Only the answer to the latest read counts.
  let reads = 0;
  const read = async (model: string) => {
    const mine = ++reads;
    const wanted = () => mine === reads && view.model === model;
    set({ stored: null, unusable: false, readFailed: false });
    try {
      const res = await ask(model, 'GET');
      if (res.ok) {
        const answer = await res.json();
        if (wanted()) show(model, answer);
        return;
      }
      const why = await errorText(res);
      if (!wanted()) return;
      if (res.status === 409) set({ unusable: true, error: why });
      else set({ readFailed: true });
    } catch {
      if (wanted()) set({ readFailed: true });
    }
  };

  /** A refusal about `about`: its form is closed only if it is still the one open. */
  const refused = (about: string | null, why: string) => {
    set({ error: why });
    if (saysFileChanged(why) && about !== null && view.model === about) set({ model: '', ...closed });
  };

  const change = async (method: 'PUT' | 'DELETE') => {
    const { model, stored, typed, vision, unusable } = view;
    if (!model || view.saving.includes(model) || (method === 'PUT' && !stored)) return;
    const seen = stored && !unusable ? { sha256: stored.sha256 } : undefined;
    const body = method === 'PUT' ? { ...seen, settings: toSettings(typed), vision: vision || null } : seen;
    set({ saving: [...view.saving, model], error: '' });
    const done = () => set({ saving: view.saving.filter((m) => m !== model) });
    try {
      const res = await ask(model, method, body);
      if (res.ok) {
        const answer = await res.json();
        done();
        if (view.model === model) show(model, answer);
        return;
      }
      const why = await errorText(res);
      done();
      if (view.model !== model) return;
      refused(model, why);
      // Picked again while the request was out: nothing has been read since.
      if (view.model === model && !view.stored) await read(model);
    } catch {
      done();
      if (view.model !== model) return;
      set({ error: method === 'PUT' ? SAVE_UNCONFIRMED : REMOVE_UNCONFIRMED });
      await read(model);
    }
  };

  return {
    get: () => view,
    subscribe: (tell: () => void) => {
      listeners.add(tell);
      return () => {
        listeners.delete(tell);
      };
    },
    pick: (model: string) => {
      set({ model, ...closed, error: '' });
      // While a save for it is out, its answer is what is shown.
      return model && !view.saving.includes(model) ? read(model) : Promise.resolve();
    },
    retry: () => (view.model ? read(view.model) : Promise.resolve()),
    type: (key: keyof SettingsForm, value: string) => set({ typed: { ...view.typed, [key]: value } }),
    pickVision: (vision: string) => set({ vision }),
    save: () => change('PUT'),
    remove: () => change('DELETE'),
    refused,
    report: (error: string) => set({ error }),
  };
}

/** Moves focus to `target` when the answer is there, unless something was clicked or focused since the press. */
export async function focusIfUntouched(
  page: EventTarget,
  answer: () => Promise<unknown>,
  target: () => { focus: (options?: { preventScroll?: boolean }) => void } | null,
  closed: AbortSignal,
): Promise<void> {
  let touched = false;
  const note = () => {
    touched = true;
  };
  const events = ['focusin', 'pointerdown'];
  const stop = () => events.forEach((e) => page.removeEventListener(e, note, true));
  events.forEach((e) => page.addEventListener(e, note, true));
  closed.addEventListener('abort', stop);
  try {
    await answer();
  } finally {
    stop();
    closed.removeEventListener('abort', stop);
  }
  if (!touched && !closed.aborted) target()?.focus({ preventScroll: true });
}

export function layersText(onGpu: number | null | undefined, total: number | null | undefined): string {
  return onGpu == null || total == null ? 'unknown' : `${onGpu} of ${total}`;
}

/** A warning when the server said that not every layer is on the graphics card. */
export function processorWarning(onGpu: number | null | undefined, total: number | null | undefined): string | null {
  if (onGpu == null || total == null || onGpu >= total) return null;
  return `${total - onGpu} of ${total} layers run on the processor. Replies are slower. A smaller context or a smaller file may fit.`;
}
