import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import {
  CHECKING_TEXT,
  FIT_NOTE,
  fitText,
  active,
  arrivedText,
  ask,
  canStart,
  createPoller,
  deleteQuestion,
  hubLink,
  latest,
  licenseText,
  news,
  nothingKept,
  percent,
  quantization,
  readLocalOnly,
  shownRow,
  sizeText,
  speed,
  startBody,
  tickKey,
} from './modelDownloads.ts';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { ModelDownloadsPanel } = await import('./ModelDownloadsPanel.tsx');

const panel = readFileSync(new URL('./ModelDownloadsPanel.tsx', import.meta.url), 'utf8');
const helper = readFileSync(new URL('./modelDownloads.ts', import.meta.url), 'utf8');

const row = (more = {}) => ({
  id: 'a',
  repo: 'org/model',
  revision: 'a'.repeat(40),
  file: 'm-Q4_K_M.gguf',
  size: 1000,
  license: 'gemma',
  state: 'downloading',
  bytes_done: 250,
  reason: '',
  ...more,
});

const reply = (status, body) => async () => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });

describe('quantization from the file name', () => {
  it('reads the usual names', () => {
    const names = {
      'gemma-3-1b-it-Q4_K_M.gguf': 'Q4_K_M',
      'model.Q8_0.gguf': 'Q8_0',
      'model-IQ3_XS.gguf': 'IQ3_XS',
      'model-q5_k_s.GGUF': 'Q5_K_S',
      'model-f16.gguf': 'F16',
      'model_BF16.gguf': 'BF16',
      'model-IQ4_NL.gguf': 'IQ4_NL',
      'Qwen3-8B-Q6_K.gguf': 'Q6_K',
    };
    for (const [name, want] of Object.entries(names)) assert.equal(quantization(name), want, name);
  });

  it('says unknown when the name does not say', () => {
    for (const name of ['model.gguf', 'Qwen3-8B.gguf', 'faq4all.gguf', 'model-v1.gguf', 'Q4model.gguf', 'x-Q9.gguf', 'x-Q4model.gguf', 'x-F16th.gguf']) {
      assert.equal(quantization(name), 'unknown', name);
    }
  });
});

describe('figures', () => {
  it('never shows an unknown size as 0', () => {
    for (const bytes of [null, undefined, 0, -1, NaN]) assert.equal(sizeText(bytes), 'unknown', String(bytes));
    assert.equal(sizeText(1_500_000_000), '1.50 GB');
    assert.equal(sizeText(2_500_000), '2.5 MB');
    assert.equal(sizeText(10), '1 KB');
    assert.equal(arrivedText(0), '0 KB');
  });

  it('gives a percentage only with a size', () => {
    assert.equal(percent(250, 1000), 25);
    assert.equal(percent(999, 1000), 99);
    assert.equal(percent(2000, 1000), 100);
    assert.equal(percent(0, 0), null);
  });

  it('gives a speed only from two readings that moved', () => {
    const before = { id: 'a', bytes: 100, at: 1000 };
    assert.equal(speed(before, { id: 'a', bytes: 300, at: 3000 }), 100);
    assert.equal(speed(undefined, before), null);
    assert.equal(speed(before, { id: 'a', bytes: 100, at: 3000 }), null);
    assert.equal(speed(before, { id: 'b', bytes: 300, at: 3000 }), null);
  });
});

describe('states', () => {
  it('offers pause while running and calls the check a check', () => {
    assert.equal(shownRow(row()).progress, 25);
    assert.equal(shownRow(row()).pause, true);
    const checking = shownRow(row({ state: 'checking', bytes_done: 1000 }));
    assert.equal(checking.label, CHECKING_TEXT);
    assert.equal(checking.progress, 'busy');
    assert.equal(checking.finished, false);
  });

  it("leaves another TOOL's download alone", () => {
    const other = shownRow(row({ reason: 'In use by another TOOL.' }));
    assert.equal(other.pause, false);
    assert.equal(other.remove, false);
  });

  it('keeps a stopped download for the owner to resume', () => {
    for (const state of ['paused', 'cancelled']) {
      const shown = shownRow(row({ state, reason: 'TOOL was restarted.' }));
      assert.equal(shown.resume, 'Resume');
      assert.equal(shown.remove, true);
      assert.equal(active(row({ state })), false);
    }
    const failed = shownRow(row({ state: 'failed', reason: 'The connection ended.' }));
    assert.equal(failed.detail, 'The connection ended.');
    assert.equal(failed.remove, true);
  });

  it('says where to start a file only when nothing is wrong with it', () => {
    assert.equal(shownRow(row({ state: 'done' })).finished, true);
    const changed = shownRow(row({ state: 'done', reason: 'The file changed after it was checked. TOOL will not start it.' }));
    assert.equal(changed.finished, false);
    assert.equal(changed.resume, null);
    const preparing = row({ state: 'done', reason: 'Downloaded. The check for the engine is still being prepared.' });
    assert.equal(shownRow(preparing).finished, false);
    assert.equal(active(preparing), true);
    const unrecorded = row({ state: 'done', reason: 'Downloaded, but TOOL could not record its SHA-256 for later checks.' });
    assert.ok(shownRow(unrecorded).resume);
    assert.equal(shownRow(unrecorded).remove, false);
  });

  it('calls a state it does not know unknown', () => {
    assert.equal(shownRow(row({ state: 'something' })).label, 'State unknown');
    assert.equal(shownRow(row({ state: 'something' })).finished, false);
  });

  it('says only the row that changed, and no percent', () => {
    const first = news(null, [row(), row({ id: 'b', file: 'b.gguf', state: 'paused', reason: 'TOOL was restarted.' })]);
    assert.equal(first.said, '');
    const moved = news(first.lines, [row({ bytes_done: 900 }), row({ id: 'b', file: 'b.gguf', state: 'paused', reason: 'TOOL was restarted.' })]);
    assert.equal(moved.said, '');
    const checking = news(first.lines, [row({ state: 'checking' }), row({ id: 'b', file: 'b.gguf', state: 'paused', reason: 'TOOL was restarted.' })]);
    assert.equal(checking.said, `m-Q4_K_M.gguf: ${CHECKING_TEXT}`);
    const added = news(new Map(), [row({ state: 'paused', reason: 'TOOL was restarted.' })]);
    assert.equal(added.said, 'm-Q4_K_M.gguf: Paused. What arrived is kept. When it stopped: TOOL was restarted.');
  });

  it('knows where no partial file is left', () => {
    assert.equal(nothingKept(row({ state: 'failed', bytes_done: 0 })), true);
    assert.equal(nothingKept(row({ state: 'failed', bytes_done: 5 })), false);
    assert.equal(nothingKept(row({ state: 'paused', bytes_done: 0 })), false);
  });
});

