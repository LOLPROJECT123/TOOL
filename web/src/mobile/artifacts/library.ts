// Documents in TOOL: what has been read, what is typed and not yet saved, and
// the changes on their way. It lives as long as the page, so leaving the screen
// loses none of it. Memory only: nothing here is written to the browser.

import {
  answerLost,
  GatewayProblem,
  getJson,
  namedProblem,
  onSignOut,
  postJson,
  problemText,
  shortName,
  SIGNED_OUT,
} from '../shell/reach.ts';
import { clearComposerDraft, getComposerDraft, isComposerDraftDirty, setComposerDraft } from './artifacts.ts';
import type { ArtifactKind, ComposerDraft, NewDocument } from './artifacts.ts';

const URL_ALL = '/api/artifacts';
const urlOf = (id: string) => `${URL_ALL}/${encodeURIComponent(id)}`;

export interface DocInfo {
  id: string;
  kind: ArtifactKind;
  title: string;
  version: number;
  created_at: string;
  created_by: string;
  updated_at: string;
  updated_by: string;
}

export interface VersionInfo {
  version: number;
  note: string;
  made_at: string;
  made_by: string;
}

/** A document as it was last read, with the newest text. */
export interface Opened {
  doc: DocInfo;
  content: string;
  versions: VersionInfo[];
}

/** Words typed and not saved. `base` is the version they were typed over. */
export interface Draft {
  text: string;
  note: string;
  base: number;
}

export interface Said {
  text: string;
  failed: boolean;
}

export interface Library {
  list: DocInfo[] | null;
  listProblem: string;
  listReading: boolean;
  opened: Readonly<Record<string, Opened>>;
  openProblem: Readonly<Record<string, string>>;
  drafts: Readonly<Record<string, Draft>>;
  /** By document: what is on its way. */
  busy: Readonly<Record<string, string>>;
  said: Readonly<Record<string, Said>>;
  /** Old versions that were opened, by `id/version`. */
  old: Readonly<Record<string, { text?: string; problem?: string }>>;
  creating: boolean;
  createSaid: Said | null;
  /** Unsaved words are set aside until the owner's list can be read again. */
  held: boolean;
  /** Earlier words for a new document that are not in the form. */
  keptForms: readonly ComposerDraft[];
  /** The create that was asked about, as it would be sent. */
  createAsk: string | null;
  /** The creates not confirmed as saved, for the owner to see and forget. */
  unsure: readonly { key: string; title: string }[];
}

const EMPTY: Library = {
  list: null,
  listProblem: '',
  listReading: false,
  opened: {},
  openProblem: {},
  drafts: {},
  busy: {},
  said: {},
  old: {},
  creating: false,
  createSaid: null,
  held: false,
  keptForms: [],
  createAsk: null,
  unsure: [],
};

/**
 * Creates not confirmed to the person, by exactly what was sent, with what was
 * listed before. Only `createDocument` and the person's "Forget" add and remove:
 * a sign-out, a new pairing and another create leave them.
 */
const sentCreates = new Map<string, { title: string; before: Set<string> | null }>();
const MOST_UNCONFIRMED = 20;
const UNSURE = '“Not confirmed as saved”';
const TOO_MANY = `Not sent: ${MOST_UNCONFIRMED} earlier documents are not confirmed as saved. Forget one you have checked in the list ${UNSURE}, then create again.`;
// Set on sign-out: the next owner read says that one is still unconfirmed.
let mention = false;
// The create on its way, which is not unconfirmed yet.
let running: string | null = null;
// Their titles are typed words: not shown from a sign-out to the next owner read.
let hidden = false;
const unsureNow = () =>
  hidden ? [] : [...sentCreates].filter(([key]) => key !== running).map(([key, { title }]) => ({ key, title }));
const notConfirmed = (title: string) => `Could not confirm that “${shortName(title)}” was saved. Check Yours before you try again.`;

