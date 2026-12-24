import type { SessionRecord } from '../../types';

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
 * Only project IDs are stored in localStorage.
 * Never store chat text, session titles, or inbox card summaries here.
 */
export const PINNED_KEY = 'harness.mobile.projects.pinned.v1';

const SAFE_PROJECT_ID = /^[a-zA-Z0-9._:@/-]{1,128}$/;

/** Same privacy class names used by Home (`web/src/mobile/home/models.ts`). */
const PRIVACY_NAMES: Record<string, string> = {
  local_only: 'Local Only',
  fleet: 'Fleet only',
  self_hosted: 'Self-hosted only',
  api_ok: 'API allowed',
};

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
      (rec.summary === undefined || rec.summary === null || typeof rec.summary === 'string')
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
  if (typeof privacyClass !== 'string') return 'Unknown';
  return PRIVACY_NAMES[privacyClass] ?? (privacyClass || 'Unknown');
}

export function modelLabel(modelId: string | null | undefined): string {
  const trimmed = typeof modelId === 'string' ? modelId.trim() : '';
  return trimmed ? trimmed : 'unknown';
}

export function openRequestCount(cards: InboxCard[]): number {
  return cards.filter((card) => card.status === 'open').length;
}

/** What failed, with the name of the thing, then what the gateway said. */
export function namedFailure(what: string, said: string): string {
  if (!said) return `${what}.`;
  return said.startsWith(what) ? said : `${what}. ${said}`;
}

export interface ChatSends {
  /** The chat being created. `left`: its form was closed meanwhile. */
  sending: { title: string; left: boolean } | null;
  /** Failures that no open form took. Kept until dismissed. */
  failed: readonly string[];
}

/**
 * Chat requests and their failures, kept outside the screen: closing a form or
 * leaving the screen does not stop a request, send it again or lose its end.
 */
export function chatSends() {
  let now: ChatSends = { sending: null, failed: [] };
  const listeners = new Set<() => void>();
  const set = (next: ChatSends) => {
    now = next;
    for (const listener of listeners) listener();
  };
  const keep = (message: string) => set({ ...now, failed: [...now.failed, message] });
  return {
    get: () => now,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    keep,
    dismiss(index: number) {
      set({ ...now, failed: now.failed.filter((_, i) => i !== index) });
    },
    /** The form of the running request was closed. */
    leave() {
      if (now.sending) set({ ...now, sending: { ...now.sending, left: true } });
    },
    /**
     * Sends, unless a request is running. `form` gives the form that asked, if
     * it is still open; else the failure is kept. True after a success.
     */
    async send(
      title: string,
      create: () => Promise<unknown>,
      form: () => ((message: string) => void) | null,
      failure: (e: unknown) => string,
    ): Promise<boolean> {
      if (now.sending) return false;
      set({ ...now, sending: { title, left: false } });
      try {
        await create();
        set({ ...now, sending: null });
        return true;
      } catch (e) {
        set({ ...now, sending: null });
        const show = form();
        if (show) show(failure(e));
        else keep(failure(e));
        return false;
      }
    },
  };
}
