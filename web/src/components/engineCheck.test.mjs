import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import {
  CANCEL_UNCONFIRMED,
  CHECK_NAMES,
  DELETE_UNCONFIRMED,
  engineCheckStore,
  outcomeText,
  START_UNCONFIRMED,
  triesText,
} from './engineCheck.ts';

const view = (running = null) => ({
  server: { model_name: 'tiny.gguf', sha256: 'abc', program: 'llama-server', version: null },
  running,
  runs: [],
});

const json = (body, status = 200) => new Response(JSON.stringify(body), { status });

/** Records requests; `answer` decides each. */
function gateway(answer) {
  const sent = [];
  const send = async (url, init) => {
    sent.push(`${init.method} ${url} ${init.body ?? ''}`.trim());
    return answer(url, init);
  };
  return { sent, store: engineCheckStore(send, 1000) };
}

describe('engine check page', () => {
  it('sends the hash of the file the page saw, then reads again', async () => {
    const { sent, store } = gateway(() => json(view()));
    await store.refresh();
    await store.start();
    assert.deepEqual(sent, [
      'GET /api/engine-check',
      'POST /api/engine-check {"sha256":"abc"}',
      'GET /api/engine-check',
    ]);
    assert.equal(store.get().busy, false);
  });

  it('sends no start before it knows a server', async () => {
    const { sent, store } = gateway(() => json(view()));
    await store.start();
    assert.deepEqual(sent, []);
  });

  it('says that it could not confirm when an answer is lost', async () => {
    const { store } = gateway((_, init) => {
      if (init.method !== 'GET') throw new TypeError('lost');
      return json(view());
    });
    await store.refresh();
    for (const [act, said] of [
      [() => store.start(), START_UNCONFIRMED],
      [() => store.cancel(), CANCEL_UNCONFIRMED],
      [() => store.remove('a b'), DELETE_UNCONFIRMED],
    ]) {
      await act();
      assert.equal(store.get().error, said);
      assert.match(said, /^Could not confirm/);
    }
  });

  it('shows why the gateway refused', async () => {
    const { store } = gateway((_, init) =>
      init.method === 'GET' ? json(view()) : json({ error: 'A check is already running.' }, 409),
    );
    await store.refresh();
    await store.start();
    assert.equal(store.get().error, 'A check is already running.');
  });

  it('keeps the last answer and says so when a read fails', async () => {
    let fail = false;
    const { store } = gateway(() => (fail ? new Response('no', { status: 500 }) : json(view('r1'))));
    await store.refresh();
    fail = true;
    await store.refresh();
    assert.equal(store.get().unknown, true);
    assert.equal(store.get().data.running, 'r1');
  });

  it('reads once at a time and again when asked meanwhile', async () => {
    const waiting = [];
    const { sent, store } = gateway(() => new Promise((done) => waiting.push(done)));
    const first = store.refresh();
    const second = store.refresh();
    assert.equal(sent.length, 1);
    waiting.shift()(json(view('old')));
    await new Promise((done) => setTimeout(done, 10));
    assert.equal(sent.length, 2);
    waiting.shift()(json(view('new')));
    await Promise.all([first, second]);
    assert.equal(store.get().data.running, 'new');
  });

  it('does not stop a check when the page stops listening', async () => {
    const { sent, store } = gateway(() => json(view('r1')));
    const stop = store.subscribe(() => {});
    await store.refresh();
    stop();
    assert.deepEqual(sent, ['GET /api/engine-check']);
  });

  it('names the tries only when they differed, and only once', () => {
    const said = (outcome, tries, differed) => {
      const r = { outcome, tries, differed };
      return [outcomeText(r), triesText(r)];
    };
    assert.deepEqual(said('works', 2, true), ['Worked in 1 of 2 tries', '']);
    assert.deepEqual(said('works', 1, false), ['Works', '']);
    assert.deepEqual(said('does_not_work', 2, false), ['Does not work', '']);
    assert.deepEqual(said('does_not_work', 2, true), ['Does not work', 'The two tries ended differently']);
  });

  it('reads a stored context result as a figure, not as a fault', async () => {
    const stored = (outcome, note) => ({ check: 'context_floor_64k', outcome, note, tries: 1, differed: false });
    const results = [
      stored('does_not_work', 'Loaded context per slot is 8192 tokens (below the 65536-token 64k floor).'),
      stored('works', 'Loaded context per slot is 131072 tokens (meets the 65536-token 64k floor).'),
      stored('not_tested', 'The server did not report a loaded context size per slot.'),
      { ...stored('does_not_work', 'The reply was empty.'), check: 'plain' },
    ];
    const { store } = gateway(() => json({ ...view(), runs: [{ id: 'r', results }] }));
    await store.refresh();
    assert.deepEqual(
      store.get().data.runs[0].results.map((r) => [outcomeText(r), r.note]),
      [
        ['Reported by the server', 'Context: 8,192 tokens, less than the 64,000 that coding agents usually want.'],
        ['Reported by the server', 'Context: 131,072 tokens.'],
        ['Not tested', 'The server did not report a loaded context size per slot.'],
        ['Does not work', 'The reply was empty.'],
      ],
    );
  });

  it('names every check the gateway makes', () => {
    const source = readFileSync(new URL('../../../gateway/src/engine_conformance/checks.rs', import.meta.url), 'utf8');
    const ids = [...source.matchAll(/Check::\w+ => "(\w+)",/g)].map((m) => m[1]);
    assert.deepEqual(ids, Object.keys(CHECK_NAMES));
  });

  it('is made of buttons a keyboard reaches and fits a narrow screen', () => {
    const panel = readFileSync(new URL('./EngineCheckPanel.tsx', import.meta.url), 'utf8');
    const css = readFileSync(new URL('./EngineCheckPanel.css', import.meta.url), 'utf8');
    assert.equal((panel.match(/onClick=/g) ?? []).length, (panel.match(/<button/g) ?? []).length);
    assert.match(css, /overflow-wrap: anywhere/);
    assert.match(css, /flex-wrap: wrap/);
    assert.doesNotMatch(css, /(^|[^-])width: \d{3,}px/m);
  });
});