let now: Library = EMPTY;
// Unsaved words from before a sign-out. Nothing shows them until the list,
// which only the owner may read, has been read again.
let aside: { drafts: Record<string, Draft>; composers: ComposerDraft[] } = { drafts: {}, composers: [] };
const holding = () => Object.keys(aside.drafts).length > 0 || aside.composers.length > 0;
// Saves whose answer was lost: what was sent over which version.
const unconfirmed = new Map<string, { over: number; sent: { content: string; held?: Draft }[] }>();
// Raised on sign-out, so that an answer to something older is not kept.
let era = 0;
let listRead = 0;
const docReads = new Map<string, number>();
const listeners = new Set<() => void>();

const set = (patch: Partial<Library>) => {
  now = { ...now, ...patch, unsure: unsureNow() };
  for (const listener of listeners) listener();
};
const without = <V>(all: Readonly<Record<string, V>>, key: string): Record<string, V> => {
  const rest = { ...all };
  delete rest[key];
  return rest;
};

export const library = () => now;
export const watchLibrary = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};

// Also on a new pairing, which signs out first.
onSignOut(() => {
  era += 1;
  // What was read from TOOL goes. Typed words are kept, out of sight.
  const composer = getComposerDraft();
  const { composers } = aside;
  const fresh = composer && isComposerDraftDirty(composer) && !composers.some((c) => JSON.stringify(c) === JSON.stringify(composer));
  aside = { drafts: { ...aside.drafts, ...now.drafts }, composers: fresh ? [composer, ...composers] : composers };
  mention = true;
  hidden = true;
  clearComposerDraft();
  unconfirmed.clear();
  // What is on its way stays busy, so that it is not sent twice.
  const busy = Object.fromEntries(Object.keys(now.busy).map((id) => [id, '']));
  set({ ...EMPTY, busy, creating: now.creating, listProblem: SIGNED_OUT, held: holding() });
});

/** The owner read the list: the words set aside are theirs to see again. */
function bringBack() {
  hidden = false;
  const waiting = mention ? unsureNow().at(-1) : undefined;
  // Once: a later read has nothing to say about a sign-out before this one.
  mention = false;
  const drafts = { ...aside.drafts, ...now.drafts };
  const composers = [...aside.composers];
  // A form filled meanwhile is not overwritten: the newest goes into an empty one.
  if (composers.length && !isComposerDraftDirty(getComposerDraft())) setComposerDraft(composers.shift()!);
  aside = { drafts: {}, composers };
  set({
    drafts,
    held: holding(),
    keptForms: composers,
    ...(waiting && { createSaid: { text: `${notConfirmed(waiting.title)} It is in the list ${UNSURE}.`, failed: true } }),
  });
}

/** The person has looked: this create is no longer held back. */
export function forgetCreate(key: string) {
  sentCreates.delete(key);
  set(now.createAsk === key ? { createAsk: null, createSaid: null } : {});
}

/** Changes one of the earlier words for a new document with those in the form. */
export function swapKeptForm(at = 0) {
  const earlier = aside.composers[at];
  if (!earlier || now.creating) return;
  const current = getComposerDraft();
  const composers = [...aside.composers];
  composers.splice(at, 1, ...(current && isComposerDraftDirty(current) ? [current] : []));
  aside.composers = composers;
  setComposerDraft(earlier);
  set({ held: holding(), keptForms: composers });
}

export function discardKeptForm(at = 0) {
  aside.composers = aside.composers.filter((_, i) => i !== at);
  set({ held: holding(), keptForms: aside.composers });
}

/** Empties the store of every unsaved word and unconfirmed create: for tests. */
export function forgetUnsaved() {
  aside = { drafts: {}, composers: [] };
  sentCreates.clear();
  mention = false;
  hidden = false;
  clearComposerDraft();
  set({ drafts: {}, held: false, keptForms: [], createSaid: null, createAsk: null });
}

export const hasUnsavedWork = () =>
  Object.keys(now.drafts).length > 0 || isComposerDraftDirty(getComposerDraft()) || holding();

