// What the model downloads page works out and asks. No page code here, so it
// can be tested on its own. The routes are those of docs/model-downloads.md.

import { airplaneHolds, envOnly } from './airplane.ts';

export const SEARCH_NOTE = 'Your search words are sent to huggingface.co.';
export const LOCAL_ONLY_TEXT =
  'Local Only is on, so TOOL downloads nothing. Turn it off in Settings → Privacy → Local Only lock (on a phone: Home, the privacy button) to download.';
export const UNSURE_TEXT =
  'TOOL could not tell whether Local Only or Airplane Mode is on, so it is treated as on and nothing is downloaded. Come back to this window to check again.';
export const AIRPLANE_TEXT = 'Airplane Mode is on, so TOOL downloads nothing. Turn it off in Settings → Airplane Mode to download.';
export const TERMS_TEXT = 'This model asks you to accept terms on Hugging Face first. TOOL cannot download it yet.';
export const CLOSED_TEXT =
  'This model is gated or private, or Hugging Face did not say that it is open. TOOL cannot download it yet.';
export const ASKING_TEXT = 'Asking Hugging Face about this file…';
export const RESUME_CHECK_TEXT =
  'Waiting for TOOL. If it has to check the whole file, this takes minutes. Keep this page open.';
export const SAME_FILE_TEXT = 'The file is the one the page listed. That does not say the model is good or safe.';
export const START_HINT = 'Press Refresh lists in the panel above, then pick it there.';
export const CHECKING_TEXT = 'Checking the file. This can take minutes for a large file.';
export const CLOSING_TEXT = 'Closing this page does not stop a download.';

/** Reasons the gateway stores that change what the page offers. */
const PREPARING = 'Downloaded. The check for the engine is still being prepared.';
const NOT_PREPARED = 'Downloaded. TOOL was stopped before it recorded the SHA-256. The engine start checks the file.';
const NOT_RECORDED = 'Downloaded, but TOOL could not record its SHA-256 for later checks.';
const IN_USE = 'In use by another TOOL.';
const CHANGED_AFTER = 'The file changed after it was checked. TOOL will not start it.';

export interface Found {
  repo: string;
  license: string;
  gated: boolean | null;
  downloads: number | null;
}

/** The model picker's estimate for a listed file, as the gateway sends it. */
export interface Fit {
  badge: string;
  reason: string;
  /** 'card', 'shared', 'main' (no graphics card) or 'unsure'. */
  memory: string | null;
  short_gb: number | null;
  /** The files the whole model is in. */
  parts: number;
}

export interface ListedFile {
  file: string;
  size: number | null;
  refused: string | null;
  fit?: Fit | null;
}

export interface Repository {
  repo: string;
  revision: string;
  license: string;
  gated_or_private: boolean;
  files: ListedFile[];
  list_cut_off: boolean;
}

export interface Row {
  id: string;
  repo: string;
  revision: string;
  file: string;
  size: number;
  license: string;
  state: string;
  bytes_done: number;
  reason: string;
}

// --- answers ---

/** `lost`: nobody can say whether the gateway did what was asked. */
export type Answer =
  | { kind: 'ok'; status: number; data: unknown }
  | { kind: 'refused'; message: string; data: unknown }
  | { kind: 'lost' };

export type Fetch = (url: string, init?: RequestInit) => Promise<Response>;

export async function ask(fetcher: Fetch, path: string, method = 'GET', body?: unknown, waitMs: number | null = 120000): Promise<Answer> {
  try {
    const res = await fetcher(path, {
      method,
      headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: waitMs === null ? undefined : AbortSignal.timeout(waitMs),
    });
    let data: unknown = null;
    try {
      data = await res.json();
    } catch {
      /* not JSON */
    }
    const said = (data as { error?: unknown } | null)?.error;
    if (res.ok) return data && typeof data === 'object' ? { kind: 'ok', status: res.status, data } : { kind: 'lost' };
    if (typeof said === 'string') return { kind: 'refused', message: said, data };
    // Without the gateway's own words a server error may come from anywhere.
    return res.status >= 500 ? { kind: 'lost' } : { kind: 'refused', message: `Request failed (HTTP ${res.status}).`, data };
  } catch {
    return { kind: 'lost' };
  }
}

/**
 * `null`: it could not be read. The gateway refuses by itself either way.
 * `said` hears the words that name the switch.
 */
export async function readLocalOnly(fetcher: Fetch, said?: (words: string) => void): Promise<boolean | null> {
  const answer = await ask(fetcher, '/api/settings/local-only', 'GET', undefined, 10000);
  const data = (answer.kind === 'ok' ? answer.data : null) as { enabled?: unknown; airplane?: unknown; source?: unknown } | null;
  const enabled = data?.enabled;
  // "Not locked" counts only with Airplane Mode said to be off.
  if (typeof enabled !== 'boolean' || (!enabled && typeof data?.airplane !== 'boolean')) {
    said?.(UNSURE_TEXT);
    return null;
  }
  said?.(airplaneHolds(data) ? AIRPLANE_TEXT : data?.source === 'env' ? envOnly('download', 'TOOL downloads nothing') : LOCAL_ONLY_TEXT);
  return enabled;
}

