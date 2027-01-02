// The one note suggestion that is running or ran last (#35). Kept outside the
// component, so that a panel opened again has its Stop and its result.

import { onSignOut } from '../mobile/shell/reach';
import { isStoppedReply, Run, STOP_FAILED, stoppedNote } from '../stops';

interface Suggested {
  proposed: number;
  /** Of those proposed, how many change or remove a note in use. */
  changes?: number;
  /** Stored, but only to be rejected. */
  blocked: number;
  left_out: number;
  not_saved: number;
  /** Why saving ended early. */
  stopped: string | null;
  messages_read: number;
  older_left_out: boolean;
  long_cut: boolean;
  cut_off: boolean;
  model: string;
}

const isSuggested = (body: unknown): body is Suggested => {
  const b = body as Partial<Suggested> | null;
  return (
    typeof b?.proposed === 'number' &&
    typeof b.blocked === 'number' &&
    typeof b.left_out === 'number' &&
    typeof b.not_saved === 'number' &&
    (b.stopped === null || typeof b.stopped === 'string') &&
    typeof b.messages_read === 'number' &&
    typeof b.older_left_out === 'boolean' &&
    typeof b.long_cut === 'boolean' &&
    typeof b.cut_off === 'boolean' &&
    typeof b.model === 'string'
  );
};

export const LOST = 'Could not confirm that notes were suggested. Look at the waiting list before asking again.';
export const WHERE_SET = 'on the Metrics, Usage & Pricing page, under "Utility models, prices and model suggestion"';
const LEFT_OUT_WHY =
  'repeats, too long, more than five, something like a secret, unreadable characters, a change that could not be matched to one note or was turned down before, or new text from a chat with a stricter privacy setting than the note';

const count = (n: number, what: string) => `${n} ${what}${n === 1 ? '' : 's'}`;

function suggestedWords(s: Suggested): string {
  const found = s.proposed === 0 ? 'No new notes were proposed.' : `${count(s.proposed, 'note')} proposed. Nothing is used until you approve it.`;
  return [
    found,
    !!s.changes && `${s.changes} of these would change or remove a note in use.`,
    s.blocked > 0 && `${s.blocked} read like instructions to the AI: stored as blocked, and can only be rejected.`,
    s.left_out > 0 ? `${s.left_out} left out (${LEFT_OUT_WHY}).` : '0 left out.',
    s.not_saved > 0 && `${s.not_saved} not saved.`,
    s.stopped,
    `${count(s.messages_read, 'message')} read by ${s.model || 'a model'} on this computer.`,
    s.older_left_out && 'Only the newest part of the chat was read.',
    s.long_cut && 'Long messages were cut.',
    s.cut_off && 'The model’s answer was cut off at the length limit.',
  ]
    .filter(Boolean)
    .join(' ');
}

interface State {
  busy: boolean;
  stopping: boolean;
  /** The chat the run and its result are about. */
  chat: { id: string; title: string } | null;
  notice: string;
  /** Goes up when a run ends: the waiting list is read again. */
  ended: number;
}

const IDLE: State = { busy: false, stopping: false, chat: null, notice: '', ended: 0 };
let state = IDLE;
// The request a Stop would end.
let running: Run | null = null;
const listeners = new Set<() => void>();

const set = (next: Partial<State>) => {
  state = { ...state, ...next };
  listeners.forEach((told) => told());
};
const end = (notice: string) => {
  running = null;
  set({ busy: false, stopping: false, notice, ended: state.ended + 1 });
};

// The chat and the result belonged to the owner who was signed in.
onSignOut(() => {
  // Over: an answer that still comes is dropped.
  running?.finish();
  running = null;
  set({ ...IDLE, ended: state.ended });
});

export const suggestion = () => state;
export const watchSuggestion = (told: () => void) => {
  listeners.add(told);
  return () => void listeners.delete(told);
};
/** Takes the last result away. */
export const clearResult = () => set({ notice: '' });
/** For tests: as on a page just loaded. */
export const forgetSuggestion = () => {
  running = null;
  state = IDLE;
};

export async function suggest(chat: { id: string; title: string }) {
  if (running) return;
  const run = new Run();
  running = run;
  set({ busy: true, chat, notice: '' });
  let notice = LOST;
  try {
    const res = await fetch('/api/memory/curated/suggest', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...run.headers() },
      body: JSON.stringify({ session_id: chat.id }),
    });
    const body = await res.json().catch(() => null);
    if (isStoppedReply(res.status, body)) notice = stoppedNote(false);
    else if (res.ok) notice = isSuggested(body) ? suggestedWords(body) : LOST;
    else if (typeof body?.error === 'string') notice = body.error.replace('in Settings > Utility models', WHERE_SET);
  } catch {
    // The answer was lost.
  }
  // A run that was stopped has ended already: nothing that comes now is shown.
  if (run.over) return;
  run.finish();
  if (running === run) end(notice);
}

export async function stopSuggestion() {
  const run = running;
  if (!run) return;
  set({ notice: '' });
  const result = await run.stop(() => set({ stopping: true }));
  if (result === null || running !== run) return;
  if (result === 'stopped') end(stoppedNote(false));
  else set({ stopping: false, notice: result === 'failed' ? STOP_FAILED : '' });
}
