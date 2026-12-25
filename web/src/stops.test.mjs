// Stop for a reply that is not streamed.

import test from 'node:test';
import assert from 'node:assert/strict';
import { isStoppedReply, newRunId, Run, stoppedNote } from './stops.ts';

/** Answers `POST /api/stops/{id}` with the given states, in order. */
function gateway(t, ...answers) {
  const calls = [];
  const real = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    calls.push(`${init.method} ${url}`);
    const next = answers.shift();
    if (next === undefined) throw new Error('offline');
    return typeof next === 'function' ? next() : new Response(JSON.stringify({ state: next }), { status: 200 });
  };
  t.after(() => (globalThis.fetch = real));
  return calls;
}

const noWait = async () => {};

test('a run id is 128 random bits in the form the gateway takes', () => {
  const ids = new Set(Array.from({ length: 100 }, newRunId));
  assert.equal(ids.size, 100);
  for (const id of ids) assert.match(id, /^[0-9a-f]{32}$/);
});

test('a run that was not sent is stopped without asking, and is over', async (t) => {
  const calls = gateway(t, 'stopped');
  const run = new Run();
  assert.equal(await run.stop(() => assert.fail('nothing to wait for'), noWait), 'unsent');
  assert.equal(run.over, true);
  assert.deepEqual(calls, []);
});

test('"stopped" is said only when the gateway says it', async (t) => {
  const calls = gateway(t, 'stopping', 'stopping', 'stopped');
  const run = new Run();
  assert.deepEqual(run.headers(), { 'x-run-id': run.id });
  let stopping = 0;
  let waits = 0;
  const result = await run.stop(
    () => stopping++,
    async () => {
      waits++;
      assert.equal(run.over, false, 'still stopping');
    },
  );
  assert.equal(result, 'stopped');
  assert.deepEqual([stopping, waits, run.over], [1, 2, true]);
  assert.deepEqual(calls, Array(3).fill(`POST /api/stops/${run.id}`));
});

test('a run that answered first keeps its answer', async (t) => {
  gateway(t, 'finished');
  const run = new Run();
  run.headers();
  assert.equal(await run.stop(() => {}, noWait), 'finished');
  assert.equal(run.over, false, 'the reply is still shown');
});

test('a stop that fails says so, and the run goes on', async (t) => {
  const bad = [
    () => new Response('{}', { status: 200 }),
    () => new Response('not json', { status: 200 }),
    () => new Response(JSON.stringify({ state: 'stopped' }), { status: 500 }),
  ];
  gateway(t, ...bad);
  for (let i = 0; i <= bad.length; i++) {
    const run = new Run();
    run.headers();
    assert.equal(await run.stop(() => {}, noWait), 'failed', `answer ${i}`);
    assert.equal(run.over, false);
  }
});

test('once the reply itself has arrived, the stop call has nothing to say', async (t) => {
  const run = new Run();
  run.headers();
  const calls = gateway(t, () => {
    run.finish();
    return new Response(JSON.stringify({ state: 'stopped' }), { status: 200 });
  });
  assert.equal(await run.stop(() => {}, noWait), null);
  assert.equal(await run.stop(() => {}, noWait), null);
  assert.equal(calls.length, 1);
});

test('it stops asking when the reply arrives during a wait', async (t) => {
  const calls = gateway(t, 'stopping', 'stopping');
  const run = new Run();
  run.headers();
  assert.equal(await run.stop(() => {}, async () => run.finish()), null);
  assert.equal(calls.length, 1);
});

test('only a stopped reply reads as stopped, and a paid one says it may be billed', () => {
  assert.equal(isStoppedReply(409, { stopped: true }), true);
  for (const [status, data] of [[409, { error: 'x' }], [409, null], [200, { stopped: true }]]) {
    assert.equal(isStoppedReply(status, data), false);
  }
  assert.match(stoppedNote(true), /may still bill/);
  assert.doesNotMatch(stoppedNote(false), /bill/);
});