describe('answers', () => {
  it('keeps a lost answer apart from a refusal and a success', async () => {
    const thrown = async () => {
      throw new TypeError('network');
    };
    assert.deepEqual(await ask(thrown, '/x'), { kind: 'lost' });
    assert.deepEqual(await ask(reply(200, 'not json'), '/x'), { kind: 'lost' });
    assert.deepEqual(await ask(reply(502, '<html>'), '/x'), { kind: 'lost' });
    assert.equal((await ask(reply(502, { error: 'No.' }), '/x')).message, 'No.');
    assert.equal((await ask(reply(422, 'bad'), '/x')).kind, 'refused');
    assert.equal((await ask(reply(202, { status: 'Cancelling.' }), '/x')).status, 202);
  });

  it('gives up on an answer that does not come', async () => {
    const never = (_url, init) =>
      new Promise((_, reject) => init.signal.addEventListener('abort', () => reject(new Error('aborted'))));
    const alive = setInterval(() => {}, 1000);
    try {
      assert.deepEqual(await ask(never, '/x', 'GET', undefined, 10), { kind: 'lost' });
    } finally {
      clearInterval(alive);
    }
  });

  it('reads Local Only, or says it could not', async () => {
    assert.equal(await readLocalOnly(reply(200, { enabled: true })), true);
    assert.equal(await readLocalOnly(reply(200, { enabled: false, airplane: false })), false);
    for (const airplane of [undefined, 'no']) assert.equal(await readLocalOnly(reply(200, { enabled: false, airplane })), null);
    assert.equal(await readLocalOnly(reply(200, {})), null);
    assert.equal(await readLocalOnly(reply(500, { error: 'no' })), null);
  });

  it('drops the answer of an earlier request', () => {
    const searches = latest();
    const first = searches.next();
    const second = searches.next();
    assert.equal(searches.current(first), false);
    assert.equal(searches.current(second), true);
    searches.drop();
    assert.equal(searches.current(second), false);
  });
});

describe('reading the list', () => {
  const fake = () => {
    const waiting = [];
    return {
      waiting,
      set: (run) => waiting.push(run),
      clear: (timer) => {
        if (timer) waiting.length = 0;
      },
    };
  };

  it('reads again only while something is active', async () => {
    const timers = fake();
    const answers = [true, false];
    let reads = 0;
    const poller = createPoller(async () => answers[reads++], 5, timers.set, timers.clear);
    await poller.now();
    assert.equal(timers.waiting.length, 1);
    timers.waiting.shift()();
    await new Promise((done) => setImmediate(done));
    assert.equal(reads, 2);
    assert.equal(timers.waiting.length, 0);
  });

  it('schedules nothing after it was stopped', async () => {
    const timers = fake();
    let finish;
    const poller = createPoller(() => new Promise((done) => (finish = done)), 5, timers.set, timers.clear);
    const reading = poller.now();
    poller.stop();
    finish(true);
    await reading;
    assert.equal(timers.waiting.length, 0);
    await poller.now();
  });

  it('reads once more after a change made during a read', async () => {
    const timers = fake();
    const finish = [];
    const poller = createPoller(() => new Promise((done) => finish.push(done)), 5, timers.set, timers.clear);
    const reading = poller.now();
    void poller.now();
    assert.equal(finish.length, 1);
    finish[0](false);
    await new Promise((done) => setImmediate(done));
    assert.equal(finish.length, 2);
    finish[1](false);
    await reading;
    assert.equal(timers.waiting.length, 0);
  });
});

describe('licence and start', () => {
  const repo = { repo: 'org/model', revision: 'a'.repeat(40), license: 'gemma', gated_or_private: false, files: [] };
  const file = { file: 'm.gguf', size: 1, refused: null };

  it('starts only after a tick for this licence and revision', () => {
    assert.equal(canStart(repo, file, '', false, false), false);
    assert.equal(canStart(repo, file, tickKey(repo), false, false), true);
    assert.equal(canStart({ ...repo, license: 'other' }, file, tickKey(repo), false, false), false);
    assert.equal(canStart({ ...repo, revision: 'b'.repeat(40) }, file, tickKey(repo), false, false), false);
    assert.deepEqual(startBody(repo, file), {
      repo: 'org/model',
      revision: 'a'.repeat(40),
      file: 'm.gguf',
      license_seen: 'gemma',
      accepted: true,
    });
  });

  it('does not start under Local Only, with terms, a refused file or while busy', () => {
    const ticked = tickKey(repo);
    assert.equal(canStart(repo, file, ticked, true, false), false);
    // Nor while the switches are not known.
    assert.equal(canStart(repo, file, ticked, null, false), false);
    assert.equal(canStart({ ...repo, gated_or_private: true }, file, ticked, false, false), false);
    assert.equal(canStart(repo, { ...file, refused: 'No.' }, ticked, false, false), false);
    assert.equal(canStart(repo, file, ticked, false, true), false);
  });

  it('says what the publisher states', () => {
    assert.equal(licenseText('gemma'), 'Licence stated by the publisher: gemma. TOOL has not checked it.');
    assert.equal(licenseText('not stated'), 'The publisher states no licence.');
    assert.equal(licenseText(''), 'The publisher states no licence.');
  });

  it('links only to huggingface.co with checked names', () => {
    assert.equal(hubLink('org/model'), 'https://huggingface.co/org/model');
    assert.equal(hubLink('org/model', 'a'.repeat(40)), `https://huggingface.co/org/model/tree/${'a'.repeat(40)}`);
    for (const bad of ['org', 'a/b/c', '../x', 'org/..', 'org/a?b', 'org/a#b', 'org/a b', 'https://evil.example/x', '.a/b', 'a/b.']) {
      assert.equal(hubLink(bad), null, bad);
    }
    assert.equal(hubLink('org/model', 'main'), null);
    assert.equal(hubLink('org/model', '../x'), null);
  });
});

