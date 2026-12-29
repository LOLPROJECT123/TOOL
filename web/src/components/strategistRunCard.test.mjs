// The "Repeat until done" card itself, with a stand-in gateway.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { button, elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The card also imports React itself, which the stand-in does not give.
const react = 'export default {}; export const { useState, useRef, useEffect } = globalThis.standInReact;';
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === 'react' ? { url: `data:text/javascript,${encodeURIComponent(react)}`, shortCircuit: true } : next(specifier, context),
});

const { StrategistRunCard } = await import('./StrategistRunCard.tsx');
const { modelKey, MODELS_FAILED, START_UNCONFIRMED, UNREACHABLE, VIEW_UNCONFIRMED } = await import('../strategistRun.ts');
const { STOP_FAILED } = await import('../stops.ts');

const json = (status, body) => new Response(JSON.stringify(body), { status });
const lost = () => {
  throw new TypeError('lost');
};

const model = (name, over) => ({
  provider: 'ollama', model_id: name, name, paid: false, running: true, not_for_chat: null, allowed_by_privacy: true, ...over,
});
const local = model('Small');
const paid = model('Big', { provider: 'openai', paid: true });
const other = model('Other', { provider: 'openai', paid: true });

const step = (over) => ({
  trial_id: 't1', strategist_model: 'Small', status: 'done', score: 0.95, score_source: 'model_stated',
  tokens_used: 10, cost_usd: 0, cost_confirmed: true, answer: 'Paris', ...over,
});
const runView = (run, more) => ({
  run: run && { run_id: 'r1', session_id: 's1', state: 'running', why: '', result: null, used_stronger: false, stronger_model: null, ...run },
  steps: [], session: null, limits: { max_usd: 0.5, max_steps: 8 }, ...more,
});

const sessionLeft = (over) => ({
  max_trials: 3, max_total_tokens: 1000, max_total_cost_usd: 0.1,
  used_trials: 1, used_tokens: 0, used_cost_usd: 0, halted: null, ...over,
});

/** A stand-in gateway: each route is a function that may be changed. */
function gateway(routes = {}) {
  const seen = [];
  const answers = {
    view: () => json(200, runView(null)),
    models: (body) => json(200, { entries: body.privacy_class === 'api_ok' ? [local, paid, other] : [local] }),
    use: (body) => json(200, { provider: body.provider, model_id: body.model_id, endpoint: null }),
    start: () => json(202, { run_id: 'r1' }),
    stop: () => json(200, { state: 'stopped' }),
    lock: () => json(200, { enabled: false, airplane: false }),
    ...routes,
  };
  globalThis.fetch = async (url, init) => {
    const body = init?.body ? JSON.parse(init.body) : undefined;
    const name = url === '/api/settings/local-only' ? 'lock' : url === '/api/model-picker' ? 'models' : url === '/api/model-picker/use' ? 'use'
      : url.endsWith('/stop') ? 'stop' : init?.method === 'POST' ? 'start' : 'view';
    seen.push({ name, body, url });
    return answers[name](body, url);
  };
  return { answers, seen, sent: (name) => seen.filter((s) => s.name === name) };
}

const labelled = (view, label) => find(view.tree, (e) => e.props['aria-label'] === label);
const change = async (view, label, value) => {
  labelled(view, label).props.onChange({ target: { value } });
  await view.settle();
};
// Closed after each test, failed or not: an open card would go on asking.
const opened = [];
test.afterEach(() => opened.splice(0).forEach((view) => view.unmount()));
const card = async () => {
  const view = mount(StrategistRunCard);
  opened.push(view);
  await view.settle();
  return view;
};
/** A goal and a model, so Start is on. */
const ready = async (view) => {
  await change(view, 'Goal', 'do it');
  await change(view, 'Model', modelKey(local));
};

test('nothing is preselected, only this computer is used, and Start is off until a model is chosen', async () => {
  const g = gateway();
  const view = await card();
  assert.equal(labelled(view, 'What may be used').props.value, 'local_only');
  assert.equal(labelled(view, 'Model').props.value, '');
  assert.equal(labelled(view, 'Stronger model, asked once').props.value, '');
  await change(view, 'Goal', 'do it');
  assert.equal(button(view.tree, 'Start').props.disabled, true);
  await change(view, 'Model', modelKey(local));
  assert.equal(button(view.tree, 'Start').props.disabled, false);
  assert.equal(g.sent('models')[0].body.privacy_class, 'local_only');
});

