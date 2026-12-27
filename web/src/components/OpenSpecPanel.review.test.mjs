// The change screen with a council review, on the real component (#86).

import assert from 'node:assert/strict';
import test from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { OpenSpecPanel } = await import('./OpenSpecPanel.tsx');

const change = { change_id: 'add-retry', session_id: 's', title: 'Add retry', state: 'proposed', content_sha256: 'now', approval_id: 'a', approved_by: null, created_at: '' };
const detail = { change, approval_status: 'approved', proposal_md: 'p', tasks_md: 't', current_content_sha256: 'now', unchanged_since_request: true };
const review = (status, more = {}) => ({ review_id: `r-${status}`, status, submission_sha256: 'now', blocking_reasons: [], notes: [], ...more });

const LIST = 'GET /api/council/sessions?openspec_change_id=add-retry';
const APPLY = 'POST /api/openspec/changes/add-retry/apply';

/** The screen with the change opened and `reviews` as what the gateway lists. */
async function opened(reviews, more = {}) {
  gateway({
    'GET /api/openspec/changes': () => ({ changes: [{ change, approval_status: 'approved' }] }),
    'GET /api/openspec/changes/add-retry': () => detail,
    [LIST]: () => ({ reviews }),
    ...more,
  });
  const view = mount(OpenSpecPanel, { activeSessionId: 's' });
  await view.settle();
  button(view.tree, 'add-retry').props.onClick();
  await view.settle();
  return view;
}

const has = (tree, label) => elements(tree).some((e) => e.type === 'button' && words(e).trim() === label);
const press = async (view, label) => {
  button(view.tree, label).props.onClick();
  await view.settle();
};

test('no review: the change can be marked as applied', async () => {
  const view = await opened([]);
  assert.ok(has(view.tree, 'Mark as applied (runs nothing)'));
  assert.ok(!words(view.tree).includes('Council review'));
});

test('an approving review is said and changes nothing', async () => {
  const view = await opened([review('approved')]);
  assert.ok(words(view.tree).includes('The council approved this text.'));
  assert.ok(has(view.tree, 'Mark as applied (runs nothing)'));
});

test('each result that did not approve is said and needs the step past it', async () => {
  for (const [status, said] of [
    ['not_approved', 'did not approve it'],
    ['running', 'is still running'],
    ['stopped', 'was stopped before it finished'],
    ['interrupted', 'result is unknown'],
  ]) {
    const view = await opened([review(status, { blocking_reasons: ['security: score 20 is below minimum 80'] })]);
    assert.ok(words(view.tree).includes(said), status);
    assert.equal(words(view.tree).includes('score 20'), status === 'not_approved' || status === 'stopped', status);
    assert.ok(!has(view.tree, 'Mark as applied (runs nothing)'), status);
    assert.ok(has(view.tree, 'Apply anyway…'), status);
  }
});

test('apply anyway names the review, after its sentence', async () => {
  let sent;
  const view = await opened([review('not_approved')]);
  const fetched = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    if (init?.method === 'POST') {
      sent = [url, JSON.parse(init.body)];
      return new Response('{}', { status: 200 });
    }
    return fetched(url, init);
  };
  await press(view, 'Apply anyway…');
  assert.equal(sent, undefined);
  assert.ok(words(view.tree).includes('the audit log records that you went past this review'));
  await press(view, 'Apply anyway');
  assert.deepEqual(sent, ['/api/openspec/changes/add-retry/apply', { apply_despite_review: 'r-not_approved' }]);
});

test('a lost answer is not called done', async () => {
  const view = await opened([review('not_approved')], { [APPLY]: () => Promise.reject(new TypeError('lost')) });
  await press(view, 'Apply anyway…');
  await press(view, 'Apply anyway');
  assert.ok(words(view.tree).includes('Could not confirm that it was done.'));
  assert.ok(!words(view.tree).includes('Marked as applied, past'));
});