/** Numbers the requests of one kind, so that a late answer can be dropped. */
export function latest() {
  let n = 0;
  return {
    next: () => ++n,
    current: (mine: number) => mine === n,
    drop: () => void n++,
  };
}

// --- reading the list ---

/**
 * Reads once when asked, and again after `delayMs` only while `read` says that
 * something is active. One read at a time; nothing runs after `stop`.
 */
export function createPoller(
  read: () => Promise<boolean>,
  delayMs: number,
  set: (run: () => void, ms: number) => unknown = (run, ms) => setTimeout(run, ms),
  clear: (timer: unknown) => void = (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
) {
  let timer: unknown;
  let reading = false;
  let again = false;
  let stopped = false;
  async function now(): Promise<void> {
    if (stopped) return;
    if (reading) {
      again = true;
      return;
    }
    reading = true;
    clear(timer);
    let more = false;
    do {
      again = false;
      more = await read().catch(() => false);
    } while (again && !stopped);
    reading = false;
    if (more && !stopped) timer = set(() => void now(), delayMs);
  }
  return {
    now,
    stop() {
      stopped = true;
      clear(timer);
    },
  };
}

export const running = (row: Row) => row.state === 'downloading' || row.state === 'checking';

/** Something is still going on, so the list is worth reading again. */
export const active = (row: Row) => running(row) || (row.state === 'done' && row.reason === PREPARING);

export function rowsOf(data: unknown): Row[] | null {
  const rows = (data as { downloads?: unknown } | null)?.downloads;
  return Array.isArray(rows) ? (rows as Row[]) : null;
}

// --- one row ---

export interface Shown {
  label: string;
  detail: string;
  /** `null`: no bar. `'busy'`: something runs and there is no figure for it. */
  progress: number | 'busy' | null;
  pause: boolean;
  resume: string | null;
  remove: boolean;
  finished: boolean;
}

export function percent(done: number, size: number): number | null {
  if (!Number.isFinite(done) || !Number.isFinite(size) || size <= 0 || done < 0) return null;
  return Math.min(100, Math.floor((done / size) * 100));
}

export function shownRow(row: Row): Shown {
  const other = row.reason === IN_USE;
  const base: Shown = { label: '', detail: row.reason, progress: null, pause: false, resume: null, remove: false, finished: false };
  switch (row.state) {
    case 'downloading':
      return { ...base, label: 'Downloading', progress: percent(row.bytes_done, row.size) ?? 'busy', pause: !other };
    case 'checking':
      return { ...base, label: CHECKING_TEXT, progress: 'busy', pause: !other };
    case 'paused':
    case 'cancelled':
      return {
        ...base,
        label: 'Paused. What arrived is kept.',
        detail: row.reason && !other ? `When it stopped: ${row.reason}` : row.reason,
        progress: percent(row.bytes_done, row.size),
        resume: 'Resume',
        remove: true,
      };
    case 'failed':
      return { ...base, label: 'Did not finish', resume: 'Try again', remove: true };
    case 'done':
      if (row.reason === NOT_PREPARED || row.reason === NOT_RECORDED) {
        return { ...base, label: 'Downloaded', resume: 'Check and record it again', finished: true };
      }
      // Any other reason says something is wrong or still going on.
      return { ...base, label: 'Downloaded', finished: row.reason === '' };
    default:
      // A state this page does not know is not called done or failed.
      return { ...base, label: 'State unknown' };
  }
}

/**
 * What to say aloud: the rows whose words changed since `before`. No figure
 * that moves is in it. Nothing is said for the first list, when `before` is null.
 */
export function news(before: Map<string, string> | null, rows: Row[]) {
  const lines = new Map(
    rows.map((r) => {
      const { label, detail } = shownRow(r);
      const line = [`${r.file}: ${label}`, detail].filter(Boolean).map((s) => s.replace(/\.?$/, '.')).join(' ');
      return [r.id, line];
    }),
  );
  const said = before ? [...lines].filter(([id, line]) => before.get(id) !== line).map(([, line]) => line).join(' ') : '';
  return { lines, said };
}

/** The gateway has already removed the partial file of such a row. */
export const nothingKept = (row: Row) => row.state === 'failed' && row.bytes_done === 0;

export interface Reading {
  id: string;
  bytes: number;
  at: number;
}

/** Bytes per second between two readings of one download, or unknown. */
export function speed(before: Reading | undefined, now: Reading): number | null {
  if (!before || before.id !== now.id || now.at <= before.at || now.bytes <= before.bytes) return null;
  return ((now.bytes - before.bytes) * 1000) / (now.at - before.at);
}

// --- what is shown about a file ---

export function sizeText(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes <= 0) return 'unknown';
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(2)} GB`;
  if (bytes >= 1e6) return `${(bytes / 1e6).toFixed(1)} MB`;
  return `${Math.ceil(bytes / 1e3)} KB`;
}

export const FIT_NOTE =
  'The estimates count the model file (all its parts together) and the engine’s working memory, against the memory free when this list was read; graphics memory is as of the last hardware scan. Not counted: the context memory, which grows with the length of a chat, a separate vision file, and programs you open later. 1 GB is 1,073,741,824 bytes here, so a figure can be smaller than the file size shown. No estimate stops a download.';

const FITS: Record<string, string> = {
  fits: 'Estimate: fits, context not counted.',
  partly_on_gpu: 'Estimate: partly on the graphics card, the rest in main memory, which is slower.',
  too_large: 'Estimate: too large for the memory free now.',
};
const MEMORY: Record<string, string> = {
  main: 'No separate graphics card was found: it would run on the processor, from main memory.',
  shared: 'This computer has one memory, shared by the system and the graphics processor.',
  unsure: 'The graphics memory reading is missing or may be wrong.',
};

/** Whether the file would fit, in words. Anything not understood is "not known". */
export function fitText(fit: Fit | null | undefined): string {
  const unknown = 'Whether it fits is not known.';
  if (!fit || typeof fit.reason !== 'string') return unknown;
  // A vision file: there is nothing to judge, so no "not known" either.
  if (fit.badge === 'addition') return fit.reason;
  const head = FITS[fit.badge];
  // Without a verdict, what is said about the memory or the parts adds nothing.
  if (!head) return `${unknown} ${fit.reason}`;
  return [
    head,
    fit.reason,
    MEMORY[fit.memory ?? ''],
    typeof fit.short_gb === 'number' && `It would leave less than the system keeps free: short by ${fit.short_gb.toFixed(2)} GB.`,
    fit.parts > 1 && `All ${fit.parts} parts of this model are counted together.`,
  ]
    .filter(Boolean)
    .join(' ');
}

/** As a count of bytes that have arrived: none yet is a real zero. */
export const arrivedText = (bytes: number) => (bytes === 0 ? '0 KB' : sizeText(bytes));

const QUANT =
  /[-._](I?Q[1-8](?:_(?:0|1|K_XL|K_S|K_M|K_L|K|XXXS|XXS|XS|NL|S|M))?|TQ[12]_0|BF16|FP16|F16|F32)(?=$|[-.])/gi;

/** Read from the file name only, so "unknown" when the name does not say. */
export function quantization(file: string): string {
  const found = [...file.replace(/\.gguf$/i, '').matchAll(QUANT)];
  return found.length ? found[found.length - 1][1].toUpperCase() : 'unknown';
}

export const stated = (license: string) => license !== '' && license !== 'not stated';

export function licenseText(license: string): string {
  return stated(license)
    ? `Licence stated by the publisher: ${license}. TOOL has not checked it.`
    : 'The publisher states no licence.';
}

const PIECE = /^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,95}$/;
const piece = (s: string) => PIECE.test(s) && !s.includes('..') && !s.endsWith('.');

/** A link to huggingface.co built from checked names, or none. */
export function hubLink(repo: string, revision?: string): string | null {
  const parts = repo.split('/');
  if (parts.length !== 2 || !parts.every(piece)) return null;
  if (revision !== undefined && !/^([0-9a-f]{40}|[0-9a-f]{64})$/.test(revision)) return null;
  return `https://huggingface.co/${parts[0]}/${parts[1]}${revision ? `/tree/${revision}` : ''}`;
}