// Once for the page, so that leaving the Artifacts screen still warns.
globalThis.window?.addEventListener?.('beforeunload', (e: Event) => {
  if (hasUnsavedWork()) e.preventDefault();
});

export const savedBy = (by: string) => (by === 'owner' || by.startsWith('owner:') ? 'You' : by);

const text = (v: unknown) => typeof v === 'string';

const isDoc = (v: unknown): v is DocInfo => {
  const d = v as Record<string, unknown> | null;
  return (
    !!d &&
    [d.id, d.title, d.created_at, d.created_by, d.updated_at, d.updated_by].every(text) &&
    (d.kind === 'doc' || d.kind === 'deck' || d.kind === 'note') &&
    typeof d.version === 'number'
  );
};

const isVersion = (v: unknown): v is VersionInfo => {
  const i = v as Record<string, unknown> | null;
  return !!i && typeof i.version === 'number' && [i.note, i.made_at, i.made_by].every(text);
};

const LIST_FAILED = 'Could not read your documents';

async function fetchList(): Promise<DocInfo[]> {
  const raw = await getJson<{ documents?: unknown }>(URL_ALL, LIST_FAILED, { cache: 'no-store' });
  const list = raw.documents;
  if (!Array.isArray(list) || !list.every(isDoc)) throw new GatewayProblem(200, `${LIST_FAILED}.`);
  return list;
}

export async function readList(): Promise<void> {
  const mine = ++listRead;
  const since = era;
  set({ listReading: true });
  let next: Partial<Library>;
  try {
    next = { list: await fetchList(), listProblem: '' };
  } catch (e) {
    next = { list: null, listProblem: namedProblem(e, LIST_FAILED) };
  }
  if (mine !== listRead || since !== era) return;
  set({ ...next, listReading: false });
  if (next.list) bringBack();
}

/** A draft that says what TOOL already has is no draft. */
function reconcile(id: string, opened: Opened) {
  const draft = now.drafts[id];
  if (!draft || draft.text !== opened.content) return;
  const newest = opened.versions.find((v) => v.version === opened.doc.version);
  const note = draft.note.trim();
  if (note && !(opened.doc.version > draft.base && newest?.note === note)) return;
  const said = now.said[id];
  set({
    drafts: without(now.drafts, id),
    ...(said?.failed && {
      said: { ...now.said, [id]: { text: `TOOL has your words as version ${opened.doc.version}.`, failed: false } },
    }),
  });
}

/**
 * The version after a save whose answer was lost holds `text`. When that is
 * what was sent, the save arrived: the words are settled as if it had answered.
 */
function arrived(id: string, version: number, content: string): boolean {
  const found = unconfirmed.get(id)?.sent.find((s) => s.content === content);
  unconfirmed.delete(id);
  if (!found) return false;
  const draft = now.drafts[id];
  const theirs = found.held?.text === content;
  let drafts = now.drafts;
  let message = theirs ? `TOOL has your words as version ${version}.` : `TOOL has it as version ${version}.`;
  if (draft && draft.text === found.held?.text && draft.note === found.held.note) drafts = without(drafts, id);
  else if (draft && draft.text !== content && theirs) {
    drafts = { ...drafts, [id]: { ...draft, base: version } };
    message = `Your earlier save arrived as version ${version}. What you typed since is not saved yet.`;
  }
  set({ drafts, said: { ...now.said, [id]: { text: message, failed: false } } });
  return true;
}

async function settle(id: string, opened: Opened) {
  const waiting = unconfirmed.get(id);
  const next = waiting && waiting.over + 1;
  if (next !== undefined && opened.doc.version >= next) {
    const text = opened.doc.version === next ? opened.content : await readVersion(id, next);
    if (text !== null && arrived(id, next, text)) return;
  }
  reconcile(id, opened);
}

/** Reads of this document that are on their way are of no more use. */
const outdate = (id: string) => docReads.set(id, (docReads.get(id) ?? 0) + 1);

