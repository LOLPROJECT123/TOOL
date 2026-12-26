// "Automatic" for a chat: what the gateway has stored for it, what the owner
// asked for and it has not confirmed yet, and the model it picks for one
// message. No fallback: whatever cannot be read or picked sends nothing.

import { askToUse } from './confirmModel.ts';
import { isPickedModel } from './coreHelpers.ts';
import type { PickedModel } from './ModelPicker';

export type Effort = 'low' | 'medium' | 'high' | 'max' | 'auto';
export interface AutoSetting {
  mode: 'auto' | 'fixed';
  effort: Effort;
}
/** A change the owner asked for. No effort: the stored one stays. */
export interface AutoChange {
  mode: 'auto' | 'fixed';
  effort?: Effort;
}

export const AUTOMATIC_WORDS = 'Automatic: TOOL picks a model for each message.';
export const EFFORT_NOTE = 'Effort changes which model is picked. It never turns on paid models.';
export const PINNED_NOTE = 'This chat has a pinned model, so Automatic is not used. Remove the pin to use Automatic.';
export const SIDE_NOTE = 'Side questions do not use Automatic. TOOL uses a local model unless you choose a paid one.';
export const EFFORTS: readonly [Effort, string][] = [
  ['low', 'Low'],
  ['medium', 'Medium'],
  ['high', 'High'],
  ['max', 'Max'],
];

export const SETTING_UNREAD = 'Could not read whether this chat is set to Automatic.';
export const NOT_SAVED = 'Could not save the Automatic setting for this chat.';
export const NOT_PICKED = 'TOOL could not pick a model.';
const NOTHING = 'Nothing was sent.';
export const NO_LONGER_AUTOMATIC = 'This chat is no longer set to Automatic. Nothing was sent. Check the model and send again.';
/** For a send from a screen that did not show Automatic. */
export const NOW_AUTOMATIC =
  'This chat is set to Automatic, but the screen did not show that when you pressed Send. Nothing was sent. Send again to let TOOL pick a model.';
/** What to name as the model while it is not known whether Automatic is on. The
 *  name comes last, so a narrow screen cuts it and not the rest. */
export const notKnownModel = (label: string) => `not known: Automatic, or else ${label}`;
export const PIN_UNREAD = 'Could not read whether this chat has a pinned model.';
export const PIN_FOUND =
  'This chat has a pinned model, which the screen had not read when you pressed Send. Nothing was sent. Send again to use it.';
export const PIN_REMOVED = "This chat's pin was removed. Nothing was sent. Check the model and send again.";
export const TIGHTENED = 'The privacy level was made stricter after you pressed Send. Nothing was sent. Send it again.';

export const pickedLine = (name: string, reason: string) => `Picked ${name}: ${reason}`;

const EFFORT_WORDS: readonly string[] = ['low', 'medium', 'high', 'max', 'auto'];
const REASON_LIMIT = 600;
const SETTING_MS = 10000;
const PICK_MS = 30000;

const settingOf = (data: unknown): AutoSetting | null => {
  const d = data as { mode?: unknown; effort?: unknown } | null;
  if (!d || (d.mode !== 'auto' && d.mode !== 'fixed')) return null;
  if (typeof d.effort !== 'string' || !EFFORT_WORDS.includes(d.effort)) return null;
  return { mode: d.mode, effort: d.effort as Effort };
};

const saidBy = (data: unknown): string => {
  const said = (data as { error?: unknown } | null)?.error;
  return typeof said === 'string' ? said.trim().slice(0, REASON_LIMIT) : '';
};

/** `work`, or null as soon as `signal` is aborted. The work itself goes on. */
export function until<T>(work: Promise<T>, signal?: AbortSignal): Promise<T | null> {
  if (!signal) return work;
  return new Promise((resolve, reject) => {
    const end = () => resolve(null);
    if (signal.aborted) end();
    signal.addEventListener('abort', end);
    work.then(resolve, reject).finally(() => signal.removeEventListener('abort', end));
  });
}