test('the same level goes with the list, the check and the start, and a model that no longer fits is cleared', async () => {
  const g = gateway();
  const view = await card();
  await change(view, 'Goal', 'do it');
  await change(view, 'What may be used', 'api_ok');
  await change(view, 'Model', modelKey(paid));
  await change(view, 'What may be used', 'local_only');
  assert.equal(labelled(view, 'Model').props.value, '');
  assert.match(words(view.tree), /Big is not available under Local Only, so it was cleared/);
  await change(view, 'What may be used', 'api_ok');
  await change(view, 'Model', modelKey(local));
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.equal(g.sent('use')[0].body.privacy_class, 'api_ok');
  assert.equal(g.sent('start')[0].body.privacy_class, 'api_ok');
});

test('permission for a paid model is taken back when another paid model is chosen', async () => {
  gateway();
  const view = await card();
  await change(view, 'Goal', 'do it');
  await change(view, 'What may be used', 'api_ok');
  await change(view, 'Model', modelKey(paid));
  const tick = () => find(view.tree, (e) => e.props.type === 'checkbox');
  tick().props.onChange({ target: { checked: true } });
  await view.settle();
  assert.equal(button(view.tree, 'Start').props.disabled, false);
  await change(view, 'Model', modelKey(other));
  assert.equal(tick().props.checked, false);
  assert.equal(button(view.tree, 'Start').props.disabled, true);
});

test('a start kept here because a switch is not known says the session stays so', async () => {
  const g = gateway();
  const view = await card();
  await change(view, 'What may be used', 'api_ok');
  await ready(view);
  g.answers.lock = () => json(500, {});
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.equal(g.sent('start')[0].body.privacy_class, 'local_only');
  assert.match(words(view.tree), /this goes to models on this computer only, and this session stays Local Only from now on\./);
});

test('two presses of Start before the page draws again start one run', async () => {
  const check = held();
  const g = gateway({ use: () => check.promise.then(() => json(200, { provider: 'ollama', model_id: 'Small' })) });
  const view = await card();
  await ready(view);
  const start = button(view.tree, 'Start').props.onClick;
  start();
  start();
  await view.settle();
  assert.equal(button(view.tree, 'Starting…').props.disabled, true);
  check.give();
  await view.settle();
  assert.equal(g.sent('start').length, 1);
});

test('a refused start shows the run that is going on', async () => {
  const g = gateway({ start: () => json(409, { error: 'A strategist run is already going. Stop it, or wait for it.' }) });
  const view = await card();
  await ready(view);
  g.answers.view = () => json(200, runView({ state: 'running' }));
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.match(words(view.tree), /already going/);
  assert.ok(button(view.tree, 'Stop'));
});

/** Runs `body` with the card's timers in the test's hand. */
async function withTimers(body) {
  const { setTimeout: set, clearTimeout: clear } = globalThis;
  const waiting = new Map();
  let next = 0;
  globalThis.setTimeout = (fn, ms) => (ms >= 1000 ? (waiting.set(++next, fn), next) : set(fn, ms));
  globalThis.clearTimeout = (id) => (waiting.delete(id) ? undefined : clear(id));
  const fire = () => {
    const due = [...waiting.values()];
    waiting.clear();
    due.forEach((fn) => void fn());
  };
  try {
    await body({ waiting, fire });
  } finally {
    globalThis.setTimeout = set;
    globalThis.clearTimeout = clear;
  }
}

test('the card asks again while a run goes, and not after it ended', async () => {
  await withTimers(async ({ waiting, fire }) => {
    const g = gateway({ view: () => json(200, runView({})) });
    const view = await card();
    assert.equal(waiting.size, 1);
    g.answers.view = () => json(200, runView({ state: 'ended' }));
    fire();
    await view.settle();
    assert.equal(waiting.size, 0);
  });
});

