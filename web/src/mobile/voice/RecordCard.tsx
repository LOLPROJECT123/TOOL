// Record speech and get it as text. The recording goes to the owner's gateway
// only; nothing is sent to a model or a chat.
import { useCallback, useEffect, useState } from 'react';
import { MAX_SECONDS } from '../../components/voiceRecorder';
import type { MicTools } from '../../components/voiceRecorder';
import { NO_MIC_HERE, useRecorder } from './useRecorder';

interface Props {
  /** Changes when the voice settings do, so the set-up is read again. */
  reloadKey: unknown;
  /** Stands in for the browser in tests. */
  mic?: MicTools | null;
}

export default function RecordCard({ reloadKey, mic: given }: Props) {
  const [text, setText] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const recorder = useRecorder({
    mic: given,
    rereads: true,
    onText: (written) => {
      setCopied(null);
      if (written) setText((old) => (old ? `${old}\n${written}` : written));
    },
    onForget: () => {
      setText(null);
      setCopied(null);
    },
  });
  const { mic, setup, setupError, models, model, setPicked, phase, seconds, problem, readSetup } = recorder;

  useEffect(() => {
    if (mic) void Promise.resolve().then(readSetup);
  }, [mic, readSetup, reloadKey]);

  const copy = useCallback(async () => {
    try {
      await navigator.clipboard.writeText(text ?? '');
      setCopied('Copied.');
    } catch {
      setCopied('Could not copy. Select the text and copy it.');
    }
  }, [text]);

  const waiting = phase === 'held' || phase === 'unsent';

  return (
    <section className="m-voice-card" aria-label="Record speech">
      <h2>Record</h2>
      {!mic ? (
        <p className="m-voice-missing" role="status">
          {globalThis.isSecureContext ? 'This browser cannot record.' : NO_MIC_HERE}
        </p>
      ) : (
        <>
          <p className="m-voice-meta">
            Up to {MAX_SECONDS} seconds, written down by Whisper on the computer running TOOL. The sound is not kept.
          </p>
          {setup?.ready === false && (
            <p className="m-voice-missing" role="status">{setup.problem ?? 'Speech to text is not set up.'}</p>
          )}
          {setupError && <p className="m-problem" role="alert">{setupError}</p>}
          {models.length === 1 && <p className="m-voice-meta">Speech model: {models[0]}</p>}
          {models.length > 1 && (phase === 'idle' || waiting) && (
            <div className="m-voice-field">
              <label htmlFor="m-voice-record-model">Speech model</label>
              <select
                id="m-voice-record-model"
                className="m-voice-select"
                value={model}
                onChange={(e) => setPicked(e.target.value)}
              >
                <option value="">Choose a model</option>
                {models.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </div>
          )}
          {phase === 'recording' && (
            <p role="timer">
              Recording… {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}
            </p>
          )}
          {phase === 'asking' && <p role="status">Waiting for the microphone…</p>}
          {phase === 'writing' && <p role="status">Writing it down…</p>}
          <div className="m-voice-actions">
            {phase === 'idle' && (
              <button type="button" className="m-pill m-strong" disabled={!model} onClick={() => void recorder.record(model)}>
                Record
              </button>
            )}
            {(phase === 'idle' || waiting) && (setupError || setup?.ready === false) && (
              <button type="button" className="m-text-button" onClick={() => void readSetup()}>
                Check again
              </button>
            )}
            {phase === 'recording' && (
              <button type="button" className="m-pill m-strong" onClick={recorder.stop}>
                Stop
              </button>
            )}
            {waiting && (
              <button type="button" className="m-pill m-strong" disabled={!model} onClick={recorder.sendKept}>
                {phase === 'held' ? 'Send' : 'Send again'}
              </button>
            )}
            {phase !== 'idle' && (
              <button type="button" className="m-pill" onClick={recorder.discard}>
                Discard
              </button>
            )}
          </div>
          {problem && <p className="m-problem" role="alert">{problem}</p>}
          {text !== null && (
            <div className="m-voice-field">
              <label htmlFor="m-voice-recorded">Text from your recording</label>
              <textarea
                id="m-voice-recorded"
                className="m-voice-textarea"
                value={text}
                onChange={(e) => setText(e.target.value)}
              />
              <div className="m-voice-actions">
                <button type="button" className="m-pill" onClick={() => void copy()}>
                  Copy
                </button>
                {copied && <span className="m-voice-meta" role="status">{copied}</span>}
              </div>
            </div>
          )}
        </>
      )}
    </section>
  );
}