describe('the page itself', () => {
  it('has no interval, no HTML from outside and no address of its own making', () => {
    for (const source of [panel, helper]) {
      assert.doesNotMatch(source, /setInterval|dangerouslySetInnerHTML|innerHTML/);
    }
    assert.doesNotMatch(panel, /href=(?!\{href\})/);
  });

  it('has no garbled characters in its words', () => {
    // UTF-8 read as Windows-1252 starts with these.
    for (const source of [panel, helper]) assert.doesNotMatch(source, /\u00e2\u20ac|\u00c2\u00b7|\u00c3./);
    assert.match(panel, /'Searching\u2026'/);
    assert.match(panel, /'Reading the files\u2026'/);
  });

  it('searches on submit only', () => {
    assert.match(panel, /onSubmit=\{\(e\) => void search\(e\)\}/);
    assert.match(panel, /onChange=\{\(e\) => setText\(e\.target\.value\)\}/);
    assert.equal(panel.match(/model-downloads\/search/g).length, 1);
  });
});

describe('whether a file fits', () => {
  const fit = (more = {}) => ({ badge: 'fits', reason: 'About 4.65 GB needed (estimate).', memory: 'card', short_gb: null, parts: 1, ...more });

  it('is called an estimate that leaves the context out', () => {
    assert.equal(fitText(fit()), 'Estimate: fits, context not counted. About 4.65 GB needed (estimate).');
    assert.match(fitText(fit({ badge: 'partly_on_gpu' })), /^Estimate: partly on the graphics card, the rest in main memory, which is slower\./);
    assert.match(fitText(fit({ badge: 'too_large' })), /^Estimate: too large for the memory free now\./);
  });

  it('is not known, and never "fits", where nothing or something else was said', () => {
    for (const given of [undefined, null, {}, fit({ badge: 'unknown', reason: 'Its size is unknown.' }), fit({ badge: 'new_word' }), fit({ reason: 7 })]) {
      assert.match(fitText(given), /^Whether it fits is not known\./);
      assert.doesNotMatch(fitText(given), /Estimate: fits/);
    }
    assert.equal(fitText(fit({ badge: 'unknown', reason: 'Its size is unknown.' })), 'Whether it fits is not known. Its size is unknown.');
  });

  it('tells the graphics card, one shared memory and no card apart', () => {
    assert.match(fitText(fit({ memory: 'main' })), /No separate graphics card was found: it would run on the processor, from main memory\./);
    assert.match(fitText(fit({ memory: 'shared' })), /This computer has one memory, shared by the system and the graphics processor\./);
    assert.match(fitText(fit({ memory: 'unsure' })), /The graphics memory reading is missing or may be wrong\./);
    assert.doesNotMatch(fitText(fit()), /graphics card was found|shared by|may be wrong/);
  });

  it('says what the system would be short of, and that parts count together', () => {
    assert.match(fitText(fit({ short_gb: 1.65 })), /It would leave less than the system keeps free: short by 1\.65 GB\./);
    assert.match(fitText(fit({ parts: 3 })), /All 3 parts of this model are counted together\./);
    assert.doesNotMatch(fitText(fit()), /short by|parts/);
  });

  it('calls a vision file an addition to a model, with no verdict of its own', () => {
    const reason = 'This is a vision file, an addition to a model. It has no estimate of its own.';
    assert.equal(fitText(fit({ badge: 'addition', reason, memory: null })), reason);
  });

  it('says of which time each memory figure is', () => {
    assert.match(FIT_NOTE, /against the memory free when this list was read; graphics memory is as of the last hardware scan\./);
  });

  it('says what is counted and what is not', () => {
    assert.match(FIT_NOTE, /model file.*all its parts.*engine’s working memory/);
    assert.match(FIT_NOTE, /Not counted: the context memory, which grows with the length of a chat, a separate vision file, and programs you open later\./);
    assert.match(FIT_NOTE, /No estimate stops a download\./);
  });
});