export async function readDocument(id: string): Promise<void> {
  const mine = (docReads.get(id) ?? 0) + 1;
  docReads.set(id, mine);
  const since = era;
  const current = () => mine === docReads.get(id) && since === era;
  const failed = 'Could not read this document';
  set({ openProblem: without(now.openProblem, id) });
  try {
    const raw = await getJson<{ document?: unknown; content?: unknown; versions?: unknown }>(urlOf(id), failed, {
      cache: 'no-store',
    });
    const { document: doc, content, versions } = raw;
    if (!isDoc(doc) || doc.id !== id || typeof content !== 'string' || !Array.isArray(versions) || !versions.every(isVersion)) {
      throw new GatewayProblem(200, `${failed}.`);
    }
    if (!current()) return;
    const opened = { doc, content, versions };
    set({ opened: { ...now.opened, [id]: opened } });
    await settle(id, opened);
  } catch (e) {
    if (current()) set({ openProblem: { ...now.openProblem, [id]: namedProblem(e, failed) } });
  }
}

/** The text of an old version, fetched the first time it is asked for. */
export async function readVersion(id: string, version: number): Promise<string | null> {
  const key = `${id}/${version}`;
  const held = now.old[key]?.text;
  if (held !== undefined) return held;
  const since = era;
  const failed = `Could not read version ${version}`;
  set({ old: without(now.old, key) });
  try {
    const raw = await getJson<{ version?: { version?: unknown; content?: unknown } }>(`${urlOf(id)}/versions/${version}`, failed);
    const found = raw.version;
    if (found?.version !== version || typeof found.content !== 'string') throw new GatewayProblem(200, `${failed}.`);
    if (since !== era) return null;
    set({ old: { ...now.old, [key]: { text: found.content } } });
    return found.content;
  } catch (e) {
    if (since === era) set({ old: { ...now.old, [key]: { problem: namedProblem(e, failed) } } });
    return null;
  }
}

export function typed(id: string, words: string, note: string) {
  const opened = now.opened[id];
  if (!opened) return;
  if (words === opened.content && !note.trim()) return dropDraft(id);
  const base = now.drafts[id]?.base ?? opened.doc.version;
  set({ drafts: { ...now.drafts, [id]: { text: words, note, base } } });
}

export const dropDraft = (id: string) => set({ drafts: without(now.drafts, id), said: without(now.said, id) });

const notSaved = (message: string) => (message.startsWith('Not saved') ? message : `Not saved. ${message}`);

/**
 * Sends a new version, unless a change of this document is on its way. `over`
 * is the version the text was made from; TOOL refuses it when that is not the
 * newest.
 */
export async function saveVersion(
  id: string,
  content: string,
  note: string,
  over: number,
  // The words as they were at the press.
  held: Draft | undefined = now.drafts[id],
): Promise<void> {
  const opened = now.opened[id];
  if (!opened || now.busy[id] !== undefined) return;
  const since = era;
  const name = `“${shortName(opened.doc.title)}”`;
  set({ busy: { ...now.busy, [id]: 'Saving…' }, said: without(now.said, id) });
  try {
    const raw = await getJson<{ document?: unknown }>(
      `${urlOf(id)}/versions`,
      'The gateway refused',
      postJson({ base_version: over, content, note }),
    );
    const doc = raw.document;
    if (!isDoc(doc) || doc.id !== id || doc.version !== over + 1) throw new GatewayProblem(201, '');
    if (since !== era) return set({ busy: without(now.busy, id) });
    const made = { version: doc.version, note, made_at: doc.updated_at, made_by: doc.updated_by };
    const draft = now.drafts[id];
    let drafts = now.drafts;
    if (draft && draft.text === held?.text && draft.note === held.note) drafts = without(drafts, id);
    // Typed on while it was on its way: that is over the text just saved.
    else if (draft && draft.text !== content && held?.text === content) {
      drafts = { ...drafts, [id]: { ...draft, base: doc.version } };
    }
    outdate(id);
    unconfirmed.delete(id);
    set({
      busy: without(now.busy, id),
      drafts,
      opened: { ...now.opened, [id]: { doc, content, versions: [...opened.versions, made] } },
      said: { ...now.said, [id]: { text: `Saved as version ${doc.version}.`, failed: false } },
      list: now.list?.map((d) => (d.id === id ? doc : d)) ?? null,
    });
    void readList();
  } catch (e) {
    if (since !== era) return set({ busy: without(now.busy, id) });
    const status = e instanceof GatewayProblem ? e.status : null;
    if (answerLost(status)) {
      const before = unconfirmed.get(id);
      const sent = before?.over === over ? before.sent : [];
      unconfirmed.set(id, { over, sent: [...sent, { content, held }] });
    }
    const message = answerLost(status)
      ? `Could not confirm that ${name} was saved.${now.drafts[id] ? ' Your words are kept.' : ''}`
      : status === 409
        ? 'Not saved: a newer version was saved meanwhile. Your words are kept.'
        : notSaved((e as Error).message);
    set({ busy: without(now.busy, id), said: { ...now.said, [id]: { text: message, failed: true } } });
    void readDocument(id);
    void readList();
  }
}