test('a running review can be stopped, and a lost answer says so', async () => {
  const stop = 'POST /api/council/sessions/r-running/stop';
  let view = await opened([review('running')], { [stop]: () => ({ state: 'stopped' }) });
  await press(view, 'Stop the review');
  assert.ok(words(view.tree).includes('The review was stopped.'));

  view = await opened([review('running')], { [stop]: () => Promise.reject(new TypeError('lost')) });
  await press(view, 'Stop the review');
  assert.ok(words(view.tree).includes('Could not confirm that the review was stopped.'));
});

test('an earlier no of the same text is said beside a later approval', async () => {
  const earlier = 'An earlier review of this same text did not approve it.';
  let view = await opened([review('approved'), review('not_approved')]);
  assert.ok(words(view.tree).includes(earlier));
  assert.ok(has(view.tree, 'Mark as applied (runs nothing)'));
  view = await opened([review('approved'), review('not_approved', { submission_sha256: 'before' })]);
  assert.ok(!words(view.tree).includes(earlier));
});

test('going past a running review says it goes on', async () => {
  const goes = 'The review goes on and may still cost money.';
  let view = await opened([review('running')]);
  await press(view, 'Apply anyway…');
  assert.ok(words(view.tree).includes(goes));
  view = await opened([review('not_approved')]);
  await press(view, 'Apply anyway…');
  assert.ok(!words(view.tree).includes(goes));
});

test('a review that is not running here is not called stopping', async () => {
  const stop = 'POST /api/council/sessions/r-running/stop';
  const view = await opened([review('running')], { [stop]: () => ({ state: 'not_here' }) });
  await press(view, 'Stop the review');
  assert.ok(words(view.tree).includes("isn't running here"));
  assert.ok(!words(view.tree).includes('Asked the review to stop'));
});

test('a review of an earlier text is said as that and does not count', async () => {
  const view = await opened([review('not_approved', { submission_sha256: 'before' })]);
  assert.ok(words(view.tree).includes('review of an earlier text'));
  assert.ok(has(view.tree, 'Mark as applied (runs nothing)'));
});

test('reviews that cannot be read are unknown, not none', async () => {
  const view = await opened([], { [LIST]: () => answer(500, { error: 'no' }) });
  assert.ok(words(view.tree).includes('Could not read the council reviews of this change'));
  assert.ok(has(view.tree, 'Try again'));
});

// Starting a review from the screen (#345).

const START = 'POST /api/council/sessions';
const OTHER = { ...change, change_id: 'other', title: 'Other change' };
const otherDetail = { ...detail, change: OTHER };
const two = {
  'GET /api/openspec/changes': () => ({ changes: [{ change, approval_status: 'approved' }, { change: OTHER, approval_status: 'approved' }] }),
  'GET /api/openspec/changes/other': () => otherDetail,
  'GET /api/council/sessions?openspec_change_id=other': () => ({ reviews: [review('not_approved')] }),
};

/** Timers the screen sets, run by the test. */
function timers(t) {
  const real = [window.setTimeout, window.clearTimeout];
  const waiting = new Map();
  let next = 0;
  window.setTimeout = (fn) => (waiting.set(++next, fn), next);
  window.clearTimeout = (id) => waiting.delete(id);
  t.after(() => ([window.setTimeout, window.clearTimeout] = real));
  return async (view) => {
    const due = [...waiting.values()];
    waiting.clear();
    due.forEach((fn) => fn());
    await view.settle();
  };
}

const input = (view, label) => find(view.tree, (e) => e.props['aria-label'] === label);
async function type(view, label, value) {
  input(view, label).props.onChange({ target: { value } });
  await view.settle();
}
const paid = (view) => find(view.tree, (e) => e.type === 'input' && e.props.type === 'checkbox');
async function start(view) {
  for (const lens of ['Security', 'Architecture', 'Verification']) await type(view, `${lens} model`, `m-${lens}`);
  await press(view, 'Start review');
}