// --- deleting a downloaded model ---

/** A finished file that nothing is working on. The gateway checks the rest. */
export const deletable = (row: Row) => row.state === 'done' && row.reason !== PREPARING && row.reason !== IN_USE;

/** Asked before a model file is deleted. */
export function deleteQuestion(row: Row): string {
  const asked = `Delete ${row.file} (${sizeText(row.size)}) from this computer?`;
  // Only where the record says exactly what to ask Hugging Face for, and the
  // file was not found changed: a changed file is not what would be downloaded.
  return row.reason !== CHANGED_AFTER && hubLink(row.repo, row.revision)
    ? `${asked} It can be downloaded again from Hugging Face, unless the publisher removes or closes it.`
    : asked;
}

/** The bytes the gateway says it freed, or null when the answer does not say this file was deleted. */
export function deletedBytes(data: unknown, id: string): number | null {
  const said = data as { deleted?: unknown; freed?: unknown } | null;
  return said?.deleted === id && typeof said.freed === 'number' ? said.freed : null;
}

/** The file was not there any more, so the gateway only took it off its list. */
export const saysGone = (data: unknown) => (data as { gone?: unknown } | null)?.gone === true;

/** A tick counts for the licence and revision it was made under, nothing else. */
export const tickKey = (repo: Repository) => JSON.stringify([repo.repo, repo.revision, repo.license]);

export function canStart(repo: Repository, file: ListedFile, ticked: string, localOnly: boolean | null, busy: boolean) {
  return !busy && localOnly === false && !repo.gated_or_private && !file.refused && ticked === tickKey(repo);
}

export const startBody = (repo: Repository, file: ListedFile) => ({
  repo: repo.repo,
  revision: repo.revision,
  file: file.file,
  license_seen: repo.license,
  accepted: true,
});
