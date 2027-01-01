// Dictating into the message box (#46): a microphone button, and the line above
// the box while it records. The text is added to the draft and never sent.
import { useEffect, useRef, useState, type RefObject } from 'react';
import type { MicTools } from '../../components/voiceRecorder';
import { NO_MIC_HERE, chosenModel, useRecorder } from '../voice/useRecorder';
import './dictate.css';

const MIC_PATH = 'M12 3a3 3 0 0 0-3 3v5a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3ZM6 11a6 6 0 0 0 12 0M12 17v4';
const NOT_READY = 'Speech to text isn’t ready: the Voice screen says what to set up.';

/** While a recording waits, the way to the Voice screen would cost it. */
const NOT_READY_WAITING = 'Speech to text isn’t ready. Leaving Home discards the recording.';

/** What there is to say, each but the last ended as a sentence. */
const sentences = (...said: (string | null)[]) => {
  const there = said.filter((s): s is string => Boolean(s));
  return there.map((s, i) => (i === there.length - 1 || /[.!?…]$/.test(s) ? s : `${s}.`)).join(' ') || null;
};

/** What the hook needs of `useChat`. */
interface Draft {
  prompt: string;
  draftMark: () => unknown;
  sameDraft: (mark: never) => boolean;
  addToDraft: (text: string) => void;
}

interface Options {
  chat: Draft;
  /** Home is the screen shown. */
  active: boolean;
  openVoice: () => void;
  box: RefObject<HTMLTextAreaElement | null>;
  /** Text was just added to the box. */
  onAdded?: () => void;
  /** Stands in for the browser in tests. */
  mic?: MicTools | null;
}

export function useDictation({ chat, active, openVoice, box, onAdded, mic: given }: Options) {
  /** What was said why the button cannot record; the Voice screen says more. */
  const [notice, setNotice] = useState<string | null>(null);
  /** Text recorded in one chat that arrived when another was open. */
  const [offered, setOffered] = useState<string | null>(null);
  const [choose, setChoose] = useState(false);
  const mark = useRef<unknown>(null);
  /** Where the cursor was when text was added; `null` inside: not in the box. */
  const caret = useRef<{ typing: [number, number, number] | null } | null>(null);

  const add = (text: string) => {
    const field = box.current;
    // Text that arrives after Home was left takes no focus.
    caret.current = !active
      ? null
      : {
          typing:
            field && document.activeElement === field
              ? [field.selectionStart, field.selectionEnd, field.value.length]
              : null,
        };
    chat.addToDraft(text);
    onAdded?.();
  };
  const recorder = useRecorder({
    mic: given,
    rereads: false,
    onText: (written) => {
      if (!written) return;
      if (chat.sameDraft(mark.current as never)) add(written);
      else setOffered((old) => (old ? `${old}\n${written}` : written));
    },
    onForget: () => {
      setOffered(null);
      setNotice(null);
      setChoose(false);
    },
  });
  const { phase, seconds, problem, models, model, setPicked, discard } = recorder;

  // Read on leaving Home only: a write that fails later stays, to be tried again.
  const phaseNow = useRef(phase);
  useEffect(() => {
    phaseNow.current = phase;
  }, [phase]);

  useEffect(() => {
    if (active) return;
    void Promise.resolve().then(() => {
      // A recording already sent to be written down goes on: its text belongs in
      // the draft. The microphone and a recording not sent are let go.
      if (phaseNow.current !== 'writing') discard();
      setNotice(null);
      setChoose(false);
    });
  }, [active, discard]);

  useEffect(() => {
    const field = box.current;
    const added = caret.current;
    if (!added || !field) return;
    caret.current = null;
    const end = field.value.length;
    if (added.typing) {
      // Where they were; only a cursor at the very end follows the new text.
      const [from, to, length] = added.typing;
      if (from === length) field.setSelectionRange(end, end);
      else field.setSelectionRange(from, to);
      return;
    }
    // Another field, a button or an open sheet keeps the focus.
    const elsewhere = document.activeElement && document.activeElement !== document.body;
    if (elsewhere || document.querySelector('dialog[open]')) return;
    field.focus();
    field.setSelectionRange(end, end);
  }, [chat.prompt, box]);

  const press = async () => {
    setNotice(null);
    setChoose(false);
    if (!recorder.mic) {
      setNotice(globalThis.isSecureContext ? 'This browser cannot record.' : NO_MIC_HERE);
      return;
    }
    mark.current = chat.draftMark();
    const found = await recorder.check();
    if (!found) return;
    if (!found.ready) {
      setNotice(NOT_READY);
      return;
    }
    const name = chosenModel(found.models, recorder.picked);
    if (name) await recorder.record(name);
    else setChoose(true);
  };

  const waiting = phase === 'held' || phase === 'unsent';
  const unready = waiting && recorder.setup?.ready === false ? NOT_READY_WAITING : null;
  const said = notice ?? recorder.setupError ?? unready;
  const rereading = waiting && !recorder.setup && !recorder.setupError;
  const picking = models.length > 1 && (choose || waiting);

  const bar = (
    <div className="m-dictate">
      {phase === 'recording' && (
        <span role="timer">
          Recording… {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}
        </span>
      )}
      <span role="status">
        {(phase === 'checking' || rereading) && 'Checking speech to text…'}
        {phase === 'asking' && 'Waiting for the microphone…'}
        {phase === 'writing' && 'Writing it down…'}
        {choose && phase === 'idle' && 'Choose a speech model, then press the microphone again.'}
      </span>
      {picking && (
        <select aria-label="Speech model" value={model} onChange={(e) => setPicked(e.target.value)}>
          <option value="">Choose a model</option>
          {models.map((name) => (
            <option key={name} value={name}>
              {name}
            </option>
          ))}
        </select>
      )}
      {phase === 'recording' && (
        <button type="button" className="m-pill m-strong" aria-label="Stop recording" onClick={recorder.stop}>
          Stop
        </button>
      )}
      {waiting && (
        <button type="button" className="m-pill m-strong" disabled={!model} onClick={recorder.sendKept}>
          {phase === 'held' ? 'Write it down' : 'Try again'}
        </button>
      )}
      {waiting && (recorder.setupError || unready) && (
        <button type="button" className="m-text-button" onClick={() => void recorder.readSetup()}>
          Check again
        </button>
      )}
      {phase !== 'idle' && (
        <button type="button" className="m-pill" onClick={discard}>
          Discard
        </button>
      )}
      <span role="alert">{sentences(said, problem)}</span>
      {/* Leaving Home discards a waiting recording. */}
      {said && !waiting && (
        <button type="button" className="m-text-button" onClick={openVoice}>
          Open Voice
        </button>
      )}
      {offered !== null && (
        <div className="m-dictate-offer">
          <span role="status">Written down for another chat:</span>
          <q>{offered}</q>
          <button
            type="button"
            className="m-pill"
            onClick={() => {
              setOffered(null);
              add(offered);
            }}
          >
            Add it here
          </button>
          <button type="button" className="m-text-button" onClick={() => setOffered(null)}>
            Discard text
          </button>
        </div>
      )}
    </div>
  );

  const button = (
    <button
      type="button"
      className="m-icon m-mic"
      aria-label="Dictate"
      disabled={phase !== 'idle'}
      // Keeps the keyboard up, so the button does not move under the finger.
      onMouseDown={(e) => e.preventDefault()}
      onClick={() => void press()}
    >
      <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <path d={MIC_PATH} />
      </svg>
    </button>
  );

  return { bar, button };
}