test('a review under way can be seen and stopped before the start request answers', async (t) => {
  const tick = timers(t);
  const answered = held();
  const running = [];
  let stops = 0;
  const view = await opened(running, {
    [START]: () => answered.promise,
    'POST /api/council/sessions/r-running/stop': () => ((stops += 1), { state: 'stopping' }),
  });
  await start(view);
  running.push(review('running'));
  await tick(view);
  assert.ok(words(view.tree).includes('is still running'));
  assert.equal(button(view.tree, 'Stop the review').props.disabled, false);
  assert.equal(button(view.tree, 'Refresh').props.disabled, false);
  assert.equal(button(view.tree, 'Review under way…').props.disabled, true);
  await press(view, 'Stop the review');
  assert.equal(stops, 1);
  answered.give({ status: 'stopped' });
  await view.settle();
  assert.equal(button(view.tree, 'Start review').props.disabled, false);
});

test('the result of a start stays with its own change', async (t) => {
  timers(t);
  const answered = held();
  const view = await opened([], { ...two, [LIST]: () => ({ reviews: [review('approved')] }), [START]: () => answered.promise });
  await start(view);
  await press(view, 'other');
  assert.equal(button(view.tree, 'Start review').props.disabled, false);
  answered.give({ status: 'approved' });
  await view.settle();
  assert.ok(words(view.tree).includes('add-retry: Council review finished: approved.'));
  assert.ok(words(view.tree).includes('did not approve it'));
  assert.ok(!words(view.tree).includes('The council approved this text.'));
  assert.ok(!has(view.tree, 'Mark as applied (runs nothing)'));
});

test('a late answer to a decision does not bring the change back over another one', async () => {
  const answered = held();
  const view = await opened([], {
    ...two,
    'POST /api/openspec/changes/add-retry/apply': () => answered.promise,
  });
  await press(view, 'Mark as applied (runs nothing)');
  await press(view, 'other');
  answered.give({});
  await view.settle();
  assert.ok(words(view.tree).includes('other: Other change'));
  assert.ok(!words(view.tree).includes('add-retry: Add retry'));
});

test('a start answer that cannot be read is not known, not finished', async (t) => {
  timers(t);
  const view = await opened([], { [START]: () => answer(201, 'what?') });
  await start(view);
  assert.ok(words(view.tree).includes('is not known'));
  assert.ok(!words(view.tree).includes('review finished'));
});

test('allow paid goes off after each start and for the next change', async (t) => {
  timers(t);
  const sent = [];
  const view = await opened([], { ...two, [START]: () => ({ status: 'approved' }) });
  const fetched = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (init?.method === 'POST') sent.push(JSON.parse(init.body));
    return fetched(url, init);
  };
  const allow = async () => {
    paid(view).props.onChange({ target: { checked: true } });
    await view.settle();
    assert.equal(paid(view).props.checked, true);
  };
  await allow();
  await start(view);
  assert.equal(sent[0].allow_paid, true);
  assert.equal(paid(view).props.checked, false);
  await allow();
  await press(view, 'other');
  assert.equal(paid(view).props.checked, false);
  // Also on the way back.
  await press(view, 'add-retry');
  await allow();
  await press(view, 'other');
  await press(view, 'add-retry');
  assert.equal(paid(view).props.checked, false);
  await allow();
  await press(view, 'Close');
  await press(view, 'other');
  assert.equal(paid(view).props.checked, false);
});

test('after a lost start answer, Refresh reads the open change and its reviews again', async (t) => {
  timers(t);
  const list = [];
  const view = await opened(list, { [START]: () => Promise.reject(new TypeError('lost')) });
  await start(view);
  assert.ok(words(view.tree).includes('add-retry: Could not confirm whether the council review started. Refresh to check.'));
  list.push(review('running'));
  assert.ok(!words(view.tree).includes('is still running'));
  await press(view, 'Refresh');
  assert.ok(words(view.tree).includes('is still running'));
});

