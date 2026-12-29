// An agent copy's changes and applying them to the project (#31, #33). Kept
// outside the component, so that a page opened again has what was read, what is
// on its way and how it ended.

import { onSignOut, problemText } from '../mobile/shell/reach';

export interface FileLine {
  path: string;
  change: 'new' | 'changed' | 'removed' | 'unknown change';
  marks: string[];
}

export interface Because {
  path: string;
  why: string;
}

/** The gateway's answer about a copy. `null`: it did not say, or not readably. */
export interface Changes {
  files: FileLine[] | null;
  refused: Because[] | null;
  leftOut: string[] | null;
  diff: string | null;
  canApply: boolean | null;
  hash: string | null;
}

export interface CopyState {
  busy: '' | 'reading' | 'applying';
  changes: Changes | null;
  /** For the status region. */
  said: string;
  /** Files the project holds now, after an apply. */
  written: FileLine[] | null;
  notWritten: { title: string; list: Because[] } | null;
}

export const NOTHING: CopyState = { busy: '', changes: null, said: '', written: null, notWritten: null };

export const HALFWAY =
  'Check your project. Applying again passes over files that already hold the copy’s content and writes the rest. A file left partly written or changed is then refused, and the answer names the commit the copy started from: restore that file with git, or delete it if it is new, then apply again.';
export const LOST = `Could not confirm that the changes were applied. ${HALFWAY}`;
export const UNREAD = 'The copy’s changes could not be read.';

/** Characters that can hide or reorder text, written out. */
export const visible = (text: string) =>
  text.replace(
    // As the gateway counts them: private use and U+FFF9 to U+FFFB too.
    /(?![\n\t])[\p{Cc}\p{Co}\p{Bidi_Control}\p{Default_Ignorable_Code_Point}\u2028\u2029\uFFF9-\uFFFB\u{F0000}-\u{10FFFF}]/gu,
    (c) => `\\u{${(c.codePointAt(0) ?? 0).toString(16).toUpperCase()}}`,
  );

// A changed line keeps a CRLF end as a written-out mark; other lines need none.
const visibleDiff = (diff: string) =>
  visible(
    diff
      .split('\n')
      .map((line) => (line.startsWith('+') || line.startsWith('-') ? line : line.replace(/\r$/, '')))
      .join('\n'),
  );

type Fields = Record<string, unknown>;
const fields = (value: unknown): Fields | null =>
  typeof value === 'object' && value !== null && !Array.isArray(value) ? (value as Fields) : null;
const text = (value: unknown) => (typeof value === 'string' && value ? visible(value) : 'unknown');
const listOf = <T>(value: unknown, one: (item: unknown) => T): T[] | null => (Array.isArray(value) ? value.map(one) : null);

function fileLine(value: unknown): FileLine {
  const f = fields(value);
  const kind = f?.change;
  const marks: string[] = [];
  if (f?.hidden_characters === true) marks.push('holds characters that hide or reorder text');
  else if (f?.hidden_characters !== false) marks.push('hidden characters: unknown');
  if (f?.only_line_ends === true) marks.push('only the line ends differ');
  else if (f?.only_line_ends !== false) marks.push('line ends: unknown');
  return {
    path: text(f?.path),
    change: kind === 'added' ? 'new' : kind === 'changed' ? 'changed' : kind === 'deleted' ? 'removed' : 'unknown change',
    marks,
  };
}

const because = (key: 'reason' | 'state') => (value: unknown): Because => {
  const f = fields(value);
  return { path: text(f?.path), why: text(f?.[key]) };
};

function changesOf(body: Fields): Changes {
  return {
    files: listOf(body.files, fileLine),
    refused: listOf(body.refused, because('reason')),
    leftOut: listOf(body.left_out, text),
    diff: typeof body.diff === 'string' ? visibleDiff(body.diff) : null,
    canApply: typeof body.can_apply === 'boolean' ? body.can_apply : null,
    hash: typeof body.hash === 'string' && body.hash ? body.hash : null,
  };
}

/** Only what was shown whole can be applied. */
export const applicable = (c: Changes | null): c is Changes & { hash: string } =>
  !!c && c.canApply === true && !!c.hash && !!c.files?.length && c.refused?.length === 0 && c.diff !== null;