test('a card closed while it was asking sets no new timer', async () => {
  await withTimers(async ({ waiting, fire }) => {
    const answer = held();
    const g = gateway({ view: () => json(200, runView({})) });
    const view = await card();
    g.answers.view = () => answer.promise;
    fire();
    await view.settle();
    view.unmount();
    answer.give(json(200, runView({})));
    await view.settle();
    assert.equal(waiting.size, 0);
  });
});

test('a running run found on opening shows its steps and a Stop, and the card stops nothing by closing', async () => {
  const g = gateway({ view: () => json(200, runView({}, { steps: [step({ status: 'in_flight', score: null, tokens_used: null, score_source: 'in_flight', answer: null })] })) });
  const view = await card();
  assert.match(words(view.tree), /Running\./);
  assert.match(words(view.tree), /tokens unknown/);
  assert.ok(!words(view.tree).includes('can cost'), words(view.tree));
  assert.ok(button(view.tree, 'Stop'));
  view.unmount();
  assert.equal(g.sent('stop').length, 0);
});

test('Stop names the run’s session and the card shows the run as stopped', async () => {
  const g = gateway({ view: () => json(200, runView({})) });
  const view = await card();
  g.answers.view = () => json(200, runView({ state: 'stopped', why: 'Stopped by you.' }));
  button(view.tree, 'Stop').props.onClick();
  await view.settle();
  assert.equal(g.sent('stop')[0].body.session_id, 's1');
  assert.match(words(view.tree), /Stopped by you\./);
});

test('a lost Stop answer is said while the run goes, and goes away once it is over', async () => {
  await withTimers(async ({ fire }) => {
    const g = gateway({ view: () => json(200, runView({})), stop: lost });
    const view = await card();
    button(view.tree, 'Stop').props.onClick();
    await view.settle();
    assert.ok(words(view.tree).includes(STOP_FAILED), words(view.tree));
    assert.equal(button(view.tree, 'Stop').props.disabled, false);
    g.answers.view = () => json(200, runView({ state: 'stopped' }));
    fire();
    await view.settle();
    assert.match(words(view.tree), /Stopped\./);
    assert.ok(!words(view.tree).includes(STOP_FAILED), words(view.tree));
  });
});

test('a lost start answer is said, and not when the run is there after all', async () => {
  const g = gateway({ start: lost });
  const view = await card();
  await ready(view);
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.ok(words(view.tree).includes(START_UNCONFIRMED), words(view.tree));
  g.answers.start = (body) => {
    g.answers.view = () => json(200, runView({ session_id: body.session_id }));
    return lost();
  };
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.ok(!words(view.tree).includes(START_UNCONFIRMED), words(view.tree));
});

test('a lost start answer goes away when a later read shows the run', async () => {
  const g = gateway({ start: lost });
  const view = await card();
  await ready(view);
  let session;
  g.answers.start = (body) => {
    session = body.session_id;
    g.answers.view = lost;
    return lost();
  };
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.ok(words(view.tree).includes(START_UNCONFIRMED), words(view.tree));
  g.answers.view = () => json(200, runView({ session_id: session }));
  button(view.tree, 'Check again').props.onClick();
  await view.settle();
  assert.ok(!words(view.tree).includes(START_UNCONFIRMED), words(view.tree));
});

test('after a lost answer, Check again looks for the run of exactly that press', async () => {
  const g = gateway({ start: lost });
  const view = await card();
  await ready(view);
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  const id = g.sent('start')[0].body.start_id;
  assert.match(id, /^[0-9a-f]{32}$/);
  // Another run is the newest; the one of this press is not there.
  let mine = runView(null);
  g.answers.view = (_, url) => json(200, url.includes(`start_id=${id}`) ? mine : runView({ session_id: 'other' }));
  button(view.tree, 'Check again').props.onClick();
  await view.settle();
  assert.ok(words(view.tree).includes(START_UNCONFIRMED), words(view.tree));
  mine = runView({ session_id: 'mine' });
  button(view.tree, 'Check again').props.onClick();
  await view.settle();
  assert.ok(!words(view.tree).includes(START_UNCONFIRMED), words(view.tree));
});