test('each reviewer is shown with what the answer has, and the rest is not known', async () => {
  const votes = [
    { lens: 'security', provider: 'ollama', model_id: 'qwen3', model_answered: 'qwen3:8b', score: 91, cost_usd: 0, cost_label: 'free', rationale: 'Looks closed.', critical_blockers: ['no test'] },
    { lens: 'architecture', provider: 'openai', model_id: 'gpt', model_answered: null, score: null, cost_usd: null, cost_label: '', rationale: '', reason: 'The reviewer did not answer.', critical_blockers: [] },
  ];
  const view = await opened([review('not_approved', { votes, total_cost_usd: null })]);
  const said = words(view.tree);
  assert.ok(said.includes('Security: score 91 of 100'));
  assert.ok(said.includes('Asked for qwen3 (ollama). Answered by: qwen3:8b. Cost: $0.00 (free).'));
  assert.ok(said.includes('Looks closed.') && said.includes('no test'));
  assert.ok(said.includes('Architecture: score not known'));
  assert.ok(said.includes('Asked for gpt (openai). Answered by: not known. Cost: not known.'));
  assert.ok(said.includes('The reviewer did not answer.'));
  assert.ok(said.includes('Total cost: not known.'));
});

test('a review without votes says that scores, models and cost are not known', async () => {
  const view = await opened([review('interrupted')]);
  assert.ok(words(view.tree).includes('Scores, answering models and cost: not known.'));
});

test('an answer that comes late changes nothing that was asked for since', async (t) => {
  const tick = timers(t);
  const answered = held();
  const read = held();
  const detailLate = held();
  let hold = false;
  const view = await opened([], {
    ...two,
    // The second read is the one made while the request runs.
    [LIST]: (n) => (n === 1 ? read.promise : { reviews: n === 0 ? [] : [review('approved')] }),
    [START]: () => answered.promise,
    'GET /api/openspec/changes/add-retry': () => (hold ? detailLate.promise : detail),
  });
  await start(view);
  await tick(view);
  answered.give({ status: 'approved' });
  await view.settle();
  read.give({ reviews: [review('running')] });
  await view.settle();
  assert.ok(words(view.tree).includes('The council approved this text.'));
  assert.ok(!words(view.tree).includes('is still running'));
  hold = true;
  await press(view, 'add-retry');
  await press(view, 'other');
  detailLate.give(detail);
  await view.settle();
  assert.ok(words(view.tree).includes('other: Other change'));
  assert.ok(!words(view.tree).includes('add-retry: Add retry'));
});

// Answers that come back after the owner has moved on.

const APPROVE = 'POST /api/openspec/changes/add-retry/decide';
const waiting = { ...detail, approval_status: 'waiting' };
const listOf = (...changes) => () => ({ changes: changes.map((c) => ({ change: c, approval_status: 'approved' })) });

/** Records what is posted. */
function posted() {
  const sent = [];
  const fetched = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (init?.method === 'POST') sent.push(JSON.parse(init.body ?? 'null'));
    return fetched(url, init);
  };
  return sent;
}

test('allow paid ticked while the next change is read does not stay on for it', async (t) => {
  timers(t);
  const late = held();
  const view = await opened([], { ...two, 'GET /api/openspec/changes/other': () => late.promise, [START]: () => ({ status: 'approved' }) });
  const sent = posted();
  await press(view, 'other');
  paid(view).props.onChange({ target: { checked: true } });
  await view.settle();
  late.give(otherDetail);
  await view.settle();
  assert.ok(words(view.tree).includes('other: Other change'));
  assert.equal(paid(view).props.checked, false);
  assert.ok(!words(view.tree).includes('may incur charges'));
  await start(view);
  assert.equal(sent[0].openspec_change_id ?? sent[0].change_id, 'other');
  assert.notEqual(sent[0].allow_paid, true);
});

const NEW = { ...change, change_id: 'new-one', title: 'New one' };
async function fill(view) {
  for (const [start, value] of [['Short name', 'new-one'], ['Title', 'New one'], ['Proposal', 'why']]) {
    find(view.tree, (e) => e.props.placeholder?.startsWith(start)).props.onChange({ target: { value } });
    await view.settle();
  }
}