/** Saves an old version's text as a new one, over the version on screen at the press. */
export async function restoreVersion(id: string, version: number): Promise<void> {
  const opened = now.opened[id];
  if (!opened || now.busy[id] !== undefined) return;
  const since = era;
  const held = now.drafts[id];
  set({ busy: { ...now.busy, [id]: 'Restoring…' } });
  const content = await readVersion(id, version);
  set({ busy: without(now.busy, id) });
  if (content === null || since !== era) return;
  // The same text would only be a second version of it.
  if (content === opened.content) {
    const text = 'That is already the text of the newest version. Nothing new was saved.';
    return set({ drafts: without(now.drafts, id), said: { ...now.said, [id]: { text, failed: false } } });
  }
  await saveVersion(id, content, `Restored from v${version}`, opened.doc.version, held);
}

/**
 * Deletes a document and its versions, as it was when `version` was the newest.
 * True when it is gone.
 */
export async function removeDocument(id: string, title: string, version: number): Promise<boolean> {
  if (now.busy[id] !== undefined) return false;
  const since = era;
  const name = `“${shortName(title)}”`;
  set({ busy: { ...now.busy, [id]: 'Deleting…' }, said: without(now.said, id) });
  let status: number | null = null;
  let body: unknown = null;
  try {
    const res = await fetch(`${urlOf(id)}?base_version=${version}`, { method: 'DELETE' });
    status = res.status;
    if (status !== 204) body = await res.json().catch(() => null);
  } catch {
    /* No answer. */
  }
  if (since !== era) {
    set({ busy: without(now.busy, id) });
    return false;
  }
  // Not found: it was deleted before.
  const gone = status === 204 || status === 404;
  const message = gone
    ? `Deleted ${name}.`
    : answerLost(status)
      ? `Could not confirm that ${name} was deleted.`
      : status === 409
        ? `Not deleted: ${name} has a newer version. It is shown here now; decide again.`
        : `${name} was not deleted. ${problemText(status as number, body, 'The gateway refused')}`;
  if (gone) {
    outdate(id);
    unconfirmed.delete(id);
  }
  set({
    busy: without(now.busy, id),
    said: { ...now.said, [id]: { text: message, failed: !gone } },
    ...(gone && {
      drafts: without(now.drafts, id),
      opened: without(now.opened, id),
      list: now.list?.filter((d) => d.id !== id) ?? null,
    }),
  });
  void readList();
  if (status === 409) void readDocument(id);
  return gone;
}

export const dismiss = (id: string) => set({ said: without(now.said, id) });
export const dismissCreate = () => set({ createSaid: null, createAsk: null });

/**
 * The document in `list`, not there `before`, that holds what was sent. `null`:
 * there is none. `undefined`: not known.
 */
