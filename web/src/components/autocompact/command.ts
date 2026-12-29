// `/autocompact`: the setting of the open chat, said in one line or changed
// through the panel's route. A percent is saved as the panel's token limit.

import { changeChat, lost, readStatus, store } from './api.ts';
import { MAX_LIMIT, failureWords, limitEndsPause, turn, withLimit } from './logic.ts';
import type { Saving, Status } from './logic.ts';

/** Shortening never starts later than this share of the window. */
const MOST = 85;

const USAGE = `Use /autocompact, /autocompact on, /autocompact off, or /autocompact and a percent from 1 to ${MOST}. Nothing was changed.`;

/** Where the next message goes, or why that is not known. */
export type NextModel = { provider: string; model_id: string; endpoint?: string } | { unknown: string };

/** As the panel is told it: the pin or the picked model, or what Automatic picked. */
export function nextModel(
  chat: { autoUnknown: boolean; pinUnread: boolean; autoOn: boolean },
  picked: { provider: string; model_id: string; endpoint?: string } | null | undefined,
  selected: { provider: string; model_id: string; endpoint?: string },
): NextModel {
  if (chat.pinUnread) return { unknown: "the chat's pinned model could not be read" };
  if (chat.autoUnknown) return { unknown: 'it could not be read whether this chat is on Automatic' };
  const model = chat.autoOn ? picked : selected;
  if (!model) return { unknown: 'Automatic has not picked a model for this chat yet' };
  return { provider: model.provider, model_id: model.model_id, endpoint: model.endpoint };
}

/** What to tell the owner; `failed` when the command is worth typing again. */
export interface Answer {
  said: string;
  failed: boolean;
}

const failed = (said: string): Answer => ({ said, failed: true });
const number = (n: number) => n.toLocaleString('en-US');
const why = (e: unknown) => (e instanceof Error ? e.message : '');

/** The lower of the two limits, when it is what decides where shortening starts. */
function deciding(s: Status): string {
  const all = s.all.limit_tokens;
  const limits = [s.own.limit_tokens, all].filter((n): n is number => n !== null);
  if (!limits.length || Math.min(...limits) !== s.threshold) return '';
  return s.threshold === all ? ', by the limit for all chats' : ", by this chat's limit";
}

const percent = (s: Status): number | null =>
  s.window.value === null || s.threshold === null ? null : (s.threshold * 100) / s.window.value;

const shownPercent = (at: number) => (at < 1 ? 'less than 1%' : `${Math.round(at)}%`);

export function statusLine(s: Status, model: NextModel): string {
  const whose =
    s.own.enabled !== null ? "this chat's own setting" : s.all.enabled !== null ? 'the setting for all chats' : 'the usual setting';
  const back = 'because you put messages back';
  const head = !s.enabled
    ? `Automatic compaction is off for this chat (${whose})${s.paused ? `, and paused ${back}` : ''}`
    : s.paused
      ? `Automatic compaction is paused for this chat, ${back}`
      : `Automatic compaction is on for this chat (${whose})`;
  if ('unknown' in model) return `${head}; at what percent depends on the model, and ${model.unknown}.`;
  const at = percent(s);
  if (at === null) return `${head}; at what percent is unknown, as the window size of ${model.model_id} is not known.`;
  const starts = s.enabled && !s.paused ? 'it starts' : 'when on, it starts';
  const about = s.window.kind === 'estimated' && at >= 1 ? 'about ' : '';
  return `${head}; ${starts} at ${about}${shownPercent(at)} of the window of ${model.model_id} (${number(s.threshold!)} tokens${deciding(s)}).`;
}

/** Sends one change, then says what the gateway holds, or how the change failed. */
async function change(
  sid: string,
  saving: Saving,
  model: { provider: string; model_id: string } | undefined,
  send: () => Promise<void>,
  done: string,
  after: (held: Status) => string,
): Promise<Answer> {
  const words = failureWords(saving, 'this chat');
  try {
    await send();
  } catch (e) {
    return failed(`${lost(e) ? words.lost : words.failed}. ${why(e)}`);
  } finally {
    // An open panel shows what is held now, also after a lost answer.
    store.changed(sid);
  }
  try {
    return { said: `${done} ${after(await readStatus(sid, model))}`, failed: false };
  } catch (e) {
    return { said: `${done} It could not be read back. ${why(e)}`, failed: false };
  }
}

/** What to tell the owner for `/autocompact <args>` in chat `sid`. */
export async function autoCompactCommand(sid: string, args: string, model: NextModel): Promise<Answer> {
  const word = args.trim().toLowerCase();
  const asked = /^(\d+)\s*%?$/.exec(word);
  const share = asked ? Number(asked[1]) : null;
  const choice = word === 'on' ? true : word === 'off' ? false : null;
  if (word && choice === null && (share === null || share < 1 || share > MOST)) return failed(USAGE);
  const known = 'unknown' in model ? undefined : model;
  if (share !== null && !known) {
    return failed(`A percent cannot be set, as ${(model as { unknown: string }).unknown}. Nothing was changed.`);
  }

  let shown: Status;
  try {
    shown = await readStatus(sid, known);
  } catch (e) {
    const said = why(e).startsWith('Could not read') ? why(e) : `Could not read the compaction settings. ${why(e)}`;
    return failed(`${said}${word ? ' Nothing was changed.' : ''}`);
  }
  if (!word) return { said: statusLine(shown, model), failed: false };

  // The read back is for the same model, so that the percent is its.
  const after = (held: Status) => statusLine(held, model);
  const words = choice !== null ? (choice ? 'turnOn' : 'turnOff') : 'limit';
  if (choice !== null) {
    const send = () => changeChat(sid, shown, (row) => turn(row, choice));
    return change(sid, words, known, send, 'Saved.', after);
  }

  if (shown.window.value === null) {
    return failed(`The window size of ${known!.model_id} is not known, so a percent cannot be set. Nothing was changed.`);
  }
  const tokens = Math.floor((shown.window.value * share!) / 100);
  if (tokens < 1 || tokens > MAX_LIMIT) {
    return failed(`That percent is outside 1 to ${number(MAX_LIMIT)} tokens. Nothing was changed.`);
  }
  const send = () => changeChat(sid, shown, (row) => withLimit(row, tokens));
  const resumed = limitEndsPause(shown) ? ' That also ends the pause, so earlier messages can be tucked away again.' : '';
  return change(sid, words, known, send, `Saved as a limit of ${number(tokens)} tokens for this chat.${resumed}`, (held) => {
    const at = percent(held);
    const latest = at !== null && at < share! - 0.5 ? ` ${shownPercent(at)} is the latest possible here.` : '';
    return `${after(held)}${latest}`;
  });
}
