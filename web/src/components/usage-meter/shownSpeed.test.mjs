// One reply speed on screen at a time, counted the same way on desktop and phone.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import { compactSummary, parseUsageMeterResponse, withShownSpeed } from './format.ts';
import { liveSpeedCounter } from './liveSpeed.ts';

describe('liveSpeedCounter', () => {
  const words = 'a'.repeat(40);

  it('counts from the first words', () => {
    const speed = liveSpeedCounter(false);
    assert.equal(speed.add(words, 'measured', 60_000), null);
    assert.equal(speed.add(words, 'measured', 61_000), 20);
  });

  it('gives nothing for a reply picked up again', () => {
    const speed = liveSpeedCounter(true);
    speed.add(words, 'measured', 0);
    assert.equal(speed.add(words, 'measured', 1000), null);
  });

  it('gives nothing once text was missed', () => {
    const speed = liveSpeedCounter(false);
    speed.add(words, 'measured', 0);
    speed.lose();
    assert.equal(speed.add(words, 'measured', 1000), null);
  });

  it('gives nothing for a reply that came in one piece', () => {
    const speed = liveSpeedCounter(false);
    speed.add(words, 'upper_bound_full_response', 0);
    assert.equal(speed.add(words, 'upper_bound_full_response', 1000), null);
  });
});

describe('withShownSpeed', () => {
  const data = parseUsageMeterResponse({
    session_id: 's',
    context: {
      provider: 'ollama',
      model: 'one',
      model_is_last_request: true,
      used: { kind: 'unknown', unit: 'tokens' },
      total: { kind: 'unknown', unit: 'tokens' },
      percent: { kind: 'unknown', unit: 'percent' },
    },
    speed: { last_reply: { kind: 'exact', value: 30, unit: 'tokens_per_second' } },
    money: {},
  });
  const reply = { sending: false, readSinceReply: true, selectedModel: 'one', selectedProvider: 'ollama' };
  const pill = (changes) => compactSummary(withShownSpeed(data, { ...reply, ...changes }).data).pills.find((p) => p.id === 'speed')?.text;

  it('shows the speed of the last reply', () => {
    assert.equal(pill({}), '30.0 tok/s');
    assert.equal(withShownSpeed(data, reply).speedNote, null);
  });

  it('leaves it out, and says why, when it is not that of the reply on screen', () => {
    for (const [changes, note] of [
      [{ sending: true }, 'Reply still being written'],
      [{ readSinceReply: false }, 'Not read yet'],
      [{ selectedModel: 'two' }, 'Last reply used another model'],
    ]) {
      assert.equal(pill(changes), undefined, note);
      assert.equal(withShownSpeed(data, { ...reply, ...changes }).speedNote, note);
    }
  });

  it('is what the strip and its details are given', () => {
    const strip = readFileSync(new URL('./UsageMeterStrip.tsx', import.meta.url), 'utf8');
    assert.match(strip, /compactSummary\(shown\.data,/);
    assert.match(strip, /data=\{shown\.data\}\s+speedNote=\{shown\.speedNote\}/);
    assert.match(strip, /readSinceReply: sameSession && snapshot\.replies === turn\.replies/);
  });
});

describe('the speed while a reply is written', () => {
  const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');

  it('reaches the meter on desktop and phone, and the line under the reply is the same figure', () => {
    const app = read('../../App.tsx');
    assert.match(app, /liveTokPerSec=\{streamMetrics\?\.tokPerSec\}/);
    assert.match(app, /sending && formatLiveSpeed\(streamMetrics\.tokPerSec\)/);
    assert.match(read('../../mobile/home/Composer.tsx'), /liveTokPerSec=\{chat\.metrics\?\.tokPerSec\}/);
    assert.match(read('../../mobile/home/Messages.tsx'), /sending && formatLiveSpeed\(metrics\.tokPerSec\)/);
    for (const name of ['../../App.tsx', '../../mobile/home/useChat.ts']) {
      assert.match(read(name), /tokPerSec: speed\.add\(delta, ttftSource, performance\.now\(\)\)/, name);
    }
  });
});
