import type { SessionRecord } from '../../types';
import { levelName } from '../../components/privacyLevel.ts';
import { GatewayProblem, UNREACHABLE, answerLost, changeBoard, getJson, onSignOut, postJson, shortName } from '../shell/reach.ts';

export type ProjectFilter = 'all' | 'waiting' | 'pinned';

export interface InboxCard {
  id: string;
  session_id: string;
  bucket: 'needs_you' | 'working' | 'unread';
  kind: 'approval' | 'question' | 'secret_request';
  title: string;
  summary: string;
  provider?: string | null;
  status: string;
  created_at: string;
  /** Binds an answer to the card as it was shown. */
  payload_hash?: string;
  /** Agent whose token created the card; absent when not known. */
  asked_by_name?: string | null;
}

export interface InboxSnapshot {
  counts: {
    needs_you: number;
    working: number;
    unread: number;
  };
  needs_you: InboxCard[];
  working: InboxCard[];
  unread: InboxCard[];
}

export interface ProjectItem {
  id: string;
  name: string;
  sessions: SessionRecord[];
  threadCount: number;
  lastActive: string;
  /** `null` when `/api/inbox` could not be read (never silently `0`). */
  waitingCount: number | null;
  waitingCards: InboxCard[];
  waitingBySessionId: Record<string, InboxCard[]>;
  pinned: boolean;
}

export interface AggregatedProjects {
  projects: ProjectItem[];
  /** Open `needs_you` cards whose `session_id` is not in the listed chats. */
  orphanWaitingCards: InboxCard[];
  /** Total open `needs_you` cards across projects and unlisted chats, or `null` when inbox was unread. */
  waitingTotal: number | null;
}

export interface PinnedStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/**
 * The list this browser kept before TOOL kept pins; `pins.ts` carries it over.
 * It holds project IDs only.
 */
export const PINNED_KEY = 'harness.mobile.projects.pinned.v1';

const SAFE_PROJECT_ID = /^[a-zA-Z0-9._:@/-]{1,128}$/;


function browserStorage(): PinnedStorage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}

export function loadPinnedIds(storage: PinnedStorage | null = browserStorage()): { ids: string[]; storageOk: boolean } {
  if (!storage) return { ids: [], storageOk: false };
  try {
    const raw = storage.getItem(PINNED_KEY);
    if (!raw) return { ids: [], storageOk: true };
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return { ids: [], storageOk: true };
    const ids = [...new Set(parsed.filter((v): v is string => typeof v === 'string' && SAFE_PROJECT_ID.test(v)))];
    return { ids, storageOk: true };
  } catch {
    return { ids: [], storageOk: false };
  }
}

export function savePinnedIds(ids: string[], storage: PinnedStorage | null = browserStorage()): boolean {
  if (!storage) return false;
  try {
    const clean = [...new Set(ids.filter((v) => SAFE_PROJECT_ID.test(v)))];
    storage.setItem(PINNED_KEY, JSON.stringify(clean));
    return true;
  } catch {
    return false;
  }
}

export function togglePinnedId(ids: string[], projectId: string): string[] {
  return ids.includes(projectId) ? ids.filter((id) => id !== projectId) : [...ids, projectId];
}

export function projectNameFromId(workspaceId: string): string {
  const trimmed = workspaceId.trim();
  if (!trimmed || trimmed === 'default') return 'Default workspace';
  return trimmed;
}

/** Validate `/api/sessions` payload so malformed responses are never shown as empty lists or `0`. */
export function parseSessionsResponse(data: unknown): SessionRecord[] | null {
  if (!Array.isArray(data)) return null;
  const ok = data.every((item) => {
    if (!item || typeof item !== 'object') return false;
    const rec = item as Partial<SessionRecord>;
    return typeof rec.id === 'string' && rec.id.length > 0;
  });
  return ok ? (data as SessionRecord[]) : null;
}

