// The recorder helper, with a stand-in for the microphone: none is opened.

import assert from 'node:assert/strict';
import { describe, it, mock } from 'node:test';
import { browserMic, encodeWav, startTake } from './voiceRecorder.ts';

export function standInMic({ samples = new Float32Array(160), refused = false, held = false } = {}) {
  const mic = { tracksStopped: 0, opened: 0, decoded: 0, recorder: null };
  let allow;
  const stream = { getTracks: () => [{ stop: () => mic.tracksStopped++ }] };
  mic.tools = {
    open: () => {
      mic.opened++;
      if (refused) return Promise.reject(new DOMException('no', 'NotAllowedError'));
      if (held) return new Promise((resolve) => (allow = () => resolve(stream)));
      return Promise.resolve(stream);
    },
    recorder: () =>
      (mic.recorder = {
        state: 'inactive',
        mimeType: 'audio/webm',
        start() {
          this.state = 'recording';
        },
        stop() {
          this.state = 'inactive';
          this.ondataavailable({ data: new Blob(['sound']) });
          this.onstop();
        },
      }),
    decode: async () => (mic.decoded++, samples),
  };
  mic.allow = () => allow();
  return mic;
}

const text = (bytes, from, to) => String.fromCharCode(...bytes.slice(from, to));

describe('the recording', () => {
  it('is a 16 kHz mono 16-bit WAV with matching sizes', () => {
    const wav = encodeWav(new Float32Array([0, 1, -1, 2, -2]));
    const view = new DataView(wav.buffer);
    assert.equal(wav.length, 54);
    assert.equal(text(wav, 0, 4), 'RIFF');
    assert.equal(view.getUint32(4, true), 46);
    assert.equal(text(wav, 8, 16), 'WAVEfmt ');
    assert.deepEqual(
      [view.getUint32(16, true), view.getUint16(20, true), view.getUint16(22, true), view.getUint32(24, true)],
      [16, 1, 1, 16000],
    );
    assert.deepEqual([view.getUint32(28, true), view.getUint16(32, true), view.getUint16(34, true)], [32000, 2, 16]);
    assert.equal(text(wav, 36, 40), 'data');
    assert.equal(view.getUint32(40, true), 10);
    assert.deepEqual(
      [0, 1, 2, 3, 4].map((i) => view.getInt16(44 + 2 * i, true)),
      [0, 32767, -32768, 32767, -32768],
    );
  });

  it('is made when stopped, and the microphone is let go of', async () => {
    const mic = standInMic();
    const take = startTake(mic.tools);
    await take.ready;
    assert.equal(mic.recorder.state, 'recording');
    assert.equal(mic.tracksStopped, 0);
    take.stop();
    assert.equal(mic.tracksStopped, 1);
    assert.equal((await take.wav).length, 44 + 320);
  });

  it('lets the microphone go at the stop, before the browser has handed over the sound', async () => {
    const mic = standInMic();
    const take = startTake(mic.tools);
    await take.ready;
    const recorder = mic.recorder;
    recorder.stop = () => {
      recorder.state = 'inactive';
      setImmediate(() => {
        recorder.ondataavailable({ data: new Blob(['sound']) });
        recorder.onstop();
      });
    };
    take.stop();
    assert.equal(mic.tracksStopped, 1);
    assert.equal((await take.wav).length, 44 + 320);
  });

  it('says when the system ended the microphone, and not after Stop', async () => {
    for (const end of ['track', 'recorder']) {
      const mic = standInMic();
      const track = { stop: () => mic.tracksStopped++ };
      mic.tools.open = async () => ({ getTracks: () => [track] });
      const take = startTake(mic.tools);
      await take.ready;
      assert.equal(take.interrupted, false);
      if (end === 'track') track.onended();
      else mic.recorder.stop();
      assert.equal(take.interrupted, true, end);
      assert.equal(mic.tracksStopped, 1, end);
      assert.equal((await take.wav).length, 44 + 320);
    }
    const take = startTake(standInMic().tools);
    await take.ready;
    take.stop();
    await take.wav;
    assert.equal(take.interrupted, false);
  });

  it('stops by itself after 60 seconds and holds no more than that', async () => {
    mock.timers.enable({ apis: ['setTimeout'] });
    try {
      const mic = standInMic({ samples: new Float32Array(16000 * 61) });
      const take = startTake(mic.tools);
      await take.ready;
      mock.timers.tick(59999);
      assert.equal(mic.recorder.state, 'recording');
      mock.timers.tick(1);
      assert.equal(mic.recorder.state, 'inactive');
      assert.equal(mic.tracksStopped, 1);
      assert.equal((await take.wav).length, 44 + 16000 * 2 * 60);
    } finally {
      mock.timers.reset();
    }
  });

  it('that is discarded is not made, and the microphone is let go of', async () => {
    const mic = standInMic();
    const take = startTake(mic.tools);
    await take.ready;
    take.discard();
    assert.equal(await take.wav, null);
    assert.equal(mic.tracksStopped, 1);
    assert.equal(mic.decoded, 0);
  });

  it('that is discarded while permission is asked lets the microphone go when it arrives', async () => {
    for (const end of ['discard', 'stop']) {
      const mic = standInMic({ held: true });
      const take = startTake(mic.tools);
      take[end]();
      assert.equal(await take.wav, null);
      mic.allow();
      await take.ready;
      assert.equal(mic.tracksStopped, 1);
      assert.equal(mic.recorder, null);
    }
  });

  it('says when permission was refused', async () => {
    const take = startTake(standInMic({ refused: true }).tools);
    await assert.rejects(take.ready, { name: 'NotAllowedError' });
    assert.equal(await take.wav, null);
  });

  it('lets the microphone go when recording cannot start, fails or is empty', async () => {
    const broken = standInMic();
    broken.tools.recorder = () => {
      throw new Error('unsupported');
    };
    await assert.rejects(startTake(broken.tools).ready, /Recording could not start in this browser\./);
    assert.equal(broken.tracksStopped, 1);

    const failing = standInMic();
    const take = startTake(failing.tools);
    await take.ready;
    failing.recorder.onerror();
    await assert.rejects(take.wav, /Recording failed/);
    assert.equal(failing.tracksStopped, 1);

    const silent = startTake(standInMic({ samples: new Float32Array(0) }).tools);
    await silent.ready;
    silent.stop();
    await assert.rejects(silent.wav, /Nothing was recorded/);
  });

  it('is not offered where the browser gives no microphone', () => {
    assert.equal(browserMic(), null);
  });
});