test('a late answer to create opens the new change only if the owner has not moved', async () => {
  for (const [moves, shown] of [
    [[], 'new-one: New one'],
    [['other'], 'other: Other change'],
    [['Close'], null],
    [['other', 'Close'], null],
  ]) {
    const answered = held();
    const view = await opened([], {
      ...two,
      'POST /api/openspec/changes': () => answered.promise,
      'GET /api/openspec/changes/new-one': () => ({ ...detail, change: NEW }),
    });
    await fill(view);
    await press(view, 'Create change');
    for (const move of moves) await press(view, move);
    answered.give({});
    await view.settle();
    const said = words(view.tree);
    assert.equal(said.includes('new-one: New one'), shown === 'new-one: New one', String(moves));
    if (shown) assert.ok(said.includes(shown), String(moves));
    else assert.ok(!has(view.tree, 'Close'), String(moves));
    assert.equal(said.includes('new-one: Change created. It is in the list below.'), moves.length > 0, String(moves));
    assert.equal(said.includes('new-one: Change created. Read it below'), moves.length === 0, String(moves));
  }
});

test('a late answer to a decision, an apply or a stop names its change', async () => {
  for (const [label, route, said, more] of [
    ['Approve this text', APPROVE, 'Approved.', { 'GET /api/openspec/changes/add-retry': () => waiting }],
    ['Deny', APPROVE, 'Denied.', { 'GET /api/openspec/changes/add-retry': () => waiting }],
    ['Mark as applied (runs nothing)', APPLY, 'Marked as applied. No tasks were run.', {}],
    ['Stop the review', 'POST /api/council/sessions/r-running/stop', 'The review was stopped.', { [LIST]: () => ({ reviews: [review('running')] }) }],
  ]) {
    for (const [given, expected] of [
      [{ state: 'stopped' }, said],
      [answer(409, { error: 'Refused here.' }), 'Refused here.'],
    ]) {
      const answered = held();
      const view = await opened([], { ...two, ...more, [route]: () => answered.promise });
      await press(view, label);
      await press(view, 'other');
      answered.give(given);
      await view.settle();
      assert.ok(words(view.tree).includes(`add-retry: ${expected}`), `${label}: ${words(view.tree)}`);
    }
  }
});

const THIRD = { ...change, change_id: 'third', title: 'Third change' };

test('a change that cannot be read leaves the one on screen chosen', async () => {
  const late = held();
  let reads = 0;
  const view = await opened([], {
    ...two,
    'GET /api/openspec/changes': listOf(change, OTHER, THIRD),
    'GET /api/openspec/changes/add-retry': () => ((reads += 1), waiting),
    'GET /api/openspec/changes/other': () => late.promise,
    'GET /api/openspec/changes/third': () => answer(500, { error: 'Cannot read it.' }),
    [APPROVE]: () => ({}),
  });
  await press(view, 'other');
  await press(view, 'third');
  late.give(otherDetail);
  await view.settle();
  assert.ok(words(view.tree).includes('add-retry: Add retry'));
  assert.ok(!words(view.tree).includes('other: Other change'));
  const before = reads;
  await press(view, 'Approve this text');
  assert.equal(reads, before + 1);
});

test('a decision while another change is being read still reads the one on screen', async () => {
  const late = held();
  let state = 'waiting';
  const view = await opened([], {
    ...two,
    'GET /api/openspec/changes/add-retry': () => ({ ...detail, approval_status: state }),
    'GET /api/openspec/changes/other': () => late.promise,
    [APPROVE]: () => ((state = 'approved'), {}),
  });
  await press(view, 'other');
  await press(view, 'Approve this text');
  assert.ok(!has(view.tree, 'Approve this text'));
  late.give(otherDetail);
  await view.settle();
  assert.ok(words(view.tree).includes('other: Other change'), 'the change asked for still opens');
});