/** Validate `/api/inbox` `needs_you` array so malformed cards never crash rendering. */
export function parseInboxNeedsYou(raw: unknown): InboxCard[] | null {
  if (!Array.isArray(raw)) return null;
  const ok = raw.every((item) => {
    if (!item || typeof item !== 'object' || Array.isArray(item)) return false;
    const rec = item as Record<string, unknown>;
    return (
      typeof rec.id === 'string' &&
      typeof rec.session_id === 'string' &&
      typeof rec.title === 'string' &&
      typeof rec.status === 'string' &&
      typeof rec.kind === 'string' &&
      (rec.summary === undefined || rec.summary === null || typeof rec.summary === 'string') &&
      (rec.asked_by_name === undefined || rec.asked_by_name === null || typeof rec.asked_by_name === 'string')
    );
  });
  return ok ? (raw as InboxCard[]) : null;
}

function isoTime(value: string): number {
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? ms : 0;
}

/**
 * Group sessions into projects by `workspace_id`, aggregating ALL open `needs_you`
 * inbox cards honestly — including requests whose session isn't in the listed chats.
 */
export function aggregateProjects(
  sessions: SessionRecord[],
  needsYouCards: InboxCard[] | null,
  pinnedIds: string[],
): AggregatedProjects {
  const pinnedSet = new Set(pinnedIds);
  const grouped = new Map<string, SessionRecord[]>();
  const knownSessionIds = new Set<string>();

  for (const session of sessions) {
    knownSessionIds.add(session.id);
    const key = typeof session.workspace_id === 'string' ? session.workspace_id.trim() || 'default' : 'default';
    const list = grouped.get(key);
    if (list) list.push(session);
    else grouped.set(key, [session]);
  }

  const openBySession = new Map<string, InboxCard[]>();
  const orphanWaitingCards: InboxCard[] = [];
  let waitingTotal: number | null = null;

  if (needsYouCards !== null) {
    waitingTotal = 0;
    for (const card of needsYouCards) {
      if (card.status !== 'open') continue;
      waitingTotal += 1;
      if (!knownSessionIds.has(card.session_id)) {
        orphanWaitingCards.push(card);
        continue;
      }
      const list = openBySession.get(card.session_id);
      if (list) list.push(card);
      else openBySession.set(card.session_id, [card]);
    }
  }

  const projects: ProjectItem[] = [];
  for (const [id, list] of grouped.entries()) {
    const sortedSessions = [...list].sort((a, b) => isoTime(b.updated_at || b.created_at) - isoTime(a.updated_at || a.created_at));
    const latest = sortedSessions[0];
    const lastActive = latest?.updated_at || latest?.created_at || '';

    const waitingCards: InboxCard[] = [];
    const waitingBySessionId: Record<string, InboxCard[]> = {};
    if (needsYouCards !== null) {
      for (const s of sortedSessions) {
        const cards = openBySession.get(s.id);
        if (cards && cards.length > 0) {
          waitingBySessionId[s.id] = cards;
          waitingCards.push(...cards);
        }
      }
    }

    projects.push({
      id,
      name: projectNameFromId(id),
      sessions: sortedSessions,
      threadCount: sortedSessions.length,
      lastActive,
      waitingCount: needsYouCards === null ? null : waitingCards.length,
      waitingCards,
      waitingBySessionId,
      pinned: pinnedSet.has(id),
    });
  }

  projects.sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    const wa = a.waitingCount ?? 0;
    const wb = b.waitingCount ?? 0;
    if (wa > 0 !== wb > 0) return wa > 0 ? -1 : 1;
    if (wa !== wb) return wb - wa;
    return isoTime(b.lastActive) - isoTime(a.lastActive);
  });

  return { projects, orphanWaitingCards, waitingTotal };
}

export function buildProjects(
  sessions: SessionRecord[],
  needsYouCards: InboxCard[] | null,
  pinnedIds: string[],
): ProjectItem[] {
  return aggregateProjects(sessions, needsYouCards, pinnedIds).projects;
}