test('each press of Start has its own id', async () => {
  const g = gateway();
  const view = await card();
  await ready(view);
  for (let i = 0; i < 2; i++) {
    button(view.tree, 'Start').props.onClick();
    await view.settle();
  }
  const [a, b] = g.sent('start').map((s) => s.body.start_id);
  assert.notEqual(a, b);
});

test('a gateway that cannot be reached is said in the card’s own words', async () => {
  gateway({ use: lost });
  const view = await card();
  await ready(view);
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.ok(words(view.tree).includes(UNREACHABLE), words(view.tree));
});

test('a state that cannot be read is not guessed, and can be read again', async () => {
  const g = gateway({ view: lost });
  const view = await card();
  await ready(view);
  assert.ok(words(view.tree).includes(VIEW_UNCONFIRMED), words(view.tree));
  assert.equal(button(view.tree, 'Start').props.disabled, true);
  g.answers.view = () => json(200, runView({ state: 'interrupted', why: 'This run did not finish.' }));
  button(view.tree, 'Check again').props.onClick();
  await view.settle();
  assert.match(words(view.tree), /Interrupted\./);
  assert.ok(!words(view.tree).includes(VIEW_UNCONFIRMED));
});

test('a list of models that failed is said and can be read again', async () => {
  const g = gateway({ models: () => json(500, {}) });
  const view = await card();
  assert.ok(words(view.tree).includes(MODELS_FAILED), words(view.tree));
  g.answers.models = () => json(200, { entries: [local] });
  button(view.tree, 'Read it again').props.onClick();
  await view.settle();
  assert.ok(!words(view.tree).includes(MODELS_FAILED));
  assert.ok(elements(view.tree).some((e) => e.props.value === modelKey(local)));
});

test('going on keeps the session and sends no limits of its own', async () => {
  const g = gateway({ view: () => json(200, runView({ state: 'stopped' }, { session: sessionLeft({}) })) });
  const view = await card();
  await ready(view);
  assert.match(words(view.tree), /2 of 3 steps/);
  // A model on this computer costs nothing, so no word about what is left to spend.
  assert.ok(!words(view.tree).includes('counts for a new Start'), words(view.tree));
  button(view.tree, 'Go on with the last run').props.onClick();
  await view.settle();
  const sent = g.sent('start')[0].body;
  assert.equal(sent.session_id, 's1');
  assert.equal(sent.budget, undefined);
});

test('the answer comes first, then the score as the model’s own estimate, and the stronger step is named', async () => {
  const steps = [step({ trial_id: 't2', strategist_model: 'Big' }), step({})];
  const run = { state: 'ended', why: 'Target score reached.', result: 'Paris', used_stronger: true, stronger_model: 'Big' };
  gateway({ view: () => json(200, runView(run, { steps })) });
  const view = await card();
  const text = words(view.tree);
  assert.ok(text.indexOf('AnswerParis') > 0 && text.indexOf('AnswerParis') < text.indexOf('Score 0.95'), text);
  assert.match(text, /Asked the stronger model: Big/);
});

test('a higher earlier step is said, with its answer to open, and the result stays', async () => {
  const steps = [step({ trial_id: 't2', score: 0.6, answer: 'Lyon' }), step({ score: 0.8 })];
  const higher = { trial_id: 't1', score: 0.8, last_score: 0.6, measured: false };
  gateway({ view: () => json(200, runView({ state: 'ended', result: 'Lyon', higher }, { steps })) });
  const view = await card();
  assert.match(words(view.tree), /AnswerLyon.*Step 1 scored higher \(0\.80\) than this last answer \(0\.60\)\./);
  const shown = elements(view.tree).filter((e) => e.type === 'details' && words(e).startsWith('Show that answer'));
  assert.deepEqual(shown.map(words), ['Show that answerParis']);
});

test('a run without the field says nothing of a higher step', async () => {
  const steps = [step({ trial_id: 't2', score: 0.6 }), step({ score: 0.8 })];
  gateway({ view: () => json(200, runView({ state: 'ended', result: 'Lyon' }, { steps })) });
  const view = await card();
  assert.doesNotMatch(words(view.tree), /scored higher|Show that answer/);
});

test('a run that ended with no answer says so', async () => {
  gateway({ view: () => json(200, runView({ state: 'ended', why: 'Step limit (1) reached.' }, { steps: [step({ answer: null })] })) });
  const view = await card();
  assert.match(words(view.tree), /This run has no readable answer\./);
  assert.match(words(view.tree), /Step limit \(1\) reached\./);
});

