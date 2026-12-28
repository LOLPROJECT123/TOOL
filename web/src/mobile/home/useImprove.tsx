// Improve prompt (#71) on the phone's Home: asks the local "improve" model for
// a clearer version of what is in the message box, shows what changed, and
// changes the box only on Accept. It never sends the message.
import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { readImproved, wordDiff, type Improved } from '../../components/improvePrompt';
import { isStoppedReply, Run, STOP_FAILED, stoppedNote } from '../../stops';
import { Sheet } from '../shell/Sheet';
import { onSignOut, problemText } from '../shell/reach';
import './improve.css';

const CHANGED = 'The text changed, so the suggestion was dropped.';
const ELSEWHERE = 'Another chat is open, so the suggestion was dropped.';
const WHERE = 'You can choose it in the full layout, under Settings.';
const READY = 'A clearer version is ready.';
/** As for Send and Stop: a tap meant for the button before must not land. */
const HOLD_MS = 500;

/** What the hook needs of `useChat`. */
interface Draft {
  prompt: string;
  events: { event_type: string }[];
  /** The open chat's messages are on their way, or could not be read. */
  linesReading?: boolean;
  linesUnread?: string | null;
  draftMark: () => unknown;
  sameDraft: (mark: never) => boolean;
  changePrompt: (value: string) => void;
}

interface Asked {
  text: string;
  mark: unknown;
  /** Recent chat was asked for. */
  context: boolean;
}

interface Options {
  chat: Draft;
  chatId: string | null;
  active: boolean;
  /** The message box: where focus goes when the sheet is done with. */
  box?: RefObject<HTMLTextAreaElement | null>;
}

