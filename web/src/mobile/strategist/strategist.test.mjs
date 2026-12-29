import assert from 'node:assert/strict';
import { beforeEach, describe, it } from 'node:test';
import { elements, find, held, mount, words } from '../shell/testing/screenStand.mjs';
import { signedOut } from '../shell/reach.ts';

// The page being looked at again, and the timer of a running run.
let looks = [];
let timers = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && looks.push(run);
globalThis.window.addEventListener = (type, run) => type === 'focus' && looks.push(run);
globalThis.window.setTimeout = (run) => timers.push(run);
globalThis.window.clearTimeout = () => {};

const { default: StrategistScreen } = await import('./StrategistScreen.tsx');
const { forgetPresses, unsettled } = await import('./presses.ts');
// Returns to the page are a moment apart.
let clock = 0;
performance.now = () => clock;

const RUN = '/api/router/strategist/run';
const SMALL = { provider: 'ollama', model_id: 's', name: 'Small', paid: false, running: true, not_for_chat: null, allowed_by_privacy: true };
const PAID = { ...SMALL, provider: 'openai', model_id: 'p', name: 'Big', paid: true, running: false };
const STEP = { trial_id: 't1', strategist_model: 'Small', status: 'done', score: 0.5, score_source: 'model_stated', tokens_used: null, cost_usd: null, cost_confirmed: false, answer: 'a', wall_ms: null, created_at: '2026-12-27T10:00:00Z' };
const run = (state, more = {}) => ({
  run: { run_id: 'r', session_id: 'sess', state, why: 'The step limit was reached.', result: 'the answer', used_stronger: false, stronger_model: null },
  steps: [{ ...STEP, ...more }],
  session: null,
  limits: { max_usd: 0.5, max_steps: 8 },
});
const NONE = { run: null, steps: [], session: null, limits: { max_usd: 0.5, max_steps: 8 } };

let calls;
let signals;
let answers;
const lost = () => Promise.reject(new TypeError('gone'));
beforeEach(() => {
  forgetPresses();
  looks = [];
  timers = [];
  calls = [];
  signals = [];
  answers = {
    [`GET ${RUN}`]: () => NONE,
    'POST /api/model-picker': () => ({ entries: [SMALL, PAID], privacy_class: 'local_only', allow_paid: false }),
    'POST /api/model-picker/use': (body) => ({ provider: body.provider, model_id: body.model_id }),
    'GET /api/settings/local-only': () => ({ enabled: false, airplane: false }),
    [`POST ${RUN}`]: () => ({ run_id: 'r', state: 'running' }),
    [`POST ${RUN}/stop`]: () => ({ state: 'stopped' }),
  };
  globalThis.fetch = async (url, init) => {
    const [path, query] = String(url).split('?');
    const key = `${init?.method ?? 'GET'} ${path}`;
    const body = init?.body ? JSON.parse(init.body) : undefined;
    calls.push({ key, query, body });
    if (key === 'POST /api/model-picker') signals.push(init.signal);
    const given = await answers[key](body, query);
    return given instanceof Response ? given : new Response(JSON.stringify(given), { status: 200 });
  };
});
const posted = () => calls.filter((c) => c.key === `POST ${RUN}`);

async function open() {
  const view = mount(StrategistScreen);
  await view.settle();
  const p = {
    view,
    text: () => words(view.tree),
    by: (label) => find(view.tree, (e) => e.props['aria-label'] === label),
    button: (label) => elements(view.tree).find((e) => e.type === 'button' && words(e).trim() === label),
    async set(label, value) {
      p.by(label).props.onChange({ target: { value, checked: value } });
      await view.settle();
    },
    async press(label) {
      const b = p.button(label);
      assert.ok(b && !b.props.disabled, `${label} cannot be pressed: ${p.text()}`);
      b.props.onClick();
      await view.settle();
    },
    async ready(model = SMALL) {
      await p.set('Goal', 'a short poem');
      await p.set('Model', `${model.provider}\n${model.model_id}\n`);
    },
    off: (label) => p.button(label).props.disabled,
  };
  return p;
}

