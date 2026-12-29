// Reading and saving, and the changes that outlive the panel: closing it does
// not stop a save, start it again or hide how it ended.

import {
  GatewayProblem,
  UNREACHABLE,
  answerLost,
  changeBoard,
  getJson,
  messageOf,
  onSignOut,
  postJson,
  problemText,
} from '../../mobile/shell/reach.ts';
import { limitEndsPause, parseSetting, parseStatus, turn } from './logic.ts';
import type { Setting, Status } from './logic.ts';

/** The key for the setting for all chats; no chat has an empty id. */
export const ALL_CHATS = '';

const path = (sid: string) =>
  sid === ALL_CHATS ? '/api/autocompact' : `/api/sessions/${encodeURIComponent(sid)}/autocompact`;

async function read<T>(url: string, parse: (data: unknown) => T): Promise<T> {
  const data = await getJson<unknown>(url, 'Could not read the compaction settings.');
  try {
    return parse(data);
  } catch (e) {
    throw new GatewayProblem(200, (e as Error).message);
  }
}

/** `model` is where the next message goes, when known, with its address as a send gives it. */
export function readStatus(sid: string, model?: { provider: string; model_id: string; endpoint?: string }): Promise<Status> {
  const query = model ? new URLSearchParams({ provider: model.provider, model_id: model.model_id }) : null;
  if (model?.endpoint) query!.set('endpoint', model.endpoint);
  return read(`${path(sid)}${query ? `?${query}` : ''}`, parseStatus);
}

/** A save that was sent and may have happened. */
class Lost extends GatewayProblem {}

export const lost = (e: unknown): boolean => e instanceof Lost;

/** The gateway answers a save with no content, so there is no JSON to read. */
export async function writeSetting(sid: string, setting: Setting): Promise<void> {
  let res: Response;
  try {
    res = await fetch(path(sid), postJson(setting, 'PUT'));
  } catch {
    throw new Lost(0, UNREACHABLE);
  }
  if (res.ok) return;
  const data = await res.json().catch(() => null);
  const problem = new GatewayProblem(res.status, problemText(res.status, data, 'Could not save the setting.'));
  throw answerLost(res.status) ? new Lost(problem.status, problem.message) : problem;
}

// Every change reads the row again and changes one field, so that it cannot
// undo what was saved since the panel was drawn.

export async function changeAll(edit: (row: Setting) => Setting): Promise<void> {
  const row = await read(path(ALL_CHATS), parseSetting);
  await writeSetting(ALL_CHATS, edit(row));
}

/** `shown` is what the panel showed when the owner asked. */
export async function changeChat(
  sid: string,
  shown: Pick<Status, 'paused' | 'own'>,
  edit: (row: Setting) => Setting,
): Promise<void> {
  const now = await readStatus(sid);
  const unseen = (now.paused && !shown.paused) || (limitEndsPause(now) && !limitEndsPause(shown));
  if (unseen) throw new Error('Messages were put back in the meantime, so nothing was changed.');
  await writeSetting(sid, edit(now.own));
}

/** A failure that says everything itself. */
class Told extends Error {
  /** Of the answer behind it. */
  status?: number;
}

/** Ends a pause, and leaves a chat that had no choice of its own without one. */
export async function goOn(sid: string, name: string): Promise<void> {
  const now = await readStatus(sid);
  if (!now.paused) return;
  if (!now.enabled) throw new Error('It was turned off in the meantime, so nothing was changed.');
  await writeSetting(sid, turn(now.own, true));
  if (now.own.enabled !== null) return;
  try {
    await writeSetting(sid, turn(now.own, null));
  } catch (e) {
    const told = new Told(
      `Shortening goes on for ${name}, but that chat may now have its own choice "On": choose "As in all chats" again. ${messageOf(e, '')}`,
    );
    told.status = (e as GatewayProblem).status;
    throw told;
  }
}

/**
 * How a failure begins: refused or not sent, and no answer to what was sent.
 * A failure is kept under `chat#action`; a success of the action takes it away.
 */
export interface FailureWords {
  action: 'choice' | 'limit' | 'goOn';
  failed: string;
  lost: string;
}

/** The open panel of a chat. */
export interface Viewer {
  failed: (text: string) => void;
  /** Read the chat again: a save has ended. */
  again: () => Promise<unknown> | void;
}

export function createStore() {
  const viewers = new Map<string, Viewer>();
  /** The one open panel, also for saves of the setting for all chats. */
  let open: Viewer | null = null;
  const viewerOf = (sid: string) => (sid === ALL_CHATS ? open : (viewers.get(sid) ?? null));
  const board = changeBoard();
  /** Limits typed and not saved, by chat. */
  const drafts = new Map<string, string>();
  onSignOut(() => drafts.clear());
  /** Told of each save the panel sends. */
  const savers = new Set<(sid: string) => void>();
  return {
    drafts,
    onSave(told: (sid: string) => void) {
      savers.add(told);
      return () => void savers.delete(told);
    },
    snapshot: board.get,
    subscribe: board.subscribe,
    /** Registers the panel showing this chat. Returns how to leave. */
    view(sid: string, viewer: Viewer) {
      viewers.set(sid, viewer);
      open = viewer;
      return () => {
        if (open === viewer) {
          open = null;
          board.leave(ALL_CHATS);
        }
        if (viewers.get(sid) !== viewer) return;
        viewers.delete(sid);
        board.leave(sid);
      };
    },
    /** A change made elsewhere on this page: an open panel reads again. */
    changed: (sid: string) => void viewers.get(sid)?.again(),
    /** `alert` until this failure has been said once. */
    role: board.role,
    /** The page's notices go out of sight. */
    pageLeft: () => board.seen(),
    /** `key` as the failure is listed: `chat#action`. */
    dismiss: (key: string) => board.dismiss(key),
    /**
     * One save at a time per chat, busy until the chat has been read again, so
     * that nothing is chosen from what it showed before.
     */
    async save(sid: string, words: FailureWords, change: () => Promise<void>): Promise<boolean> {
      // What a new attempt says arrives as new, on top: the old notice goes.
      if (!board.get().running[sid]) board.dismiss(`${sid}#${words.action}`);
      return board.run(
        sid,
        { running: 'Saving…', failed: '', action: words.action },
        async () => {
          savers.forEach((told) => told(sid));
          try {
            await change();
          } catch (e) {
            const said = e instanceof Error ? e.message : '';
            const text = e instanceof Told ? said : `${e instanceof Lost ? words.lost : words.failed}. ${said}`;
            // The board shows the message of a gateway problem as it is. A 401
            // stays one: the board keeps that failure over the sign-out.
            const status = (e as { status?: number } | null)?.status;
            throw new GatewayProblem(status === 401 ? 401 : 200, text);
          } finally {
            // Also after a failure: a lost answer may hide a save that happened.
            await viewerOf(sid)?.again();
          }
        },
        () => viewerOf(sid)?.failed ?? null,
      );
    },
  };
}

export const store = createStore();