async function newWith(list: DocInfo[] | null, before: Set<string> | null, sent: NewDocument) {
  if (!list || !before) return undefined;
  try {
    for (const doc of list) {
      if (before.has(doc.id) || doc.kind !== sent.kind || doc.title !== sent.title) continue;
      // The first version: others may have been saved since.
      const url = `${urlOf(doc.id)}/versions/1`;
      const raw = await getJson<{ version?: { content?: unknown } }>(url, 'Could not read this document', { cache: 'no-store' });
      if (raw.version?.content === sent.content) return doc;
    }
    return null;
  } catch {
    return undefined;
  }
}

/**
 * Makes a document, unless one is being made. Every create comes through here.
 * The form's words are cleared only when TOOL confirmed it. While a create of
 * exactly this text is not confirmed, the list is read for it and then the
 * person is asked; `anotherOne` is their answer.
 */
export async function createDocument(sent: NewDocument, form: ComposerDraft, anotherOne = false): Promise<DocInfo | null> {
  if (now.creating) return null;
  const since = era;
  const name = `“${shortName(sent.title)}”`;
  const key = JSON.stringify(sent);
  const asked = anotherOne && now.createAsk === key;
  set({ creating: true, createSaid: null, createAsk: null });
  const stop = (message?: string) => {
    running = null;
    set({ creating: false, ...(message && { createSaid: { text: message, failed: true } }) });
    return null;
  };
  const done = (doc: DocInfo) => {
    sentCreates.delete(key);
    running = null;
    // Unless the form was filled anew meanwhile.
    const held = getComposerDraft();
    if (held && JSON.stringify(held) === JSON.stringify(form)) clearComposerDraft();
    const made = { version: 1, note: sent.note, made_at: doc.created_at, made_by: doc.created_by };
    set({
      creating: false,
      createSaid: null,
      // A later version is read when the document is opened.
      ...(doc.version === 1 && { opened: { ...now.opened, [doc.id]: { doc, content: sent.content, versions: [made] } } }),
      list: now.list ? [doc, ...now.list.filter((d) => d.id !== doc.id)] : null,
    });
    void readList();
    return doc;
  };

  if (!sentCreates.has(key) && sentCreates.size >= MOST_UNCONFIRMED) return stop(TOO_MANY);
  const list = await fetchList().catch(() => null);
  if (since !== era) return stop();
  const earlier = sentCreates.get(key);
  if (earlier && !asked) {
    const found = await newWith(list, earlier.before, sent);
    if (since !== era) return stop();
    if (found) {
      set({ said: { ...now.said, [found.id]: { text: `${name} was already saved. Nothing was sent.`, failed: false } } });
      return done(found);
    }
    set({ createAsk: key });
    const seen = found === null ? `TOOL does not list ${name}, but an earlier send of it is not confirmed.` : `Could not check whether ${name} was saved before.`;
    return stop(`${seen} Check Yours.`);
  }
  const before = list && new Set(list.map((d) => d.id));
  // Before it goes out: whatever happens next, the next create of it looks first.
  running = key;
  sentCreates.set(key, { title: sent.title, before });
  // Signed out on the way: the person has not been told, so it stays unconfirmed.
  const tooLate = () => stop(now.list ? notConfirmed(sent.title) : undefined);

  try {
    const raw = await getJson<{ document?: unknown }>(URL_ALL, 'The gateway refused', postJson(sent));
    const doc = raw.document;
    if (!isDoc(doc)) throw new GatewayProblem(201, '');
    return since !== era ? tooLate() : done(doc);
  } catch (e) {
    // A refusal: nothing was stored.
    if (!answerLost(e instanceof GatewayProblem ? e.status : null)) {
      // An earlier send of the same words is still not confirmed.
      if (earlier) sentCreates.set(key, earlier);
      else sentCreates.delete(key);
      return since !== era ? stop() : stop(notSaved((e as Error).message));
    }
    if (since !== era) return tooLate();
    const after = await fetchList().catch(() => null);
    const found = await newWith(after, before, sent);
    if (since !== era) return tooLate();
    if (found) return done(found);
    void readList();
    return stop(found === null ? `TOOL does not list ${name}. Your words are kept. You can try again.` : notConfirmed(sent.title));
  }
}