let copies: Readonly<Record<string, CopyState>> = {};
// Goes up on sign-out: an answer to an older request is dropped.
let era = 0;
const listeners = new Set<() => void>();

const set = (task: string, next: Partial<CopyState>) => {
  copies = { ...copies, [task]: { ...(copies[task] ?? NOTHING), ...next } };
  listeners.forEach((told) => told());
};

export const forgetCopies = () => {
  era += 1;
  copies = {};
  listeners.forEach((told) => told());
};
// What was read belonged to the owner who was signed in.
onSignOut(forgetCopies);

export const allCopies = () => copies;
export const watchCopies = (told: () => void) => {
  listeners.add(told);
  return () => void listeners.delete(told);
};

const route = (task: string, what: 'changes' | 'apply') => `/api/worktrees/agents/${encodeURIComponent(task)}/${what}`;

async function answer(url: string, init?: RequestInit): Promise<{ status: number; ok: boolean; body: Fields | null }> {
  try {
    const res = await fetch(url, init);
    return { status: res.status, ok: res.ok, body: fields(await res.json().catch(() => null)) };
  } catch {
    return { status: 0, ok: false, body: null };
  }
}

/** Reads the copy's changes. `before`: what stays said in front of the outcome. */
async function fetchChanges(task: string, before: string) {
  const mine = era;
  const { status, ok, body } = await answer(route(task, 'changes'));
  if (mine !== era) return;
  const said = (more: string) => [before, more].filter(Boolean).join(' ');
  if (ok && body) {
    const changes = changesOf(body);
    const count = changes.files
      ? `${changes.files.length} changed ${changes.files.length === 1 ? 'file' : 'files'} read.`
      : 'The list of changed files is unknown.';
    const no = changes.refused?.length ? `${changes.refused.length} cannot be applied.` : '';
    set(task, { busy: '', changes, said: said([count, no].filter(Boolean).join(' ')) });
  } else {
    const why = status === 0 || ok ? UNREAD : problemText(status, body, UNREAD);
    set(task, { busy: '', changes: null, said: said(why) });
  }
}

export async function readChanges(task: string) {
  if (copies[task]?.busy) return;
  set(task, { busy: 'reading', changes: null, said: 'Reading the copy’s changes…', written: null, notWritten: null });
  await fetchChanges(task, '');
}

/** `confirmed`: the hash of the changes the owner said yes to. */
export async function applyChanges(task: string, confirmed: string) {
  const shown = copies[task];
  if (!shown || shown.busy || !applicable(shown.changes) || shown.changes.hash !== confirmed) return;
  const mine = era;
  set(task, { busy: 'applying', said: 'Applying…', written: null, notWritten: null });
  const { status, ok, body } = await answer(route(task, 'apply'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ hash: confirmed }),
  });
  if (mine !== era) return;
  const error = typeof body?.error === 'string' && body.error ? body.error : '';
  if (ok && body) {
    const written = listOf(body.applied, fileLine)?.map((f) => ({ ...f, marks: [] })) ?? null;
    const note = typeof body.note === 'string' ? body.note : '';
    const said = written ? note || 'The changes were applied.' : 'The changes were applied, but which files were written is unknown.';
    set(task, { busy: '', changes: null, said, written });
  } else if ([400, 401, 403, 404, 409].includes(status) && (error || status === 401 || status === 403)) {
    // Refused: nothing was written.
    const list = listOf(body?.refused, because('reason'));
    const newer = fields(body?.changes);
    set(task, {
      busy: '',
      changes: newer ? changesOf(newer) : null,
      said: problemText(status, body, 'Nothing was applied.'),
      notWritten: list && { title: 'Not applied', list },
    });
  } else if (status === 500 && Array.isArray(body?.not_put_back)) {
    const list = body.not_put_back.map(because('state'));
    set(task, {
      busy: '',
      changes: null,
      said: [error || 'Writing failed.', list.length ? HALFWAY : ''].filter(Boolean).join(' '),
      notWritten: list.length ? { title: 'Not put back as it was', list } : null,
    });
  } else {
    const said = error ? `${LOST} TOOL said: ${error}` : LOST;
    // Still busy: a fresh read follows.
    set(task, { busy: 'reading', changes: null, said });
    await fetchChanges(task, said);
  }
}