export function filterProjects(projects: ProjectItem[], filter: ProjectFilter): ProjectItem[] {
  if (filter === 'pinned') return projects.filter((p) => p.pinned);
  if (filter === 'waiting') return projects.filter((p) => (p.waitingCount ?? 0) > 0);
  return projects;
}

export function formatRelativeTime(iso: string, nowMs = Date.now()): string {
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return 'Unknown time';
  const diffSec = Math.max(0, Math.floor((nowMs - ms) / 1000));
  if (diffSec < 60) return 'Just now';
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  if (diffDay < 30) return `${diffDay}d ago`;
  return new Date(ms).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

export function formatCheckedTime(date: Date): string {
  const hh = String(date.getHours()).padStart(2, '0');
  const mm = String(date.getMinutes()).padStart(2, '0');
  return `Checked ${hh}:${mm}`;
}

export function cardKindLabel(kind: InboxCard['kind']): string {
  if (kind === 'approval') return 'Approval';
  if (kind === 'secret_request') return 'Key needed';
  return 'Question';
}

export function privacyLabel(privacyClass: string): string {
  return typeof privacyClass === 'string' && privacyClass ? levelName(privacyClass) : 'Unknown';
}

export function modelLabel(modelId: string | null | undefined): string {
  const trimmed = typeof modelId === 'string' ? modelId.trim() : '';
  return trimmed ? trimmed : 'unknown';
}

export function openRequestCount(cards: InboxCard[]): number {
  return cards.filter((card) => card.status === 'open').length;
}

export const MAY_NOT_ANSWER =
  'This device may not answer questions. Answer them on the computer running TOOL.';

/** Only an open question takes words. A key request never does. */
export function canAnswer(card: InboxCard): boolean {
  return (
    card.kind === 'question' &&
    card.status === 'open' &&
    typeof card.payload_hash === 'string' &&
    card.payload_hash !== ''
  );
}

export interface AnswerState {
  /** Words typed and not yet saved, by card. In memory only. */
  words: Readonly<Record<string, string>>;
  sending: Readonly<Record<string, true>>;
  saved: string;
  /** The gateway said this device may not answer. */
  refused: boolean;
  /** Cards with a try whose outcome is not known. */
  unsure: Readonly<Record<string, true>>;
  /** Refused after such a try: the words that were sent, until the message is put away. */
  held: Readonly<Record<string, string>>;
}

const NOTHING_ANSWERED: AnswerState = { words: {}, sending: {}, saved: '', refused: false, unsure: {}, held: {} };

/** An answer with no reply for this long is given up: its outcome is not known. */
export const ANSWER_MS = 60000;

const without = <V>(all: Readonly<Record<string, V>>, key: string): Record<string, V> => {
  const rest = { ...all };
  delete rest[key];
  return rest;
};

// Kept apart from the screen, so leaving it does not stop or repeat an answer.
export const answerBoard = changeBoard();
let answering = NOTHING_ANSWERED;
// Raised on sign-out, so that an older answer is not reported to the next owner.
let answerEra = 0;
const answerListeners = new Set<() => void>();
const answerReaders = new Set<() => unknown>();

function setAnswering(next: Partial<AnswerState>) {
  answering = { ...answering, ...next };
  for (const listener of answerListeners) listener();
}

onSignOut(() => {
  answerEra += 1;
  setAnswering({ ...NOTHING_ANSWERED, sending: answering.sending });
});

export const answerState = {
  get: () => answering,
  subscribe: (listener: () => void) => {
    answerListeners.add(listener);
    return () => {
      answerListeners.delete(listener);
    };
  },
};

/** `read` is called after each answer, however it ended. */
export function onAnswerSettled(read: () => unknown): () => void {
  answerReaders.add(read);
  return () => {
    answerReaders.delete(read);
  };
}

export function typeAnswer(cardId: string, words: string) {
  setAnswering({ words: { ...answering.words, [cardId]: words } });
}

/** Throws the typed words away. Those of an answer on its way stay. */
export function discardAnswer(cardId: string) {
  if (answering.sending[cardId]) return;
  setAnswering({ words: without(answering.words, cardId) });
}

/**
 * OK on a message about an answer. `open` is the cards last read, `null` when
 * they could not be: a card is then not known to be gone.
 */
export function acknowledgeAnswer(failureKey: string, open: InboxCard[] | null) {
  const cardId = failureKey.split('#')[0];
  const sent = answering.held[cardId];
  if (sent !== undefined) {
    const gone = open !== null && !open.some((card) => card.id === cardId && card.status === 'open');
    setAnswering({ held: without(answering.held, cardId), unsure: without(answering.unsure, cardId) });
    // Words typed since stay while there is a box to show them in.
    if (gone || (answering.words[cardId] ?? '').trim() === sent) discardAnswer(cardId);
  }
  answerBoard.dismiss(failureKey);
}

/** One request, given up after `ANSWER_MS`. */
async function postAnswer(card: InboxCard, words: string, failed: string): Promise<void> {
  const stop = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const tooLong = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      reject(new GatewayProblem(0, UNREACHABLE));
      stop.abort();
    }, ANSWER_MS);
  });
  try {
    const got = await Promise.race([
      getJson<{ ok?: unknown; card?: { id?: unknown } }>(
        `/api/inbox/cards/${encodeURIComponent(card.id)}/answer`,
        failed,
        { ...postJson({ payload_hash: card.payload_hash, answer: words }), signal: stop.signal },
      ),
      tooLong,
    ]);
    if (got?.ok !== true || got.card?.id !== card.id) throw new GatewayProblem(200, failed);
  } finally {
    clearTimeout(timer);
  }
}