export function useImprove({ chat, chatId, active, box }: Options) {
  const [open, setOpen] = useState(false);
  const [includeContext, setIncludeContext] = useState(false);
  const [busy, setBusy] = useState(false);
  const [stopping, setStopping] = useState(false);
  /** A Stop got no answer, while the request still runs. */
  const [unstopped, setUnstopped] = useState(false);
  const [suggestion, setSuggestion] = useState<(Improved & { asked: Asked }) | null>(null);
  /**
   * How the last request ended: the chat it belongs to, the text in the box
   * then, and whether it goes at the next edit.
   */
  const [note, setNote] = useState<{ said: string; mark: unknown; about: string; brief: boolean } | null>(null);
  /** Accept or Reject was pressed as soon as it appeared. */
  const [early, setEarly] = useState(false);
  /** The request a Stop would end. */
  const running = useRef<Run | null>(null);
  /** When Accept and Reject last came into view. */
  const arrived = useRef(-HOLD_MS);
  /** Where the focus goes once the sheet has closed. */
  const refocus = useRef<'box' | 'line' | null>(null);
  /** The button on the line above the box, when it has one. */
  const lineButton = useRef<HTMLButtonElement>(null);
  const latest = useRef(chat.prompt);
  useEffect(() => {
    latest.current = chat.prompt;
  });

  const say = (said: string, mark: unknown, brief = false) => setNote({ said, mark, about: latest.current, brief });

  const release = () => {
    running.current = null;
    setBusy(false);
    setStopping(false);
    setUnstopped(false);
  };

  // A sign-out or a new pairing: nothing stays, and nothing late is shown.
  useEffect(() => {
    const end = () => {
      running.current?.finish();
      running.current = null;
    };
    const forget = onSignOut(() => {
      end();
      setBusy(false);
      setStopping(false);
      setUnstopped(false);
      setOpen(false);
      setSuggestion(null);
      setNote(null);
      setIncludeContext(false);
    });
    return () => {
      forget();
      end();
    };
  }, []);

  /** Why a suggestion no longer fits what is on the screen; `null`: it does. */
  const misfit = (asked: Asked) =>
    !chat.sameDraft(asked.mark as never) ? ELSEWHERE : chat.prompt !== asked.text ? CHANGED : null;

  useEffect(() => {
    if (!suggestion) return;
    // After the chat has taken note of which one is open.
    void Promise.resolve().then(() => {
      const why = misfit(suggestion.asked);
      if (!why) return;
      setSuggestion(null);
      // Said in the chat that is open now.
      setNote({ said: why, mark: chat.draftMark(), about: chat.prompt, brief: false });
    });
  });

  // A notice stays in its own chat, and a brief one only until the next edit.
  useEffect(() => {
    if (!note) return;
    void Promise.resolve().then(() => {
      if (!chat.sameDraft(note.mark as never) || (note.brief && chat.prompt !== note.about)) {
        setNote((now) => (now === note ? null : now));
      }
    });
  });

  const shown = Boolean(open && active && suggestion);
  useEffect(() => {
    if (shown) arrived.current = performance.now();
  }, [shown, suggestion]);

  useEffect(() => {
    if (!early) return;
    const timer = window.setTimeout(() => setEarly(false), HOLD_MS);
    return () => window.clearTimeout(timer);
  }, [early]);

  useEffect(() => {
    const to = refocus.current;
    if (open || !to) return;
    refocus.current = null;
    // Only Accept goes to the box: elsewhere no keyboard should come up.
    (to === 'box' ? box : lineButton)?.current?.focus();
  }, [open, box]);

  const show = () => {
    setEarly(false);
    setOpen(true);
  };
  const close = (to: 'box' | 'line' = 'line') => {
    refocus.current = to;
    setEarly(false);
    setOpen(false);
  };

  const improve = async (context: boolean) => {
    if (running.current || !chat.prompt.trim()) return;
    const run = new Run();
    running.current = run;
    setBusy(true);
    setNote(null);
    setSuggestion(null);
    setEarly(false);
    const asked: Asked = { text: chat.prompt, mark: chat.draftMark(), context };
    try {
      const res = await fetch('/api/prompt/improve', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...run.headers() },
        body: JSON.stringify({ text: asked.text, include_context: context, session_id: context ? chatId : null }),
      });
      const body = await res.json().catch(() => null);
      // Already stopped or forgotten: nothing that comes now is shown.
      if (run.over) return;
      if (isStoppedReply(res.status, body)) say(stoppedNote(false), asked.mark);
      else if (!res.ok) {
        const said = problemText(res.status, body, 'Improve prompt failed');
        // 409: no model is chosen for this, or the one chosen is not on this computer.
        say(res.status === 409 ? `${said} ${WHERE}` : said, asked.mark);
      } else {
        const read = readImproved(body);
        if (!read) say('Improve prompt got an answer it could not read.', asked.mark);
        else if (read === 'unchanged') say('No changes suggested.', asked.mark, true);
        else setSuggestion({ ...read, asked });
      }
    } catch {
      if (!run.over) say('The connection was lost. Improve prompt got no answer.', asked.mark);
    } finally {
      run.finish();
      if (running.current === run) release();
    }
  };

  const stop = async () => {
    const run = running.current;
    if (!run) return;
    setUnstopped(false);
    const result = await run.stop(() => setStopping(true));
    if (result === null || running.current !== run) return;
    if (result === 'stopped') {
      release();
      say(stoppedNote(false), chat.draftMark());
      return;
    }
    setStopping(false);
    if (result === 'failed') setUnstopped(true);
  };

  /** Ends the suggestion by one of its buttons, unless that only just appeared. */
  const answer = (accept: boolean) => {
    if (!suggestion) return;
    if (performance.now() - arrived.current < HOLD_MS) {
      setEarly(true);
      return;
    }
    setEarly(false);
    setSuggestion(null);
    const why = accept ? misfit(suggestion.asked) : null;
    if (why) {
      setNote({ said: why, mark: chat.draftMark(), about: chat.prompt, brief: false });
      return;
    }
    if (accept) chat.changePrompt(suggestion.improved);
    close(accept ? 'box' : 'line');
  };

  const said = note?.said ?? null;
  const progress = unstopped ? STOP_FAILED : null;
  // Beside a notice, once the text is no longer the one it was said for.
  const offer = !busy && !suggestion && (!note || chat.prompt !== note.about) && Boolean(chat.prompt.trim());
  const line = (
    <div className="m-improve">
      <span role="status">{busy ? (progress ?? 'Still improving your text.') : suggestion ? READY : said}</span>
      {(busy || suggestion) && (
        <button ref={lineButton} type="button" className="m-text-button" onClick={show}>
          Show
        </button>
      )}
      {!busy && !suggestion && said && (
        <button type="button" className="m-text-button" aria-label="Close this Improve prompt notice" onClick={() => setNote(null)}>
          Close
        </button>
      )}
      {offer && (
        <button ref={lineButton} type="button" className="m-text-button m-improve-offer" onClick={show}>
          Improve prompt
        </button>
      )}
    </div>
  );

  const pieces = useMemo(
    () => (suggestion ? wordDiff(suggestion.asked.text, suggestion.improved) : []),
    [suggestion],
  );

  const sheetBody = () => {
    // Only what the gateway would take as recent chat.
    const none = chat.linesReading
      ? 'still reading this chat'
      : chat.linesUnread
        ? 'this chat’s messages could not be read'
        : chatId && chat.events.some((e) => e.event_type === 'message')
          ? null
          : 'no messages to use yet';
    const hasChat = !none;
    return (
      <div className="m-scroll">
        {/* One line that stays, so what arrives in it is announced. */}
        <p className={suggestion ? 'm-hidden' : undefined} role="status">
          {suggestion ? READY : busy ? (progress ?? 'Improving…') : said}
        </p>
        {suggestion ? (
          <>
            <p className="m-note">
              Suggestion from {suggestion.model ? `${suggestion.model}, ` : 'a model '}on this computer
              {suggestion.contextUsed ? ', using recent chat' : ''}. Mentions, commands, code, links and files were kept
              exactly.
              {suggestion.asked.context && !suggestion.contextUsed && ' Recent chat was asked for, but none was used.'}
            </p>
            <div className="m-improve-diff">
              {pieces.map((p, i) =>
                p.kind === 'same' ? (
                  <span key={i}>{p.text}</span>
                ) : p.kind === 'add' ? (
                  <ins key={i}>
                    <span className="m-hidden"> added: </span>
                    {p.text}
                    <span className="m-hidden">, end of addition </span>
                  </ins>
                ) : (
                  <del key={i}>
                    <span className="m-hidden"> removed: </span>
                    {p.text}
                    <span className="m-hidden">, end of removal </span>
                  </del>
                ),
              )}
            </div>
            <p className="m-note" role="status">
              {early && 'That button had just appeared, so the press did nothing.'}
            </p>
            <div className="m-improve-actions">
              <button type="button" className="m-pill" onClick={() => answer(false)}>
                Reject
              </button>
              <button type="button" className="m-pill m-strong" onClick={() => answer(true)}>
                Accept
              </button>
            </div>
          </>
        ) : (
          <>
            <p className="m-note">A model on this computer suggests a clearer version. Nothing is sent to your chat.</p>
            <label className="m-improve-context">
              <input
                type="checkbox"
                checked={hasChat && includeContext}
                disabled={busy || !hasChat}
                onChange={(e) => setIncludeContext(e.target.checked)}
              />
              {none ? `Use recent chat (${none})` : 'Use recent chat'}
            </label>
            <div className="m-improve-actions">
              {busy ? (
                <button
                  key="stop"
                  type="button"
                  className="m-pill"
                  disabled={stopping}
                  // The second tap of a double tap on the button before lands here.
                  onClick={(e) => {
                    if (e.detail < 2) void stop();
                  }}
                >
                  {stopping ? 'Stopping…' : 'Stop improving'}
                </button>
              ) : (
                <button
                  key="ask"
                  type="button"
                  className="m-pill m-strong"
                  disabled={!chat.prompt.trim()}
                  onClick={() => void improve(hasChat && includeContext)}
                >
                  Suggest a clearer version
                </button>
              )}
            </div>
          </>
        )}
      </div>
    );
  };

  const sheet = open && active && (
    <Sheet title="Improve prompt" onClose={() => close()}>
      {sheetBody()}
    </Sheet>
  );

  return { line, sheet, show };
}
