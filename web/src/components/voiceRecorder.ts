// Records from the microphone into the WAV the gateway takes: 16 kHz, mono,
// 16-bit, at most 60 seconds. The microphone is let go of as soon as the
// recording ends, however it ends.

export const SAMPLE_RATE = 16000;
export const MAX_SECONDS = 60;

interface Stream {
  getTracks(): { stop(): void; onended?: unknown }[];
}

interface RecorderLike {
  state: string;
  mimeType: string;
  ondataavailable: ((e: { data: Blob }) => void) | null;
  onstop: (() => void) | null;
  onerror: (() => void) | null;
  start(): void;
  stop(): void;
}

/** What recording needs from the browser. Tests stand in for it. */
export interface MicTools {
  /** Asks for the microphone. */
  open(): Promise<Stream>;
  recorder(stream: Stream): RecorderLike;
  /** The sound as 16 kHz mono samples. */
  decode(sound: Blob): Promise<Float32Array>;
}

export interface Take {
  /** Settles when the microphone was given or refused. */
  ready: Promise<void>;
  /** The WAV after a stop, or `null` when there is none to make. */
  wav: Promise<Uint8Array | null>;
  stop(): void;
  discard(): void;
  /** The recording was ended by the system (a call), not by Stop or the limit. */
  readonly interrupted: boolean;
}

/** A failure whose message says to the person what happened. */
export class RecordingProblem extends Error {}

export function encodeWav(samples: Float32Array): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(44 + samples.length * 2);
  const view = new DataView(bytes.buffer);
  const word = (at: number, text: string) => [...text].forEach((c, i) => view.setUint8(at + i, c.charCodeAt(0)));
  word(0, 'RIFF');
  view.setUint32(4, bytes.length - 8, true);
  word(8, 'WAVEfmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // one channel
  view.setUint32(24, SAMPLE_RATE, true);
  view.setUint32(28, SAMPLE_RATE * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  word(36, 'data');
  view.setUint32(40, samples.length * 2, true);
  samples.forEach((sample, i) => {
    const s = Math.max(-1, Math.min(1, sample));
    view.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
  });
  return bytes;
}

/**
 * The browser's microphone, or `null`: browsers give it only over https or on
 * this computer, and not every browser can record.
 */
export function browserMic(): MicTools | null {
  const media = typeof navigator === 'undefined' ? undefined : navigator.mediaDevices;
  if (!globalThis.isSecureContext || !media?.getUserMedia) return null;
  if (typeof MediaRecorder === 'undefined' || typeof OfflineAudioContext === 'undefined') return null;
  return {
    open: () => media.getUserMedia({ audio: true }),
    recorder: (stream) => new MediaRecorder(stream as MediaStream) as unknown as RecorderLike,
    decode: async (sound) => {
      // Decoding gives the samples at the context's rate.
      const context = new OfflineAudioContext(1, 1, SAMPLE_RATE);
      const audio = await context.decodeAudioData(await sound.arrayBuffer());
      const mono = new Float32Array(audio.length);
      for (let channel = 0; channel < audio.numberOfChannels; channel++) {
        audio.getChannelData(channel).forEach((s, i) => (mono[i] += s / audio.numberOfChannels));
      }
      return mono;
    },
  };
}

export function startTake(mic: MicTools): Take {
  let stream: Stream | undefined;
  let recorder: RecorderLike | undefined;
  let limit: ReturnType<typeof setTimeout> | undefined;
  let discarded = false;
  let asked = false;
  let interrupted = false;
  let parts: Blob[] = [];
  let done!: (wav: Uint8Array | null) => void;
  let failed!: (why: unknown) => void;
  const wav = new Promise<Uint8Array | null>((resolve, reject) => {
    done = resolve;
    failed = reject;
  });
  // Whoever waits for it hears of a failure; without one it is not an error.
  wav.catch(() => {});

  const release = () => {
    clearTimeout(limit);
    stream?.getTracks().forEach((track) => track.stop());
    stream = undefined;
  };
  const discard = () => {
    discarded = true;
    parts = [];
    done(null);
    if (recorder && recorder.state !== 'inactive') recorder.stop();
    release();
  };
  const stop = () => {
    if (!recorder) return discard();
    if (recorder.state === 'inactive') return;
    asked = true;
    recorder.stop();
    // At once: the recorder hands over what it has without the microphone.
    release();
  };

  const begin = async () => {
    stream = await mic.open();
    // Given up while the browser was still asking.
    if (discarded) return release();
    const cannot = () => new RecordingProblem('Recording could not start in this browser.');
    let made: RecorderLike;
    try {
      made = mic.recorder(stream);
    } catch {
      throw cannot();
    }
    made.ondataavailable = (e) => {
      if (!discarded) parts.push(e.data);
    };
    made.onerror = () => {
      release();
      failed(new RecordingProblem('Recording failed.'));
    };
    made.onstop = () => {
      release();
      if (discarded) return;
      if (!asked) interrupted = true;
      mic.decode(new Blob(parts, { type: made.mimeType })).then(
        (samples) => {
          if (!samples.length) failed(new RecordingProblem('Nothing was recorded.'));
          else done(encodeWav(samples.subarray(0, SAMPLE_RATE * MAX_SECONDS)));
        },
        () => failed(new RecordingProblem('The recording could not be read by this browser.')),
      );
    };
    try {
      made.start();
    } catch {
      throw cannot();
    }
    recorder = made;
    limit = setTimeout(stop, MAX_SECONDS * 1000);
    // Fired only when the system ends a track, never by `track.stop()`.
    stream.getTracks().forEach((track) => {
      track.onended = () => {
        if (discarded || asked) return;
        interrupted = true;
        if (made.state !== 'inactive') made.stop();
        release();
      };
    });
  };

  const ready = begin().catch((why) => {
    release();
    done(null);
    throw why;
  });

  return {
    ready,
    wav,
    stop,
    discard,
    get interrupted() {
      return interrupted;
    },
  };
}