test('a run without an answer shows the last one there is, as from an earlier step', async () => {
  const steps = [step({ trial_id: 't2', answer: null, score: 0.1 }), step({ answer: 'Lyon', score: 0.7 })];
  gateway({ view: () => json(200, runView({ state: 'stopped' }, { steps })) });
  const view = await card();
  const text = words(view.tree);
  assert.match(text, /Answer from an earlier stepLyonScore 0\.70/);
  assert.ok(!text.includes('no readable answer'), text);
});

test('when going on is offered, the cost line speaks of what is left of the session', async () => {
  const session = sessionLeft({ used_cost_usd: 0.04 });
  gateway({ view: () => json(200, runView({ state: 'ended' }, { session })) });
  const view = await card();
  await change(view, 'What may be used', 'api_ok');
  await change(view, 'Model', modelKey(paid));
  const text = words(view.tree);
  assert.match(text, /At most \$0\.06 under the limits\./);
  assert.match(text, /"Most cost" counts for a new Start only\./);
});

test('going on with nothing known of the session sends the owner’s limits', async () => {
  const g = gateway({ view: () => json(200, runView({ state: 'interrupted' })) });
  const view = await card();
  await ready(view);
  button(view.tree, 'Go on with the last run').props.onClick();
  await view.settle();
  assert.deepEqual(g.sent('start')[0].body.budget, { max_trials: 5, max_total_cost_usd: 0.1 });
});

test('going on is offered while the session has something left, however the run ended', async () => {
  for (const [over, offered] of [
    [{}, true],
    [{ used_trials: 3 }, false],
    [{ used_cost_usd: 0.1 }, false],
    [{ used_tokens: 1000 }, false],
    [{ halted: 'Target score reached.' }, false],
  ]) {
    gateway({ view: () => json(200, runView({ state: 'ended' }, { session: sessionLeft(over) })) });
    const view = await card();
    const found = elements(view.tree).some((e) => e.type === 'button' && words(e) === 'Go on with the last run');
    assert.equal(found, offered, JSON.stringify(over));
  }
});

test('a lock that is on is named, and no model is called unavailable under the chosen level', async () => {
  const g = gateway();
  const view = await card();
  await change(view, 'What may be used', 'api_ok');
  await change(view, 'Model', modelKey(paid));
  g.answers.models = () =>
    json(200, { privacy_class: 'local_only', entries: [local, { ...paid, allowed_by_privacy: false }] });
  g.answers.lock = () => json(200, { enabled: true, source: 'settings', airplane: false });
  await change(view, 'What may be used', 'fleet');
  const text = words(view.tree);
  assert.match(text, /The Local Only lock is on, so only models on this computer are used\./);
  assert.match(text, /Big is not available under Local Only/);
  // With a lock that cannot be read, neither switch is blamed.
  g.answers.lock = () => json(500, {});
  await change(view, 'What may be used', 'self_hosted');
  assert.match(words(view.tree), /TOOL could not tell whether Local Only or Airplane Mode is on/);
  assert.doesNotMatch(words(view.tree), /The Local Only lock is on/);
});

test('the level cannot be changed while a start is on its way or a run is going', async () => {
  const check = held();
  const g = gateway({ use: () => check.promise.then(() => json(200, { provider: 'ollama', model_id: 'Small' })) });
  const view = await card();
  await ready(view);
  assert.ok(!labelled(view, 'What may be used').props.disabled);
  g.answers.start = () => {
    g.answers.view = () => json(200, runView({}));
    return json(202, { run_id: 'r1' });
  };
  button(view.tree, 'Start').props.onClick();
  await view.settle();
  assert.equal(labelled(view, 'What may be used').props.disabled, true);
  check.give();
  await view.settle();
  assert.equal(labelled(view, 'What may be used').props.disabled, true);
});

test('an answer with no list of models is a failed read, not a list of none', async () => {
  gateway({ models: () => json(200, {}) });
  const view = await card();
  assert.ok(words(view.tree).includes(MODELS_FAILED), words(view.tree));
});