describe('repeat until done on the phone', () => {
  it('says which earlier step scored higher and can show its answer', async () => {
    const first = { ...STEP, trial_id: 't0', score: 0.8, answer: 'the first one' };
    // Newest first, as the gateway lists them.
    const ended = { ...run('ended'), steps: [STEP, first] };
    answers[`GET ${RUN}`] = () => ended;
    let p = await open();
    assert.doesNotMatch(p.text(), /scored higher|Show that answer/);
    p.view.unmount();
    ended.run.higher = { trial_id: 't0', score: 0.8, last_score: 0.5, measured: false };
    p = await open();
    assert.match(p.text(), /Step 1 scored higher \(0\.80\) than this last answer \(0\.50\)\./);
    const shown = elements(p.view.tree).filter((e) => e.type === 'details');
    assert.deepEqual(shown.map(words), ['Show that answerthe first one']);
    assert.match(p.text(), /the answer/);
    p.view.unmount();
  });

  it('sends nothing before the press, and one run for two presses', async () => {
    const p = await open();
    await p.ready();
    assert.deepEqual(calls.map((c) => c.key), [`GET ${RUN}`, 'POST /api/model-picker']);
    assert.equal(calls[1].body.privacy_class, 'local_only');
    assert.match(p.text(), /Closing this page does not stop a run\./);
    assert.doesNotMatch(p.text(), /without a better score/);
    assert.match(p.text(), /A run also ends after 60 minutes or 150,000 tokens\./);
    const slow = held();
    answers[`POST ${RUN}`] = () => slow.promise;
    const start = p.button('Start');
    start.props.onClick();
    start.props.onClick();
    await p.view.settle();
    assert.equal(posted().length, 1);
    assert.doesNotMatch(p.text(), /Start another one/);
    slow.give({ run_id: 'r', state: 'running' });
    await p.view.settle();
    const { start_id, session_id, ...body } = posted()[0].body;
    assert.match(start_id, /^.{8,}$/);
    assert.ok(session_id);
    assert.deepEqual(body, {
      goal: 'a short poem',
      target_score: 0.9,
      privacy_class: 'local_only',
      provider: 'ollama',
      model_id: 's',
      allow_paid: false,
      budget: { max_trials: 5, max_total_cost_usd: 0.1 },
      max_minutes: 60,
    });
    p.view.unmount();
  });

  it('takes no empty, zero or too large limit', async () => {
    const p = await open();
    await p.ready();
    for (const [label, values, said] of [
      ['Most steps (calls)', ['', '0', '1.5', '9'], /Enter a whole number of steps from 1 to 8\./],
      ['Most cost ($)', ['', '0', '-1', '0.6'], /Enter a cost above \$0 and at most \$0\.50\./],
    ]) {
      const before = p.by(label).props.value;
      for (const value of values) {
        await p.set(label, value);
        assert.equal(p.off('Start'), true, `${label} ${value}`);
        assert.match(p.text(), said);
      }
      await p.set(label, before);
    }
    assert.equal(p.off('Start'), false);
    p.view.unmount();
  });

  it('offers a paid model only while the switch is read as on, and ticks it for one run', async () => {
    for (const [allow_paid, said] of [
      [false, /Paid models are off in Settings, so none is offered\./],
      [undefined, /TOOL could not read whether paid models are allowed, so none is offered\./],
    ]) {
      answers['POST /api/model-picker'] = () => ({ entries: [SMALL, PAID], privacy_class: 'local_only', allow_paid });
      const p = await open();
      assert.doesNotMatch(p.text(), /Big/);
      assert.match(p.text(), said);
      p.view.unmount();
    }
    answers['POST /api/model-picker'] = () => ({ entries: [SMALL, PAID], privacy_class: 'api_ok', allow_paid: true });
    const p = await open();
    await p.set('What may be used', 'api_ok');
    await p.ready(PAID);
    assert.equal(p.by('Allow paid models for this run').props.checked, false);
    assert.equal(p.off('Start'), true);
    await p.set('Allow paid models for this run', true);
    await p.press('Start');
    assert.equal(posted()[0].body.allow_paid, true);
    assert.equal(p.by('Allow paid models for this run').props.checked, false);
    assert.equal(p.off('Start'), true);
    // A tick does not carry over to another choice.
    await p.set('Allow paid models for this run', true);
    await p.set('Model', 'ollama\ns\n');
    await p.set('Model', 'openai\np\n');
    assert.equal(p.by('Allow paid models for this run').props.checked, false);
    p.view.unmount();
  });

  it('names the switch that holds a run to this computer', async () => {
    for (const [lock, said] of [
      [{ enabled: true, source: 'airplane', airplane: true }, /Airplane Mode is on, so only models on this computer are used\./],
      [{ enabled: true, source: 'setting', airplane: false }, /The Local Only lock is on, so only models on this computer are used\./],
      [null, /TOOL could not tell whether Local Only or Airplane Mode is on/],
    ]) {
      answers['GET /api/settings/local-only'] = () => lock;
      const p = await open();
      assert.doesNotMatch(p.text(), /is on, so only|could not tell/);
      await p.set('What may be used', 'api_ok');
      assert.match(p.text(), said);
      p.view.unmount();
    }
  });

  it('asks before a second start after a lost answer, also after leaving the screen', async () => {
    answers[`POST ${RUN}`] = lost;
    let p = await open();
    await p.ready();
    await p.press('Start');
    assert.match(p.text(), /Could not confirm that the run started\. It may still be running\./);
    p.view.unmount();
    answers[`POST ${RUN}`] = () => ({ run_id: 'r', state: 'running' });
    p = await open();
    await p.ready();
    await p.press('Start');
    assert.equal(posted().length, 1);
    assert.match(p.text(), /The last start could not be confirmed and may still be running\. Start another one\?/);
    await p.press('Cancel');
    await p.press('Start');
    await p.press('Start another');
    assert.equal(posted().length, 2);
    p.view.unmount();
  });

  it('takes the run it finds as the answer to a lost start', async () => {
    answers[`POST ${RUN}`] = () => new Response('{}', { status: 500 });
    answers[`GET ${RUN}`] = (_, query) => (query ? run('ended') : NONE);
    const p = await open();
    await p.ready();
    await p.press('Start');
    assert.ok(calls.some((c) => c.query?.startsWith('start_id=')));
    assert.doesNotMatch(p.text(), /Could not confirm/);
    assert.match(p.text(), /the answer/);
    await p.press('Start');
    assert.equal(posted().length, 2);
    p.view.unmount();
  });

  it('shows a refusal in the gateway’s words, without asking before the next try', async () => {
    answers[`POST ${RUN}`] = () => new Response(JSON.stringify({ error: 'A strategist run is already going.' }), { status: 409 });
    const p = await open();
    await p.ready();
    await p.press('Start');
    assert.match(p.text(), /A strategist run is already going\./);
    await p.press('Start');
    assert.equal(posted().length, 2);
    p.view.unmount();
  });

  it('shows each step with model, cost and time, and how and why the run ended', async () => {
    answers[`GET ${RUN}`] = () => run('ended');
    let p = await open();
    for (const said of [/Small/, /cost not known/, /time not known/, /tokens not known/, /Ended\./, /The step limit was reached\./, /the answer/]) {
      assert.match(p.text(), said);
    }
    assert.equal(p.button('Stop'), undefined);
    p.view.unmount();
    answers[`GET ${RUN}`] = () => run('ended', { cost_usd: 0.002, cost_confirmed: true, wall_ms: 2500, tokens_used: 40 });
    p = await open();
    assert.match(p.text(), /40 tokens · \$0\.0020 · 2\.5 s/);
    p.view.unmount();
  });

  it('stops a running run by its session, and says when the stop is not confirmed', async () => {
    answers[`GET ${RUN}`] = () => run('running', { status: 'in_flight' });
    const p = await open();
    await p.ready();
    assert.equal(p.off('Start'), true);
    answers[`POST ${RUN}/stop`] = lost;
    await p.press('Stop');
    assert.deepEqual(calls.find((c) => c.key === `POST ${RUN}/stop`).body, { session_id: 'sess' });
    assert.match(p.text(), /Could not confirm the stop\. It may still be running\./);
    p.view.unmount();
  });

  it('does not offer a start while the state of the run cannot be read', async () => {
    answers[`GET ${RUN}`] = lost;
    const p = await open();
    await p.ready();
    assert.equal(p.off('Start'), true);
    assert.match(p.text(), /A run may still be going\./);
    answers[`GET ${RUN}`] = () => NONE;
    await p.press('Check again');
    assert.equal(p.off('Start'), false);
    // Also when it was read before.
    answers[`GET ${RUN}`] = lost;
    await lookAgain(p);
    await p.set('Model', 'ollama\ns\n');
    assert.equal(p.off('Start'), true);
    p.view.unmount();
  });

  const refusal = (status, error) => () => new Response(JSON.stringify({ error }), { status });
  /** The page is shown and comes to the front, which the browser says twice. */
  async function lookAgain(p) {
    clock += 1000;
    looks.forEach((run) => run());
    await p.view.settle();
  }
  const reading = (key) => calls.filter((c) => c.key === key).length;

  it('remembers a start from before it is sent, also when the screen is left', async () => {
    const slow = held();
    answers[`POST ${RUN}`] = () => slow.promise;
    let p = await open();
    await p.ready();
    await p.press('Start');
    p.view.unmount();
    p = await open();
    await p.ready();
    await p.press('Start');
    assert.equal(posted().length, 1);
    assert.match(p.text(), /Start another one\?/);
    slow.give({ run_id: 'r', state: 'running' });
    await p.view.settle();
    p.view.unmount();
  });

  it('keeps an older unconfirmed start when the next one is refused', async () => {
    answers[`POST ${RUN}`] = lost;
    const p = await open();
    await p.ready();
    await p.press('Start');
    const first = unsettled().map((u) => u.id);
    assert.equal(first.length, 1);
    for (const [route, said] of [
      [`POST ${RUN}`, 'A strategist run is already going.'],
      ['POST /api/model-picker/use', 'That model is gone.'],
    ]) {
      answers[route] = refusal(409, said);
      await p.press('Start');
      await p.press('Start another');
      assert.ok(p.text().includes(said));
      assert.match(p.text(), /may still be running/);
      assert.deepEqual(unsettled().map((u) => u.id), first);
    }
    p.view.unmount();
  });

  it('shows the run to a screen opened while its start was on the way', async () => {
    const slow = held();
    answers[`POST ${RUN}`] = () => slow.promise;
    let p = await open();
    await p.ready();
    await p.press('Start');
    p.view.unmount();
    p = await open();
    assert.equal(p.button('Stop'), undefined);
    answers[`GET ${RUN}`] = () => run('running');
    slow.give({ run_id: 'r', state: 'running' });
    await p.view.settle();
    assert.ok(p.button('Stop'));
    p.view.unmount();
  });

  it('shows a refusal that came while the screen was away once', async () => {
    const slow = held();
    answers[`POST ${RUN}`] = () => slow.promise;
    let p = await open();
    await p.ready();
    await p.press('Start');
    p.view.unmount();
    slow.give(new Response(JSON.stringify({ error: 'That was refused.' }), { status: 409 }));
    await p.view.settle();
    p = await open();
    assert.match(p.text(), /That was refused\./);
    p.view.unmount();
    p = await open();
    assert.doesNotMatch(p.text(), /That was refused\./);
    p.view.unmount();
  });

  it('keeps over a sign-out only that a sent start may still be running', async () => {
    const slow = held();
    answers[`POST ${RUN}`] = () => slow.promise;
    let p = await open();
    await p.ready();
    await p.press('Start');
    signedOut();
    await p.view.settle();
    assert.doesNotMatch(p.text(), /may still be running\.$|Could not confirm that the run started/);
    p.view.unmount();
    answers[`GET ${RUN}`] = lost;
    p = await open();
    assert.doesNotMatch(p.text(), /Could not confirm that the run started/);
    answers[`GET ${RUN}`] = () => NONE;
    await lookAgain(p);
    assert.match(p.text(), /Could not confirm that the run started\. It may still be running\./);
    assert.doesNotMatch(JSON.stringify(unsettled()), /a short poem/);
    slow.give({ run_id: 'r', state: 'running' });
    await p.view.settle();
    assert.equal(unsettled().length, 0);
    p.view.unmount();
  });

  it('sends nothing more after a sign-out during the check of the switches', async () => {
    const slow = held();
    answers['GET /api/settings/local-only'] = () => slow.promise;
    const p = await open();
    await p.ready();
    await p.press('Start');
    signedOut();
    slow.give({ enabled: false, airplane: false });
    await p.view.settle();
    assert.equal(reading('POST /api/model-picker/use'), 0);
    p.view.unmount();
  });

  it('gives the check of the model a time limit', async () => {
    let limit;
    const stand = globalThis.fetch;
    globalThis.fetch = (url, init) => {
      if (String(url) === '/api/model-picker/use') limit = init.signal;
      return stand(url, init);
    };
    const p = await open();
    await p.ready();
    await p.press('Start');
    assert.ok(limit instanceof AbortSignal);
    p.view.unmount();
  });

  it('shows all the refusals that waited, at once', async () => {
    const slow = [held(), held()];
    let n = 0;
    answers[`POST ${RUN}`] = () => slow[n++].promise;
    let p = await open();
    await p.ready();
    await p.press('Start');
    p.view.unmount();
    p = await open();
    await p.ready();
    await p.press('Start');
    await p.press('Start another');
    p.view.unmount();
    for (const [i, error] of ['First no.', 'Second no.'].entries()) {
      slow[i].give(new Response(JSON.stringify({ error }), { status: 409 }));
    }
    await p.view.settle();
    p = await open();
    assert.match(p.text(), /First no\. Second no\./);
    p.view.unmount();
  });

  it('says that a start is on its way, when asking before another', async () => {
    const slow = held();
    answers[`POST ${RUN}`] = () => slow.promise;
    let p = await open();
    await p.ready();
    await p.press('Start');
    p.view.unmount();
    p = await open();
    await p.ready();
    await p.press('Start');
    assert.match(p.text(), /A start is still on its way\. Start another one\?/);
    assert.doesNotMatch(p.text(), /could not be confirmed/);
    slow.give({ run_id: 'r', state: 'running' });
    await p.view.settle();
    p.view.unmount();
  });

  it('drops an unconfirmed start once a read by its id finds nothing after the longest run', async () => {
    // The run's own 60 minutes, and 5 more for a start that arrives late.
    const longest = 65 * 60_000;
    for (const [name, after, read, kept] of [
      ['just before', longest, null, 1],
      ['just after', longest + 1, null, 0],
      ['read failed', 1e9, lost, 1],
    ]) {
      forgetPresses();
      answers[`GET ${RUN}`] = () => NONE;
      answers[`POST ${RUN}`] = lost;
      const p = await open();
      await p.ready();
      await p.press('Start');
      if (read) answers[`GET ${RUN}`] = read;
      clock += after - 1000;
      await lookAgain(p);
      assert.equal(unsettled().length, kept, name);
      p.view.unmount();
    }
  });

  it('reads anew on each return, and gives the list read a time limit', async () => {
    const p = await open();
    const slow = held();
    answers[`GET ${RUN}`] = () => slow.promise;
    await lookAgain(p);
    answers[`GET ${RUN}`] = () => run('running');
    await lookAgain(p);
    assert.ok(p.button('Stop'));
    assert.ok(signals.length > 0 && signals.every((s) => s instanceof AbortSignal));
    p.view.unmount();
  });

  it('lets only the newest read of the run write the page', async () => {
    answers[`GET ${RUN}`] = () => run('running');
    const p = await open();
    const slow = held();
    answers[`GET ${RUN}`] = () => slow.promise;
    timers.at(-1)();
    await p.view.settle();
    answers[`GET ${RUN}`] = () => run('stopped');
    await p.press('Stop');
    assert.match(p.text(), /Stopped\./);
    slow.give(run('running'));
    await p.view.settle();
    assert.equal(p.button('Stop'), undefined);
    p.view.unmount();
  });

  it('keeps reading a running run after one read failed', async () => {
    answers[`GET ${RUN}`] = () => run('running');
    const p = await open();
    answers[`GET ${RUN}`] = lost;
    timers.at(-1)();
    await p.view.settle();
    const before = timers.length;
    answers[`GET ${RUN}`] = () => run('ended');
    timers.at(-1)();
    await p.view.settle();
    assert.ok(before >= 2);
    assert.match(p.text(), /Ended\./);
    p.view.unmount();
  });

  it('reads once on a return: the run, the list and the switches, with the tick cleared', async () => {
    answers['POST /api/model-picker'] = () => ({ entries: [SMALL, PAID], privacy_class: 'api_ok', allow_paid: true });
    const p = await open();
    await p.set('What may be used', 'api_ok');
    await p.ready(PAID);
    await p.set('Allow paid models for this run', true);
    const [runs, lists] = [reading(`GET ${RUN}`), reading('POST /api/model-picker')];
    await lookAgain(p);
    assert.equal(reading(`GET ${RUN}`), runs + 1);
    assert.equal(reading('POST /api/model-picker'), lists + 1);
    assert.equal(calls.filter((c) => c.key === 'POST /api/model-picker').at(-1).body.privacy_class, 'api_ok');
    assert.equal(p.by('Allow paid models for this run').props.checked, false);
    answers['POST /api/model-picker'] = () => ({ entries: [SMALL, PAID], privacy_class: 'local_only', allow_paid: false });
    answers['GET /api/settings/local-only'] = () => ({ enabled: true, source: 'airplane', airplane: true });
    await lookAgain(p);
    assert.match(p.text(), /Airplane Mode is on/);
    assert.match(p.text(), /Paid models are off in Settings/);
    p.view.unmount();
  });

  it('drops the tick on a sign-out', async () => {
    answers['POST /api/model-picker'] = () => ({ entries: [PAID], privacy_class: 'api_ok', allow_paid: true });
    const p = await open();
    await p.ready(PAID);
    await p.set('Allow paid models for this run', true);
    signedOut();
    await p.view.settle();
    await lookAgain(p);
    assert.equal(p.by('Allow paid models for this run').props.checked, false);
    p.view.unmount();
  });

  it('drops the failure of the list after a good read or another level', async () => {
    const good = answers['POST /api/model-picker'];
    for (const retry of [(p) => p.press('Read it again'), (p) => p.set('What may be used', 'api_ok')]) {
      answers['POST /api/model-picker'] = lost;
      const p = await open();
      assert.ok(p.button('Read it again'));
      answers['POST /api/model-picker'] = good;
      await retry(p);
      assert.equal(p.button('Read it again'), undefined);
      p.view.unmount();
    }
    // A failure said of one level is not left standing while another is read.
    answers['POST /api/model-picker'] = lost;
    const p = await open();
    answers['POST /api/model-picker'] = () => held().promise;
    await p.set('What may be used', 'api_ok');
    assert.equal(p.button('Read it again'), undefined);
    p.view.unmount();
  });

  it('sends after a press also when the screen is left, but not after a sign-out', async () => {
    for (const [leave, sent] of [[(p) => p.view.unmount(), 1], [() => signedOut(), 0]]) {
      calls = [];
      forgetPresses();
      const slow = held();
      answers['GET /api/settings/local-only'] = () => slow.promise;
      const p = await open();
      await p.ready();
      await p.press('Start');
      leave(p);
      slow.give({ enabled: false, airplane: false });
      await p.view.settle();
      assert.equal(posted().length, sent);
      p.view.unmount();
    }
  });

  it('stays on this computer when a switch cannot be read at the press', async () => {
    answers['POST /api/model-picker'] = () => ({ entries: [SMALL], privacy_class: 'api_ok', allow_paid: false });
    const p = await open();
    await p.set('What may be used', 'api_ok');
    await p.ready();
    answers['GET /api/settings/local-only'] = lost;
    await p.press('Start');
    assert.equal(posted()[0].body.privacy_class, 'local_only');
    assert.match(p.text(), /this run uses models on this computer only/);
    p.view.unmount();
  });

  it('starts nothing while the limits are not known', async () => {
    answers[`GET ${RUN}`] = () => ({ ...NONE, limits: null });
    const p = await open();
    await p.ready();
    assert.equal(p.off('Start'), true);
    assert.match(p.text(), /TOOL did not say the most a run may use, so none can be started\./);
    assert.doesNotMatch(p.text(), /from 1 to|at most/);
    p.view.unmount();
  });

  it('drops the words about a run that may go on once it has ended', async () => {
    answers[`GET ${RUN}`] = () => run('running');
    const p = await open();
    answers[`POST ${RUN}/stop`] = lost;
    await p.press('Stop');
    assert.match(p.text(), /It may still be running\./);
    answers[`GET ${RUN}`] = () => run('ended');
    await lookAgain(p);
    assert.doesNotMatch(p.text(), /may still be running/);
    p.view.unmount();
  });

  it('says after a lost answer that a paid run may be billed', async () => {
    answers['POST /api/model-picker'] = () => ({ entries: [SMALL, PAID], privacy_class: 'api_ok', allow_paid: true });
    for (const [model, billed] of [[SMALL, false], [PAID, true]]) {
      forgetPresses();
      answers[`POST ${RUN}`] = lost;
      const p = await open();
      await p.ready(model);
      if (model.paid) await p.set('Allow paid models for this run', true);
      await p.press('Start');
      assert.equal(/Paid calls may be billed\./.test(p.text()), billed);
      p.view.unmount();
    }
  });

  it('says why another run cannot be started', async () => {
    answers[`POST ${RUN}`] = lost;
    const p = await open();
    await p.ready();
    await p.press('Start');
    await p.press('Start');
    await p.set('Goal', '');
    assert.equal(p.off('Start another'), true);
    assert.match(p.text(), /Write a goal first\./);
    p.view.unmount();
  });

  it('gives a device that may not use it one plain sentence', async () => {
    answers[`GET ${RUN}`] = () => new Response('{}', { status: 403 });
    const p = await open();
    assert.equal(p.text(), 'This device may not do this.');
    p.view.unmount();
  });
});
