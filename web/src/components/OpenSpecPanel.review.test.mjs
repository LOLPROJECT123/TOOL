// The change screen with a council review, on the real component (#86).

import assert from 'node:assert/strict';
import test from 'node:test';
import { answer, button, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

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
