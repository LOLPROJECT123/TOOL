// Record speech and get it as text. The recording goes to the owner's gateway
// only; nothing is sent to a model or a chat.
import { useCallback, useEffect, useRef, useState } from 'react';
import { MAX_SECONDS, RecordingProblem, browserMic, startTake } from '../../components/voiceRecorder';
import type { MicTools, Take } from '../../components/voiceRecorder';
import { answerLost, getJson, messageOf, onSignOut, problemText } from '../shell/reach';

const URL = '/api/voice/recording';
const NO_MIC_HERE =
  'This address cannot use the microphone: browsers allow it only over https or on the computer running TOOL.';
/** A little above the longest the gateway gives Whisper. */
const WRITE_MS = 135_000;
const KEPT = 'The recording is kept for one more try.';
const DISCARDED = 'The recording was discarded.';

/** `held`: recorded and never sent. `unsent`: sent, and may be sent again. */
type Phase = 'idle' | 'asking' | 'recording' | 'writing' | 'held' | 'unsent';
type Wav = Uint8Array<ArrayBuffer>;

interface Setup {
  ready: boolean;
  problem: string | null;
  models: string[];
}

interface Props {
  /** Changes when the voice settings do, so the set-up is read again. */
  reloadKey: unknown;
  /** Stands in for the browser in tests. */
  mic?: MicTools | null;
}