/** A request that ends after `ms`, or when `outer` is aborted. */
async function ask(send: typeof fetch, url: string, init: RequestInit, ms: number, outer?: AbortSignal) {
  const stop = new AbortController();
  const end = () => stop.abort();
  const timer = setTimeout(end, ms);
  if (outer?.aborted) end();
  outer?.addEventListener('abort', end);
  const whole = async () => {
    const res = await send(url, { ...init, signal: stop.signal });
    return { ok: res.ok, data: (await res.json().catch(() => null)) as unknown };
  };
  try {
    return await until(whole(), stop.signal);
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
    outer?.removeEventListener('abort', end);
  }
}

const json = (method: string, body: unknown): RequestInit => ({
  method,
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

interface Wish extends AutoChange {
  /** Set for a new chat: kept until the gateway has it. */
  keep: boolean;
}

export interface Shown extends AutoSetting {
  /** Why what is stored could not be read or saved. */
  problem: string | null;
  /** Set while what is stored is not known, so `mode` says nothing about it. */
  unknown?: boolean;
  /** Set when it could not be read. Reads it again. */
  unread?: () => void;
}

/**
 * The settings of the chats, each under its own id. `changed` is told whenever
 * what `shown` answers may differ.
 */
export function autoChats(send: typeof fetch, changed: () => void) {
  const known = new Map<string, AutoSetting>();
  const wishes = new Map<string, Wish>();
  const problems = new Map<string, string>();
  /** Chats whose setting could not be read the last time. */
  const lost = new Set<string>();
  const saving = new Map<string, Promise<string | null>>();
  /** Counts the saves, so a read that started before one does not undo it. */
  const saves = new Map<string, number>();
  /** For the chat that does not exist yet. */
  let draft: AutoChange | null = null;

  const failed = (sid: string, why: string | null) => {
    if (why) problems.set(sid, why);
    else problems.delete(sid);
  };

  async function read(sid: string, signal?: AbortSignal): Promise<{ setting: AutoSetting } | { error: string }> {
    const before = saves.get(sid) ?? 0;
    const got = await ask(send, `/api/model-picker/chat?session=${encodeURIComponent(sid)}`, {}, SETTING_MS, signal);
    const setting = got?.ok ? settingOf(got.data) : null;
    // A read that Stop ended says nothing about the chat.
    if ((saves.get(sid) ?? 0) === before && !signal?.aborted) {
      if (setting) known.set(sid, setting);
      else known.delete(sid);
      if (setting) lost.delete(sid);
      else lost.add(sid);
      // A failed read says so. A good one leaves why a waiting choice was not saved.
      if (!setting) failed(sid, [SETTING_UNREAD, saidBy(got?.data)].join(' ').trim());
      else if (!wishes.has(sid)) failed(sid, null);
      changed();
    }
    return setting ? { setting } : { error: [SETTING_UNREAD, saidBy(got?.data), NOTHING].filter(Boolean).join(' ') };
  }

  async function put(sid: string): Promise<string | null> {
    const wish = wishes.get(sid);
    if (!wish) return null;
    const { mode, effort } = wish;
    const got = await ask(send, '/api/model-picker/chat', json('PUT', { session_id: sid, mode, effort }), SETTING_MS);
    const setting = got?.ok ? settingOf(got.data) : null;
    saves.set(sid, (saves.get(sid) ?? 0) + 1);
    const why = setting ? null : [NOT_SAVED, saidBy(got?.data)].join(' ').trim();
    if (setting) {
      known.set(sid, setting);
      lost.delete(sid);
    } else if (!known.has(sid)) lost.add(sid);
    // A newer wish has a save of its own on the way.
    if (wishes.get(sid) === wish && (setting || !wish.keep)) wishes.delete(sid);
    failed(sid, why);
    changed();
    return why;
  }

  /** One save at a time for a chat, so the last choice is the one that stays. */
  function save(sid: string): Promise<string | null> {
    // With nothing left to save, the save before this one is the answer.
    const next = (saving.get(sid) ?? Promise.resolve(null)).then((before) => (wishes.has(sid) ? put(sid) : before));
    saving.set(sid, next);
    void next.then(() => {
      if (saving.get(sid) === next) saving.delete(sid);
    });
    return next;
  }

  return {
    /** What to show for a chat, or for the one not made yet. */
    shown(sid: string | null): Shown {
      if (sid === null) return { mode: draft?.mode ?? 'fixed', effort: draft?.effort ?? 'auto', problem: null };
      const wish = wishes.get(sid);
      const stored = known.get(sid);
      return {
        mode: wish?.mode ?? stored?.mode ?? 'fixed',
        effort: wish?.effort ?? stored?.effort ?? 'auto',
        problem: problems.get(sid) ?? null,
        // A choice on its way says what is wanted all the same.
        ...(!stored && !wish ? { unknown: true } : {}),
        ...(lost.has(sid) && !wish ? { unread: () => void read(sid) } : {}),
      };
    },

    load: (sid: string) => read(sid),

    /** The owner's choice. Returns why it was not saved. */
    choose(sid: string | null, change: AutoChange): Promise<string | null> {
      if (sid === null) {
        draft = change.mode === 'auto' ? { ...draft, ...change } : null;
        changed();
        return Promise.resolve(null);
      }
      const old = wishes.get(sid);
      // A model chosen by hand is kept until the gateway has it: nothing may go
      // by an older Automatic meanwhile.
      wishes.set(sid, { effort: old?.effort, ...change, keep: change.mode === 'fixed' || (old?.keep ?? false) });
      failed(sid, null);
      changed();
      return save(sid);
    },

    /** The chat that was not there has been made: its choice goes with it. */
    bind(sid: string): Promise<string | null> {
      if (!draft) return Promise.resolve(null);
      wishes.set(sid, { ...draft, keep: true });
      draft = null;
      changed();
      return save(sid);
    },

    /** Another chat was opened: what was chosen for a new one is not for it. */
    dropDraft() {
      if (!draft) return;
      draft = null;
      changed();
    },

    /** Whether a choice for the chat not made yet is waiting. */
    drafted: () => draft !== null,

    /**
     * The setting to send with, as the gateway has it now. What the owner asked
     * for is saved first; if that fails, nothing may be sent.
     */
    async forSend(sid: string, signal?: AbortSignal): Promise<{ setting: AutoSetting } | { error: string }> {
      for (;;) {
        if (signal?.aborted) return { error: NOTHING };
        if (wishes.has(sid)) {
          const why = await until(saving.get(sid) ?? save(sid), signal);
          if (why) return { error: `${why} ${NOTHING}` };
          continue;
        }
        const before = saves.get(sid) ?? 0;
        const got = await read(sid, signal);
        // A choice made while it was being read counts, also one already saved.
        if (!wishes.has(sid) && (saves.get(sid) ?? 0) === before) return got;
      }
    },
  };
}

export type AutoChats = ReturnType<typeof autoChats>;

/**
 * The model for one message of a chat set to Automatic, checked as a model
 * picked by hand is. Anything short of a clear answer is an error.
 */
export async function pickAutomatic(
  sid: string,
  level: string,
  prompt: string,
  send: typeof fetch = fetch,
  signal?: AbortSignal,
): Promise<{ picked: PickedModel; line: string } | { error: string }> {
  const no = (why: string) => ({ error: `${why} ${NOTHING}` });
  const body = { session_id: sid, privacy_class: level, prompt };
  const got = await ask(send, '/api/model-picker/resolve', json('POST', body), PICK_MS, signal);
  if (!got?.ok) return no(saidBy(got?.data) || NOT_PICKED);
  const reasons = (got.data as { reasons?: unknown } | null)?.reasons;
  if (!isPickedModel(got.data) || !Array.isArray(reasons) || !reasons.every((r) => typeof r === 'string')) {
    return no(NOT_PICKED);
  }
  const { provider, model_id, hosted, name } = got.data as PickedModel;
  const request = { session_id: sid, privacy_class: level, provider, model_id, hosted };
  const used = await askToUse(request, (url, init) => send(url, { ...init, signal }));
  if (!('picked' in used)) return no(('why' in used && used.why) || NOT_PICKED);
  return { picked: used.picked, line: pickedLine(name, reasons.join(' ').slice(0, REASON_LIMIT)) };
}
