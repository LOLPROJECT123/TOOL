// The rules for recording speech and having it written down, shared by the
// Voice screen and the message box. The recording goes to the owner's gateway
// only.
import { useCallback, useEffect, useRef, useState } from 'react';
import { MAX_SECONDS, RecordingProblem, browserMic, startTake } from '../../components/voiceRecorder';
import type { MicTools, Take } from '../../components/voiceRecorder';
import { answerLost, getJson, messageOf, onSignOut, problemText } from '../shell/reach';

const URL = '/api/voice/recording';
export const NO_MIC_HERE =
  'This address cannot use the microphone: browsers allow it only over https or on the computer running TOOL.';
/** A little above the longest the gateway gives Whisper. */
const WRITE_MS = 135_000;
const KEPT = 'The recording is kept for one more try.';
const DISCARDED = 'The recording was discarded.';

/**
 * `checking`: the set-up is being read after a press. `held`: recorded and never
 * sent. `unsent`: sent, and may be sent again.
 */
export type Phase = 'idle' | 'checking' | 'asking' | 'recording' | 'writing' | 'held' | 'unsent';
type Wav = Uint8Array<ArrayBuffer>;

export interface Setup {
  ready: boolean;
  problem: string | null;
  models: string[];
}

/** The one recording that has the microphone, whichever screen it is on. */
let underWay: Take | null = null;

/** The model to use: the only one, or the one picked. `''`: none yet. */
export const chosenModel = (models: string[], picked: string) =>
  models.length === 1 ? models[0] : models.includes(picked) ? picked : '';

interface Options {
  /** Stands in for the browser in tests. */
  mic?: MicTools | null;
  /** What was written down; `''` when no speech was recognised. */
  onText: (text: string) => void;
  /** A sign-out or a new pairing: forget what else was kept. */
  onForget: () => void;
  /** Read the set-up again after a new sign-in. */
  rereads: boolean;
}

export function useRecorder({ mic: given, onText, onForget, rereads }: Options) {
  const [mic] = useState(() => (given === undefined ? browserMic() : given));
  const [setup, setSetup] = useState<Setup | null>(null);
  const [setupError, setSetupError] = useState<string | null>(null);
  // Which of several models to use. Kept on this screen only.
  const [picked, setPicked] = useState('');
  const [phase, setPhase] = useState<Phase>('idle');
  const [seconds, setSeconds] = useState(0);
  const [problem, setProblem] = useState<string | null>(null);

  const models = setup?.ready ? setup.models : [];
  const model = chosenModel(models, picked);

  const told = useRef({ onText, onForget });
  useEffect(() => {
    told.current = { onText, onForget };
  });
  const aliveRef = useRef(true);
  const readRef = useRef(0);
  /** Changes when a press that is reading the set-up must not go on. */
  const pressRef = useRef(0);
  const checkingRef = useRef(false);
  const takeRef = useRef<Take | null>(null);
  /** The take that has the microphone, and the one a hidden page stopped. */
  const liveRef = useRef<Take | null>(null);
  const hiddenRef = useRef<Take | null>(null);
  /** A recording not written down yet, and whether its one more try is used. */
  const unsentRef = useRef<{ wav: Wav; again: boolean } | null>(null);
  /** Only the answer of the newest request counts. */
  const sendRef = useRef(0);
  const requestRef = useRef<AbortController | null>(null);

  /** The set-up, or `null` when it could not be read or a newer read took over. */
  const readSetup = useCallback(async (): Promise<Setup | null> => {
    const read = ++readRef.current;
    setSetup(null);
    setSetupError(null);
    const failed = 'Could not check the speech to text set-up.';
    try {
      const raw = await getJson<Partial<Setup> | null>(URL, 'Could not check the speech to text set-up');
      if (read !== readRef.current) return null;
      const found = Array.isArray(raw?.models) ? raw.models.filter((m) => typeof m === 'string') : [];
      if (typeof raw?.ready !== 'boolean' || (raw.ready && !found.length)) setSetupError(failed);
      else {
        const said = typeof raw.problem === 'string' ? raw.problem : null;
        const read = { ready: raw.ready, problem: said, models: found };
        setSetup(read);
        return read;
      }
    } catch (e) {
      if (read !== readRef.current) return null;
      setSetupError(messageOf(e, failed));
    }
    return null;
  }, []);

  /** Lets go of the microphone, the recording and a request under way. */
  const drop = useCallback(() => {
    pressRef.current += 1;
    checkingRef.current = false;
    sendRef.current += 1;
    requestRef.current?.abort();
    requestRef.current = null;
    takeRef.current?.discard();
    takeRef.current = null;
    unsentRef.current = null;
    // Without a read of its own to follow, a set-up read on its way ends too.
    if (!rereads) {
      readRef.current += 1;
      setSetup(null);
      setSetupError(null);
    }
  }, [rereads]);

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
      if (document.visibilityState !== 'hidden' || !(take || checkingRef.current)) return;
      if (take && liveRef.current === take) {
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
      told.current.onForget();
      setPicked('');
      if (had) setProblem('The sign-in changed, and the recording was discarded.');
      // After the new sign-in is in place.
      if (rereads) void Promise.resolve().then(readSetup);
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
  }, [discard, drop, readSetup, rereads]);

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
        if (!written) setProblem('No speech was recognised.');
        told.current.onText(written);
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

  /** Asks for the microphone and records, to be written down with `name`. */
  const record = useCallback(
    async (name: string) => {
      if (!mic || !name || takeRef.current) return;
      setProblem(null);
      if (underWay) {
        setProblem('Another recording is already under way.');
        return;
      }
      const take = startTake(mic);
      takeRef.current = take;
      underWay = take;
      const over = () => {
        if (underWay === take) underWay = null;
      };
      take.wav.then(over, over);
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
        } else await send(wav, false, name);
      } catch (e) {
        if (takeRef.current !== take) return;
        takeRef.current = null;
        setPhase('idle');
        if ((e as Error | null)?.name === 'NotAllowedError') {
          setProblem('Microphone permission was refused. Allow it for this address in the browser to record.');
        } else setProblem(e instanceof RecordingProblem ? e.message : 'Could not use the microphone.');
      }
    },
    [mic, send],
  );

  /**
   * Reads the set-up after a press. `null`: it could not be read, or the press
   * was given up meanwhile.
   */
  const check = useCallback(async () => {
    if (takeRef.current || checkingRef.current) return null;
    const press = ++pressRef.current;
    checkingRef.current = true;
    setPhase('checking');
    setProblem(null);
    const found = await readSetup();
    if (press !== pressRef.current) return null;
    checkingRef.current = false;
    setPhase('idle');
    return found;
  }, [readSetup]);

  const stop = useCallback(() => takeRef.current?.stop(), []);

  const sendKept = useCallback(() => {
    const kept = unsentRef.current;
    if (kept && model) void send(kept.wav, kept.again, model);
  }, [model, send]);

  return {
    mic,
    setup,
    setupError,
    models,
    model,
    picked,
    setPicked,
    phase,
    seconds,
    problem,
    readSetup,
    check,
    record,
    stop,
    discard,
    sendKept,
  };
}