describe('the screen', () => {
  const found = (repo) => ({ repo, license: 'gemma', gated: false, downloads: null });
  const listing = (repo, more = {}) => ({
    repo,
    revision: 'a'.repeat(40),
    license: 'gemma',
    gated_or_private: false,
    files: [{ file: 'm-Q4_K_M.gguf', size: null, refused: null }],
    list_cut_off: false,
    ...more,
  });

  /** A gateway that notes every request it got. */
  function standIn(more = {}) {
    const sent = [];
    const routes = {
      'GET /api/model-downloads': () => ({ downloads: [] }),
      'GET /api/settings/local-only': () => ({ enabled: false, airplane: false }),
      ...more,
    };
    gateway(
      Object.fromEntries(
        Object.entries(routes).map(([route, give]) => [
          route,
          (n) => {
            sent.push(route);
            return give(n);
          },
        ]),
      ),
    );
    return sent;
  }

  const type = async (screen, text) => {
    const tree = await screen.settle();
    find(tree, (e) => e.props.id === 'model-search').props.onChange({ target: { value: text } });
    return screen.settle();
  };
  const submit = (tree) => find(tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
  const notices = (tree) => elements(tree).flatMap((e) => (e.props.notice ? [e.props.notice.text] : []));
  const download = (tree) => find(tree, (e) => e.type === 'button' && e.props['aria-label'] === 'Download m-Q4_K_M.gguf');
  const heading = (tree) => words(find(tree, (e) => e.type === 'h4'));

  async function opened(more = {}, repository = listing('org/a')) {
    const sent = standIn({
      'POST /api/model-downloads/search': () => ({ results: [found('org/a')] }),
      'POST /api/model-downloads/files': () => repository,
      ...more,
    });
    const screen = mount(ModelDownloadsPanel);
    submit(await type(screen, 'gemma'));
    button(await screen.settle(), 'Show files').props.onClick();
    return { screen, sent, tree: await screen.settle() };
  }

  const tick = async (screen, tree) => {
    find(tree, (e) => e.props.type === 'checkbox').props.onChange({ target: { checked: true } });
    return screen.settle();
  };

  it('sends nothing while the words are typed', async () => {
    const sent = standIn();
    const screen = mount(ModelDownloadsPanel);
    const tree = await type(screen, 'gemma');
    assert.deepEqual(sent.filter((r) => r.startsWith('POST')), []);
    assert.match(words(tree), /Your search words are sent to huggingface\.co\./);
    screen.unmount();
  });

  it('sends no search words under Local Only', async () => {
    let on = false;
    const sent = standIn({ 'GET /api/settings/local-only': () => ({ enabled: on, airplane: false }) });
    const screen = mount(ModelDownloadsPanel);
    const tree = await type(screen, 'gemma');
    on = true;
    submit(tree);
    assert.match(words(await screen.settle()), /Local Only is on, so TOOL downloads nothing\./);
    assert.deepEqual(sent.filter((r) => r.startsWith('POST')), []);
    screen.unmount();
  });

  it('starts only after the tick, with what was shown', async () => {
    let body;
    const { screen, sent, tree } = await opened({ 'POST /api/model-downloads': () => ({ id: 'a' }) });
    assert.equal(download(tree).props['aria-disabled'], true);
    download(tree).props.onClick();
    await screen.settle();
    assert.equal(sent.includes('POST /api/model-downloads'), false);
    assert.match(words(tree), /Size: unknown/);
    const ticked = await tick(screen, tree);
    assert.equal(download(ticked).props['aria-disabled'], false);
    const real = globalThis.fetch;
    globalThis.fetch = (url, init) => {
      if (init?.method === 'POST') body = JSON.parse(init.body);
      return real(url, init);
    };
    download(ticked).props.onClick();
    await screen.settle();
    assert.equal(sent.filter((r) => r === 'POST /api/model-downloads').length, 1);
    assert.deepEqual(body, { repo: 'org/a', revision: 'a'.repeat(40), file: 'm-Q4_K_M.gguf', license_seen: 'gemma', accepted: true });
    // Each download gets its own tick.
    const after = await screen.settle();
    assert.equal(find(after, (e) => e.props.type === 'checkbox').props.checked, false);
    assert.equal(download(after).props['aria-disabled'], true);
    screen.unmount();
  });

  it('offers no tick for a closed model, and claims no terms it was not told of', async () => {
    const { screen, tree } = await opened({}, listing('org/a', { gated_or_private: true }));
    assert.match(words(tree), /gated or private, or Hugging Face did not say that it is open/);
    assert.doesNotMatch(words(tree), /accept terms/);
    assert.equal(elements(tree).filter((e) => e.props.type === 'checkbox').length, 0);
    assert.equal(download(tree).props.disabled, true);
    screen.unmount();
  });

  it('takes a new licence from a refusal and wants a new tick', async () => {
    const { screen, tree } = await opened({
      'POST /api/model-downloads': () => answer(409, { error: 'Read it again.', license: 'mit' }),
    });
    download(await tick(screen, tree)).props.onClick();
    const after = await screen.settle();
    assert.match(words(after), /Licence stated by the publisher: mit\./);
    assert.equal(download(after).props['aria-disabled'], true);
    assert.deepEqual(notices(after), ['m-Q4_K_M.gguf from org/a: Read it again.']);
    screen.unmount();
  });

  it('says it could not confirm a start that got no answer', async () => {
    const { screen, tree } = await opened({
      'POST /api/model-downloads': () => {
        throw new TypeError('network');
      },
    });
    download(await tick(screen, tree)).props.onClick();
    const said = notices(await screen.settle());
    assert.equal(said.length, 1);
    assert.match(said[0], /^Could not confirm/);
    screen.unmount();
  });

  it('drops the files of a repository asked for earlier', async () => {
    const first = held();
    standIn({
      'POST /api/model-downloads/search': () => ({ results: [found('org/a'), found('org/b')] }),
      'POST /api/model-downloads/files': (n) => (n === 0 ? first.promise : listing('org/b')),
    });
    const screen = mount(ModelDownloadsPanel);
    submit(await type(screen, 'gemma'));
    const tree = await screen.settle();
    const [a, b] = elements(tree).filter((e) => e.type === 'button' && words(e) === 'Show files');
    a.props.onClick();
    await screen.settle();
    b.props.onClick();
    await screen.settle();
    first.give(listing('org/a'));
    assert.equal(heading(await screen.settle()), 'org/b');
    screen.unmount();
  });

  it('drops the results of an earlier search', async () => {
    const first = held();
    standIn({
      'POST /api/model-downloads/search': (n) => (n === 0 ? first.promise : { results: [found('org/new')] }),
    });
    const screen = mount(ModelDownloadsPanel);
    submit(await type(screen, 'old'));
    await screen.settle();
    submit(await type(screen, 'new'));
    await screen.settle();
    first.give({ results: [found('org/old')] });
    const text = words(await screen.settle());
    assert.match(text, /org\/new/);
    assert.doesNotMatch(text, /org\/old/);
    screen.unmount();
  });

  it('leaves a paused download alone until it is asked', async () => {
    const sent = standIn({ 'GET /api/model-downloads': () => ({ downloads: [row({ state: 'paused' })] }) });
    const screen = mount(ModelDownloadsPanel);
    const tree = await screen.settle();
    button(tree, 'Resume');
    assert.deepEqual(sent.filter((r) => r.startsWith('POST')), []);
    screen.unmount();
  });

  /** Runs `work` with a clock the test moves. */
  async function clocked(work) {
    const real = Date.now;
    let now = 1000;
    Date.now = () => now;
    try {
      await work((ms) => (now += ms));
    } finally {
      Date.now = real;
    }
  }

  const rowsNow = (...rows) => ({ 'GET /api/model-downloads': () => ({ downloads: rows }) });
  const removeButton = (tree) =>
    find(tree, (e) => e.type === 'button' && /^(Cancel download|Confirm:|Remove from)/.test(e.props['aria-label'] ?? ''));
  const press = async (screen, detail = 1) => {
    removeButton(await screen.settle()).props.onClick({ detail });
    return screen.settle();
  };

  it('deletes a partial file only on a later, single press', () =>
    clocked(async (pass) => {
      const sent = standIn({ ...rowsNow(row({ state: 'paused' })), 'DELETE /api/model-downloads/a': () => ({ removed: 'a' }) });
      const screen = mount(ModelDownloadsPanel);
      const deleted = () => sent.includes('DELETE /api/model-downloads/a');
      assert.equal(words(removeButton(await press(screen))), 'Confirm: cancel and delete the partial file');
      // A double click, however slow the system counts it.
      pass(100);
      await press(screen, 2);
      pass(1000);
      await press(screen, 2);
      assert.equal(deleted(), false);
      screen.unmount();

      const again = mount(ModelDownloadsPanel);
      await press(again, 0);
      pass(100);
      await press(again, 0);
      assert.equal(deleted(), false);
      pass(600);
      await press(again);
      assert.equal(deleted(), true);
      again.unmount();
    }));

  it('takes a held key as one press', async () => {
    standIn(rowsNow(row({ state: 'paused' })));
    const screen = mount(ModelDownloadsPanel);
    const { onKeyDown } = removeButton(await screen.settle()).props;
    let stopped = 0;
    onKeyDown({ repeat: false, preventDefault: () => stopped++ });
    onKeyDown({ repeat: true, preventDefault: () => stopped++ });
    assert.equal(stopped, 1);
    screen.unmount();
  });

  it('calls a row with nothing kept a row to remove from the list', async () => {
    standIn(rowsNow(row({ state: 'failed', bytes_done: 0, reason: 'No.' })));
    const screen = mount(ModelDownloadsPanel);
    assert.equal(words(removeButton(await screen.settle())), 'Remove from the list');
    assert.equal(words(removeButton(await press(screen))), 'Confirm: remove from the list');
    screen.unmount();
  });

  it('pauses with the cancel route and deletes nothing', async () => {
    const sent = standIn({ ...rowsNow(row()), 'POST /api/model-downloads/a/cancel': () => ({ id: 'a' }) });
    const screen = mount(ModelDownloadsPanel);
    button(await screen.settle(), 'Pause').props.onClick({ detail: 1 });
    await screen.settle();
    assert.deepEqual(sent.filter((r) => !r.startsWith('GET')), ['POST /api/model-downloads/a/cancel']);
    screen.unmount();
  });

  it('cancels a running row: stop, and delete once it has stopped', () =>
    clocked(async (pass) => {
      let current = row();
      const sent = standIn({
        'GET /api/model-downloads': () => ({ downloads: [current] }),
        // It has stopped by the time the list is read again.
        'POST /api/model-downloads/a/cancel': () => {
          current = row({ state: 'cancelled' });
          return answer(202, { status: 'Cancelling.' });
        },
        'DELETE /api/model-downloads/a': () => ({ removed: 'a' }),
      });
      const screen = mount(ModelDownloadsPanel);
      await press(screen);
      pass(700);
      const tree = await press(screen);
      assert.match(notices(tree)[0], /^Still stopping/);
      assert.equal(sent.includes('DELETE /api/model-downloads/a'), false);
      await press(screen);
      pass(700);
      await press(screen);
      assert.equal(sent.includes('DELETE /api/model-downloads/a'), true);
      screen.unmount();
    }));

  it('stops a running row and then deletes it when the stop is done at once', () =>
    clocked(async (pass) => {
      const sent = standIn({
        ...rowsNow(row()),
        'POST /api/model-downloads/a/cancel': () => ({ id: 'a' }),
        'DELETE /api/model-downloads/a': () => ({ removed: 'a' }),
      });
      const screen = mount(ModelDownloadsPanel);
      await press(screen);
      pass(700);
      await press(screen);
      assert.deepEqual(sent.filter((r) => !r.startsWith('GET')), ['POST /api/model-downloads/a/cancel', 'DELETE /api/model-downloads/a']);
      screen.unmount();
    }));

  it('does not resume under Local Only', async () => {
    let on = false;
    const sent = standIn({ ...rowsNow(row({ state: 'paused' })), 'GET /api/settings/local-only': () => ({ enabled: on, airplane: false }) });
    const screen = mount(ModelDownloadsPanel);
    const tree = await screen.settle();
    on = true;
    button(tree, 'Resume').props.onClick({ detail: 1 });
    assert.equal(button(await screen.settle(), 'Resume').props.disabled, true);
    assert.deepEqual(sent.filter((r) => r.startsWith('POST')), []);
    screen.unmount();
  });

  it('waits for a resume as long as it takes, says so, and takes no second press', async () => {
    const slow = held();
    const sent = standIn({ ...rowsNow(row({ state: 'paused' })), 'POST /api/model-downloads/a/resume': () => slow.promise });
    let signal = 'none';
    const real = globalThis.fetch;
    globalThis.fetch = (url, init) => {
      if (url.endsWith('/resume')) signal = init.signal;
      return real(url, init);
    };
    const screen = mount(ModelDownloadsPanel);
    button(await screen.settle(), 'Resume').props.onClick({ detail: 1 });
    const tree = await screen.settle();
    assert.equal(signal, undefined);
    assert.match(words(tree), /Keep this page open\./);
    const resume = button(tree, 'Resume');
    assert.equal(resume.props['aria-disabled'], true);
    assert.equal(resume.props.disabled, false);
    resume.props.onClick({ detail: 1 });
    await screen.settle();
    assert.equal(sent.filter((r) => r.endsWith('/resume')).length, 1);
    slow.give({ id: 'a' });
    assert.doesNotMatch(words(await screen.settle()), /Keep this page open/);
    screen.unmount();
  });

  it('says it is asking until a start is answered', async () => {
    const slow = held();
    const { screen, tree } = await opened({ 'POST /api/model-downloads': () => slow.promise });
    download(await tick(screen, tree)).props.onClick();
    assert.match(words(await screen.settle()), /Asking Hugging Face about this file…/);
    slow.give({ id: 'a' });
    const after = await screen.settle();
    assert.doesNotMatch(words(after), /Asking Hugging Face/);
    assert.match(notices(after)[0], /m-Q4_K_M\.gguf started/);
    screen.unmount();
  });

  const showButtons = (tree) => elements(tree).filter((e) => e.type === 'button' && words(e) === 'Show files');
  const refused = 'm-Q4_K_M.gguf from org/a: No.';

  it('shows a refused start anywhere, and keeps its licence and tick with its repository', async () => {
    const slow = held();
    const { screen, tree } = await opened({
      'POST /api/model-downloads/search': () => ({ results: [found('org/a'), found('org/b')] }),
      'POST /api/model-downloads/files': (n) => (n === 0 ? listing('org/a') : listing('org/b')),
      'POST /api/model-downloads': () => slow.promise,
    });
    download(await tick(screen, tree)).props.onClick();
    button(await screen.settle(), 'Back to the results').props.onClick();
    showButtons(await screen.settle())[1].props.onClick();
    await tick(screen, await screen.settle());
    slow.give(answer(409, { error: 'No.', license: 'mit' }));
    const other = await screen.settle();
    assert.deepEqual(notices(other), [refused]);
    assert.equal(find(other, (e) => e.props.type === 'checkbox').props.checked, true);
    assert.doesNotMatch(words(other), /mit/);
    button(other, 'Back to the results').props.onClick();
    assert.deepEqual(notices(await screen.settle()), [refused]);
    screen.unmount();
  });

  it('drops a refused start at the next search, "Show files" or start', async () => {
    for (const next of ['search', 'files', 'start']) {
      const slow = held();
      const { screen, tree } = await opened({
        'POST /api/model-downloads': (n) => (n === 0 ? answer(409, { error: 'No.' }) : slow.promise),
        'POST /api/model-downloads/search': (n) => (n === 0 ? { results: [found('org/a')] } : slow.promise),
        'POST /api/model-downloads/files': (n) => (n === 0 ? listing('org/a') : slow.promise),
      });
      download(await tick(screen, tree)).props.onClick();
      let now = await screen.settle();
      assert.deepEqual(notices(now), [refused]);
      if (next === 'search') submit(await type(screen, 'other'));
      if (next === 'files') {
        button(now, 'Back to the results').props.onClick();
        showButtons(await screen.settle())[0].props.onClick();
      }
      if (next === 'start') download(await tick(screen, now)).props.onClick();
      now = await screen.settle();
      assert.deepEqual(notices(now), [], next);
      screen.unmount();
    }
  });

  it('takes the second half of a double click on Pause or Resume as nothing', async () => {
    for (const [name, state, route] of [['Pause', 'downloading', 'cancel'], ['Resume', 'paused', 'resume']]) {
      const sent = standIn({ ...rowsNow(row({ state })), [`POST /api/model-downloads/a/${route}`]: () => ({ id: 'a' }) });
      const screen = mount(ModelDownloadsPanel);
      const control = button(await screen.settle(), name);
      control.props.onClick({ detail: 2 });
      await screen.settle();
      assert.deepEqual(sent.filter((r) => r.startsWith('POST')), [], name);
      let stopped = 0;
      control.props.onKeyDown({ repeat: false, preventDefault: () => stopped++ });
      control.props.onKeyDown({ repeat: true, preventDefault: () => stopped++ });
      assert.equal(stopped, 1, name);
      screen.unmount();
    }
  });

  it('sends nothing for a held Enter in the search field', async () => {
    standIn();
    const screen = mount(ModelDownloadsPanel);
    const { onKeyDown } = find(await screen.settle(), (e) => e.props.id === 'model-search').props;
    const stopped = [];
    for (const [key, repeat] of [['Enter', false], ['Enter', true], ['a', true]]) {
      onKeyDown({ key, repeat, preventDefault: () => stopped.push(`${key} ${repeat}`) });
    }
    assert.deepEqual(stopped, ['Enter true']);
    screen.unmount();
  });

  it('stops a check that is still waiting, and says so', async () => {
    const slow = held();
    const sent = standIn({
      ...rowsNow(row({ state: 'paused' })),
      'POST /api/model-downloads/a/resume': () => slow.promise,
      'POST /api/model-downloads/a/cancel': () => ({ id: 'a' }),
    });
    const screen = mount(ModelDownloadsPanel);
    button(await screen.settle(), 'Resume').props.onClick({ detail: 1 });
    const tree = await screen.settle();
    assert.match(words(tree), /Waiting for TOOL\. If it has to check the whole file, this takes minutes\. Keep this page open\./);
    const stop = button(tree, 'Stop checking');
    stop.props.onClick({ detail: 2 });
    await screen.settle();
    assert.equal(sent.includes('POST /api/model-downloads/a/cancel'), false);
    stop.props.onClick({ detail: 1 });
    await screen.settle();
    assert.equal(sent.includes('POST /api/model-downloads/a/cancel'), true);
    slow.give(answer(409, { error: 'Cancelled.' }));
    const after = await screen.settle();
    assert.deepEqual(notices(after), ['Stopped checking m-Q4_K_M.gguf.']);
    assert.throws(() => button(after, 'Stop checking'));
    screen.unmount();
  });

  it('puts the keyboard back on the repository after "Back to the results"', async () => {
    const { screen, tree } = await opened({
      'POST /api/model-downloads/search': () => ({ results: [found('org/b'), found('org/a')] }),
    });
    button(tree, 'Back to the results').props.onClick();
    const [b, a] = showButtons(await screen.settle());
    assert.equal(b.props.ref, undefined);
    let focused = false;
    a.props.ref({ focus: () => (focused = true) });
    assert.equal(focused, true);
    // A new search does not move the keyboard.
    submit(await type(screen, 'other'));
    assert.deepEqual(showButtons(await screen.settle()).map((e) => e.props.ref), [undefined, undefined]);
    screen.unmount();
  });

  it('keeps the keyboard on the row after Pause and Resume', async () => {
    for (const [name, state, route] of [['Pause', 'downloading', 'cancel'], ['Resume', 'paused', 'resume']]) {
      standIn({ ...rowsNow(row({ state })), [`POST /api/model-downloads/a/${route}`]: () => ({ id: 'a' }) });
      const screen = mount(ModelDownloadsPanel);
      const tree = await screen.settle();
      const title = find(tree, (e) => e.type === 'strong');
      assert.equal(title.props.tabIndex, -1);
      let focused = 0;
      title.props.ref({ focus: () => focused++ });
      button(tree, name).props.onClick({ detail: 1 });
      await screen.settle();
      assert.equal(focused, 1, name);
      screen.unmount();
    }
  });

  it('puts the keyboard on the list heading when a row is deleted', () =>
    clocked(async (pass) => {
      standIn({ ...rowsNow(row({ state: 'paused' })), 'DELETE /api/model-downloads/a': () => ({ removed: 'a' }) });
      const screen = mount(ModelDownloadsPanel);
      const title = find(await screen.settle(), (e) => e.type === 'h4' && words(e) === 'Your downloads');
      assert.equal(title.props.tabIndex, -1);
      let focused = 0;
      title.props.ref.current = { focus: () => focused++ };
      await press(screen);
      pass(700);
      await press(screen);
      assert.equal(focused, 1);
      screen.unmount();
    }));
  it('sends nothing for a second press while the answer is pending', async () => {
    const searched = held();
    const listed = held();
    const sent = standIn({
      'POST /api/model-downloads/search': (n) => (n === 0 ? { results: [found('org/a')] } : searched.promise),
      'POST /api/model-downloads/files': () => listed.promise,
    });
    const count = (end) => sent.filter((r) => r.endsWith(end)).length;
    const screen = mount(ModelDownloadsPanel);
    submit(await type(screen, 'one'));
    await screen.settle();
    const tree = await type(screen, 'two');
    submit(tree);
    // Again once the first is on its way.
    submit(await screen.settle());
    await screen.settle();
    assert.equal(count('/search'), 2);
    const show = button(await screen.settle(), 'Show files');
    show.props.onClick();
    button(await screen.settle(), 'Show files').props.onClick();
    await screen.settle();
    assert.equal(count('/files'), 1);
    // The repository asked for is newer than the pending search.
    listed.give(listing('org/a'));
    await screen.settle();
    searched.give({ results: [found('org/late')] });
    assert.equal(heading(await screen.settle()), 'org/a');
    screen.unmount();
  });

  it('sends only the newer request when Local Only was slow to read', async () => {
    for (const kind of ['search', 'files']) {
      const slow = held();
      let hold = false;
      const bodies = [];
      standIn({
        'GET /api/settings/local-only': () => {
          if (!hold) return { enabled: false, airplane: false };
          hold = false;
          return slow.promise;
        },
        'POST /api/model-downloads/search': () => ({ results: [found('org/a'), found('org/b')] }),
        'POST /api/model-downloads/files': () => listing('org/b'),
      });
      const real = globalThis.fetch;
      globalThis.fetch = (url, init) => {
        if (url.endsWith(`/${kind}`)) bodies.push(JSON.parse(init.body));
        return real(url, init);
      };
      const screen = mount(ModelDownloadsPanel);
      if (kind === 'search') {
        const tree = await type(screen, 'old');
        hold = true;
        submit(tree);
        submit(await type(screen, 'new'));
        await screen.settle();
        slow.give({ enabled: false, airplane: false });
        await screen.settle();
        assert.deepEqual(bodies, [{ text: 'new' }]);
      } else {
        submit(await type(screen, 'x'));
        const [a, b] = elements(await screen.settle()).filter((e) => e.type === 'button' && words(e) === 'Show files');
        hold = true;
        a.props.onClick();
        b.props.onClick();
        await screen.settle();
        slow.give({ enabled: false, airplane: false });
        await screen.settle();
        assert.deepEqual(bodies, [{ repo: 'org/b' }]);
      }
      screen.unmount();
    }
  });

  it('puts the keyboard on the repository heading', async () => {
    const { screen, tree } = await opened();
    const title = find(tree, (e) => e.type === 'h4');
    assert.equal(title.props.tabIndex, -1);
    let focused = false;
    title.props.ref({ focus: () => (focused = true) });
    assert.equal(focused, true);
    screen.unmount();
  });

  it('reads Local Only again when the window comes back', async () => {
    let on = true;
    let back;
    const real = globalThis.window.addEventListener;
    globalThis.window.addEventListener = (name, run) => name === 'focus' && (back = run);
    try {
      standIn({ 'GET /api/settings/local-only': () => ({ enabled: on, airplane: false }) });
      const screen = mount(ModelDownloadsPanel);
      assert.match(words(await screen.settle()), /Local Only is on/);
      on = false;
      back();
      assert.doesNotMatch(words(await screen.settle()), /Local Only is on/);
      screen.unmount();
    } finally {
      globalThis.window.addEventListener = real;
    }
  });

  it('says when a reason belongs to the time it stopped', async () => {
    standIn(rowsNow(row({ state: 'paused', reason: 'Local Only is on, so TOOL downloads nothing.' })));
    const screen = mount(ModelDownloadsPanel);
    assert.match(words(await screen.settle()), /When it stopped: Local Only is on/);
    screen.unmount();
  });

  it('says beside each file whether it fits, and a poor fit blocks and picks nothing', async () => {
    const poor = { file: 'm-Q4_K_M.gguf', size: 5e9, refused: null, fit: { badge: 'too_large', reason: 'About 99 GB needed.', memory: 'main', short_gb: null, parts: 1 } };
    const other = { file: 'n.gguf', size: null, refused: null };
    const { screen, sent, tree } = await opened({}, listing('org/a', { files: [poor, other] }));
    assert.match(words(tree), /Estimate: too large for the memory free now\. About 99 GB needed\./);
    assert.match(words(tree), /Whether it fits is not known\./);
    assert.equal(words(tree).split(FIT_NOTE).length, 2);
    // Nothing is ticked for the person, and the tick still opens the download.
    const ticked = await tick(screen, tree);
    assert.equal(download(ticked).props['aria-disabled'], false);
    assert.equal(sent.filter((r) => r === 'POST /api/model-downloads').length, 0);
    screen.unmount();
  });

  it('says nothing about fit where no file is listed', async () => {
    const { screen, tree } = await opened({}, listing('org/a', { files: [] }));
    assert.doesNotMatch(words(tree), /estimate/i);
    screen.unmount();
  });

  it('asks in other words where no licence is stated', async () => {
    const { screen, tree } = await opened({}, listing('org/a', { license: 'not stated' }));
    assert.match(words(tree), /I have seen that no licence is stated and want to download it anyway\./);
    assert.doesNotMatch(words(tree), /accept it for this download/);
    screen.unmount();
  });

  it('says where a finished file is started', async () => {
    standIn(rowsNow(row({ state: 'done' })));
    const screen = mount(ModelDownloadsPanel);
    assert.match(words(await screen.settle()), /Press Refresh lists in the panel above, then pick it there\./);
    screen.unmount();
  });

  describe('deleting a downloaded model', () => {
    const DELETE = 'DELETE /api/model-downloads/a/file';
    const done = (more = {}) => row({ state: 'done', size: 1_500_000_000, bytes_done: 1_500_000_000, ...more });
    const deleteButton = (tree) =>
      find(tree, (e) => e.type === 'button' && /^(Delete model file|Confirm: delete)/.test(e.props['aria-label'] ?? ''));
    const pressDelete = async (screen, detail = 1) => {
      deleteButton(await screen.settle()).props.onClick({ detail });
      return screen.settle();
    };
    /** Both steps. */
    const confirmed = async (more, pass) => {
      const sent = standIn(more);
      const screen = mount(ModelDownloadsPanel);
      await pressDelete(screen);
      pass(700);
      const tree = await pressDelete(screen);
      return { sent, screen, tree };
    };

    it('asks first, naming the file and its size, and deletes on a later single press', () =>
      clocked(async (pass) => {
        const sent = standIn({ ...rowsNow(done()), [DELETE]: () => ({ deleted: 'a', freed: 1_500_000_000 }) });
        const screen = mount(ModelDownloadsPanel);
        assert.doesNotMatch(words(await screen.settle()), /from this computer/);
        const asked = await pressDelete(screen);
        assert.match(words(asked), /Delete m-Q4_K_M\.gguf \(1\.50 GB\) from this computer\?/);
        assert.match(words(asked), /It can be downloaded again from Hugging Face, unless the publisher removes or closes it\./);
        assert.equal(words(deleteButton(asked)), 'Confirm: delete the file');
        pass(100);
        await pressDelete(screen, 2);
        pass(1000);
        await pressDelete(screen, 2);
        assert.equal(sent.includes(DELETE), false);
        await pressDelete(screen);
        assert.equal(sent.filter((r) => r === DELETE).length, 1);
        screen.unmount();
      }));

    it('says nothing of downloading again where the record cannot give it', () => {
      const changed = { reason: 'The file changed after it was checked. TOOL will not start it.' };
      for (const more of [{ revision: 'main' }, { revision: '' }, { repo: 'nowhere' }, changed]) {
        assert.doesNotMatch(deleteQuestion(done(more)), /again/, JSON.stringify(more));
        assert.match(deleteQuestion(done(more)), /^Delete m-Q4_K_M\.gguf \(1\.50 GB\) from this computer\?$/);
      }
    });

    it('takes the question back when the keyboard leaves the button', () =>
      clocked(async () => {
        standIn(rowsNow(done()));
        const screen = mount(ModelDownloadsPanel);
        deleteButton(await pressDelete(screen)).props.onBlur();
        assert.doesNotMatch(words(await screen.settle()), /from this computer/);
        screen.unmount();
      }));

    it('says Deleted and the freed space only once the gateway says so', () =>
      clocked(async (pass) => {
        const slow = held();
        let lists = 0;
        const { screen, tree } = await confirmed(
          { 'GET /api/model-downloads': () => ({ downloads: lists++ ? [] : [done()] }), [DELETE]: () => slow.promise },
          pass,
        );
        assert.deepEqual(notices(tree), []);
        slow.give({ deleted: 'a', freed: 1_400_000_000 });
        assert.deepEqual(notices(await screen.settle()), ['Deleted m-Q4_K_M.gguf. About 1.40 GB freed.']);
        assert.equal(lists, 2);
        screen.unmount();
      }));

    it('does not say Deleted for a file that was already gone', () =>
      clocked(async (pass) => {
        const { screen, tree } = await confirmed({ ...rowsNow(done()), [DELETE]: () => ({ deleted: 'a', freed: 0, gone: true }) }, pass);
        assert.deepEqual(notices(tree), ['The file was already gone. TOOL took it off this list.']);
        screen.unmount();
      }));

    it('takes the question back when the row becomes something else', () =>
      clocked(async () => {
        let paused = false;
        standIn({ 'GET /api/model-downloads': () => ({ downloads: [row({ state: paused ? 'paused' : 'downloading' })] }) });
        const screen = mount(ModelDownloadsPanel);
        removeButton(await screen.settle()).props.onClick({ detail: 1 });
        assert.match(words(removeButton(await screen.settle())), /^Confirm:/);
        paused = true;
        await new Promise((go) => setTimeout(go, 1800));
        assert.equal(words(removeButton(await screen.settle())), 'Cancel download');
        screen.unmount();
      }));

    it('does not take a question about cancelling as one about deleting', () =>
      clocked(async (pass) => {
        let finished = false;
        const sent = standIn({
          'GET /api/model-downloads': () => ({ downloads: [finished ? done() : row({ state: 'downloading' })] }),
          [DELETE]: () => ({ deleted: 'a', freed: 1 }),
        });
        const screen = mount(ModelDownloadsPanel);
        removeButton(await screen.settle()).props.onClick({ detail: 1 });
        assert.match(words(removeButton(await screen.settle())), /^Confirm:/);
        // It finishes: the list is read again while something is active.
        finished = true;
        await new Promise((go) => setTimeout(go, 1800));
        pass(700);
        const asked = await pressDelete(screen);
        assert.equal(sent.includes(DELETE), false);
        assert.equal(words(deleteButton(asked)), 'Confirm: delete the file');
        screen.unmount();
      }));

    it('says it could not confirm after a lost or odd answer, and reads the list again', () =>
      clocked(async (pass) => {
        for (const given of [answer(502, '<html>'), { removed: 'a' }, { deleted: 'b', freed: 5 }]) {
          const { sent, screen, tree } = await confirmed({ ...rowsNow(done()), [DELETE]: () => given }, pass);
          assert.deepEqual(notices(tree), ['Could not confirm that m-Q4_K_M.gguf was deleted.'], JSON.stringify(given));
          assert.equal(sent.filter((r) => r === 'GET /api/model-downloads').length, 2);
          screen.unmount();
        }
      }));

    it('shows the refusal in the words of the gateway', () =>
      clocked(async (pass) => {
        const said = 'The system did not let TOOL delete the file.';
        const { screen, tree } = await confirmed({ ...rowsNow(done()), [DELETE]: () => answer(409, { error: said }) }, pass);
        assert.deepEqual(notices(tree), [said]);
        screen.unmount();
      }));

    it('offers it only for a finished file that nothing is working on', async () => {
      for (const [more, offered] of [
        [{}, true],
        [{ reason: 'The file changed after it was checked. TOOL will not start it.' }, true],
        [{ reason: 'Downloaded. The check for the engine is still being prepared.' }, false],
        [{ reason: 'In use by another TOOL.' }, false],
        [{ state: 'paused' }, false],
        [{ state: 'downloading' }, false],
      ]) {
        standIn(rowsNow(done(more)));
        const screen = mount(ModelDownloadsPanel);
        const found = elements(await screen.settle()).some((e) => /^Delete model file/.test(e.props['aria-label'] ?? ''));
        assert.equal(found, offered, JSON.stringify(more));
        screen.unmount();
      }
    });

    it('offers it under Local Only too', async () => {
      standIn({ ...rowsNow(done()), 'GET /api/settings/local-only': () => ({ enabled: true, airplane: true }) });
      const screen = mount(ModelDownloadsPanel);
      const control = deleteButton(await screen.settle());
      assert.equal(!!control.props.disabled || !!control.props['aria-disabled'], false);
      screen.unmount();
    });
  });

  it('reads no more once the page is closed', async () => {
    const sent = standIn({ 'GET /api/model-downloads': () => ({ downloads: [row()] }) });
    const screen = mount(ModelDownloadsPanel);
    assert.match(words(await screen.settle()), /Closing this page does not stop a download\./);
    screen.unmount();
    const before = sent.length;
    await new Promise((done) => setTimeout(done, 1800));
    assert.equal(sent.length, before);
    assert.equal(sent.some((r) => r.startsWith('POST')), false);
  });
});