export default function RecordCard({ reloadKey, mic: given }: Props) {
  const [mic] = useState(() => (given === undefined ? browserMic() : given));
  const [setup, setSetup] = useState<Setup | null>(null);
  const [setupError, setSetupError] = useState<string | null>(null);
  // Which of several models to use. Kept on this screen only.
  const [picked, setPicked] = useState('');
  const [phase, setPhase] = useState<Phase>('idle');
  const [seconds, setSeconds] = useState(0);
  const [problem, setProblem] = useState<string | null>(null);
  const [text, setText] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);

  const models = setup?.ready ? setup.models : [];
  const model = models.length === 1 ? models[0] : models.includes(picked) ? picked : '';

  const aliveRef = useRef(true);
  const readRef = useRef(0);
  const takeRef = useRef<Take | null>(null);
  /** The take that has the microphone, and the one a hidden page stopped. */
  const liveRef = useRef<Take | null>(null);
  const hiddenRef = useRef<Take | null>(null);
  /** A recording not written down yet, and whether its one more try is used. */
  const unsentRef = useRef<{ wav: Wav; again: boolean } | null>(null);
  /** Only the answer of the newest request counts. */
  const sendRef = useRef(0);
  const requestRef = useRef<AbortController | null>(null);

  const readSetup = useCallback(async () => {
    const read = ++readRef.current;
    setSetup(null);
    setSetupError(null);
    const failed = 'Could not check the speech to text set-up.';
    try {
      const raw = await getJson<Partial<Setup> | null>(URL, 'Could not check the speech to text set-up');
      if (read !== readRef.current) return;
      const found = Array.isArray(raw?.models) ? raw.models.filter((m) => typeof m === 'string') : [];
      if (typeof raw?.ready !== 'boolean' || (raw.ready && !found.length)) setSetupError(failed);
      else {
        const said = typeof raw.problem === 'string' ? raw.problem : null;
        setSetup({ ready: raw.ready, problem: said, models: found });
      }
    } catch (e) {
      if (read !== readRef.current) return;
      setSetupError(messageOf(e, failed));
    }
  }, []);

  useEffect(() => {
    if (mic) void Promise.resolve().then(readSetup);
  }, [mic, readSetup, reloadKey]);

  /** Lets go of the microphone, the recording and a request under way. */
  const drop = useCallback(() => {
    sendRef.current += 1;
    requestRef.current?.abort();
    requestRef.current = null;
    takeRef.current?.discard();
    takeRef.current = null;
    unsentRef.current = null;
  }, []);

  const discard = useCallback(() => {
    drop();
    setPhase('idle');
    setProblem(null);
  }, [drop]);

  // Leaving the screen or the page, hiding it, and a sign-out or new pairing.
  useEffect(() => {
    aliveRef.current = true;
    const leave = () => discard();
    const hide = () => {
      const take = takeRef.current;
      if (document.visibilityState !== 'hidden' || !take) return;
      if (liveRef.current === take) {
        // What was recorded stays here; nothing is sent by itself.
        hiddenRef.current = take;
        take.stop();
      } else {
        discard();
        setProblem('Stopped because the page was hidden. Nothing was recorded.');
      }
    };
    const forget = onSignOut(() => {
      const had = takeRef.current || unsentRef.current || requestRef.current;
      discard();
      setText(null);
      setCopied(null);
      setPicked('');
      if (had) setProblem('The sign-in changed, and the recording was discarded.');
      // After the new sign-in is in place.
      void Promise.resolve().then(readSetup);
    });
    window.addEventListener('pagehide', leave);
    document.addEventListener('visibilitychange', hide);
    return () => {
      forget();
      window.removeEventListener('pagehide', leave);
      document.removeEventListener('visibilitychange', hide);
      aliveRef.current = false;
      drop();
    };
  }, [discard, drop, readSetup]);

  useEffect(() => {
    if (phase !== 'recording') return;
    const started = Date.now();
    const tick = setInterval(
      () => setSeconds(Math.min(MAX_SECONDS, Math.floor((Date.now() - started) / 1000))),
      250,
    );
    return () => clearInterval(tick);
  }, [phase]);

  const send = useCallback(
    async (wav: Wav, again: boolean, name: string) => {
      const number = ++sendRef.current;
      const request = new AbortController();
      requestRef.current = request;
      const limit = setTimeout(() => request.abort(), WRITE_MS);
      unsentRef.current = null;
      setPhase('writing');
      setProblem(null);
      let status: number | null = null;
      let body: { text?: unknown } | null = null;
      try {
        const res = await fetch(`${URL}?model=${encodeURIComponent(name)}`, {
          method: 'POST',
          headers: { 'content-type': 'audio/wav' },
          body: wav,
          signal: request.signal,
        });
        status = res.status;
        body = await res.json().catch(() => null);
      } catch {
        status = null;
      } finally {
        clearTimeout(limit);
      }
      if (!aliveRef.current || number !== sendRef.current) return;
      requestRef.current = null;
      const keep = (once: boolean, why: string) => {
        unsentRef.current = { wav, again: once };
        setPhase('unsent');
        setProblem(why);
      };
      const end = (why: string) => {
        setPhase('idle');
        setProblem(why);
      };
      const written = status === 200 && typeof body?.text === 'string' ? body.text : null;
      if (written !== null) {
        setPhase('idle');
        setCopied(null);
        if (written) setText((old) => (old ? `${old}\n${written}` : written));
        else setProblem('No speech was recognised.');
        return;
      }
      if (status === 200 || answerLost(status)) {
        if (again) end(`Could not confirm that it was written down. ${DISCARDED}`);
        else keep(true, `Could not confirm that it was written down. ${KEPT}`);
        return;
      }
      const said = problemText(status as number, body, 'Could not write it down');
      // Busy, or another model is there now: nothing was done with this one.
      if (status === 409) keep(again, said);
      else if (status === 422 && !again) keep(true, `${said} ${KEPT}`);
      else end(`${said} ${DISCARDED}`);
      void readSetup();
    },
    [readSetup],
  );

  const record = useCallback(async () => {
    if (!mic || !model || takeRef.current) return;
    setProblem(null);
    const take = startTake(mic);
    takeRef.current = take;
    setPhase('asking');
    try {
      await take.ready;
      if (takeRef.current !== take) return;
      liveRef.current = take;
      setSeconds(0);
      setPhase('recording');
      const wav = (await take.wav) as Wav | null;
      if (takeRef.current !== take) return;
      takeRef.current = null;
      if (!wav) setPhase('idle');
      else if (hiddenRef.current === take || take.interrupted) {
        unsentRef.current = { wav, again: false };
        setPhase('held');
        const why = take.interrupted ? 'the microphone was taken away' : 'the page was hidden';
        setProblem(`Recording stopped because ${why}.`);
      } else await send(wav, false, model);
    } catch (e) {
      if (takeRef.current !== take) return;
      takeRef.current = null;
      setPhase('idle');
      if ((e as Error | null)?.name === 'NotAllowedError') {
        setProblem('Microphone permission was refused. Allow it for this address in the browser to record.');
      } else setProblem(e instanceof RecordingProblem ? e.message : 'Could not use the microphone.');
    }
  }, [mic, model, send]);

  const sendKept = useCallback(() => {
    const kept = unsentRef.current;
    if (kept && model) void send(kept.wav, kept.again, model);
  }, [model, send]);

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
              <button type="button" className="m-pill m-strong" disabled={!model} onClick={() => void record()}>
                Record
              </button>
            )}
            {(phase === 'idle' || waiting) && (setupError || setup?.ready === false) && (
              <button type="button" className="m-text-button" onClick={() => void readSetup()}>
                Check again
              </button>
            )}
            {phase === 'recording' && (
              <button type="button" className="m-pill m-strong" onClick={() => takeRef.current?.stop()}>
                Stop
              </button>
            )}
            {waiting && (
              <button type="button" className="m-pill m-strong" disabled={!model} onClick={sendKept}>
                {phase === 'held' ? 'Send' : 'Send again'}
              </button>
            )}
            {phase !== 'idle' && (
              <button type="button" className="m-pill" onClick={discard}>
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