export function clearSavedAnswer() {
  setAnswering({ saved: '' });
}

export function hasUnsentAnswer(cards: InboxCard[]): boolean {
  return cards.some(
    (card) => canAnswer(card) && !answering.sending[card.id] && (answering.words[card.id] ?? '').trim() !== '',
  );
}

/** Sends the words typed for this card, to this card, once. */
export async function sendAnswer(card: InboxCard): Promise<void> {
  const words = (answering.words[card.id] ?? '').trim();
  if (!canAnswer(card) || !words || answering.sending[card.id]) return;
  const era = answerEra;
  setAnswering({ sending: { ...answering.sending, [card.id]: true }, saved: '' });
  const name = shortName(card.title);
  // After a try that may have gone through, a refusal does not say "not saved".
  const tried = answering.unsure[card.id] === true;
  const failed = tried ? `No new answer was taken for “${name}”` : `Could not save your answer to “${name}”`;
  try {
    const done = await answerBoard.run(
      card.id,
      {
        running: `Still sending your answer to “${name}”.`,
        failed,
        action: 'answer',
        unsure: `Could not confirm that your answer to “${name}” was saved. Check whether the question is still waiting before you send it again`,
      },
      async () => {
        try {
          await postAnswer(card, words, failed);
        } catch (e) {
          const status = e instanceof GatewayProblem ? e.status : null;
          if (era !== answerEra) throw e;
          if (status === 403) setAnswering({ refused: true });
          if (answerLost(status)) {
            setAnswering({ unsure: { ...answering.unsure, [card.id]: true } });
          } else if (tried && e instanceof GatewayProblem) {
            setAnswering({ held: { ...answering.held, [card.id]: words } });
            const said = /[.!?]$/.test(e.message) ? e.message : `${e.message}.`;
            throw new GatewayProblem(e.status, `${said} Your earlier answer may have been saved. You wrote: “${words}”`);
          }
          throw e;
        }
      },
    );
    if (done && era === answerEra) {
      setAnswering({
        words: without(answering.words, card.id),
        unsure: without(answering.unsure, card.id),
        saved: `Answer saved for “${name}”.`,
      });
    }
    await Promise.all([...answerReaders].map((read) => read()));
  } finally {
    setAnswering({ sending: without(answering.sending, card.id) });
  }
}

