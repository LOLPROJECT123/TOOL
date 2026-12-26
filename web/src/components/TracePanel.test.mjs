// What the timing page says about where each turn came from.

import assert from 'node:assert/strict';
import test from 'node:test';
import { elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { Panel, TurnView } = await import('./TracePanel.tsx');

const span = (kind, more = {}) => ({
  span_id: `${kind}-${Math.random()}`, trace_id: 't', kind, status: 'ok', start_ns: 1_000_000, duration_ns: 5_000_000,
  provider: 'ollama', model_asked: 'qwen3', model_served: null, served_tracked: true, decline_category: null,
  input_tokens: null, output_tokens: null, ttft_ms: null, ttft_source: null, error_class: null, left_computer: false,
  origin: null, ...more,
});
const said = (spans) => words(TurnView({ spans, open: true }));
const summary = (spans) =>
  words(elements(TurnView({ spans, open: true })).find((e) => e.type === 'summary'));
const turnOf = (origin, more) => [span('turn', { origin, ...more }), span('model_call', { origin })];

test('each turn says where it came from', () => {
  const names = {
    chat: 'Chat reply', bot: 'Bot', side_question: 'Side question', improve_prompt: 'Improve prompt',
    decision: 'Decision helper', team: 'Team', cascade: 'Cascade', v1: 'Outside app (/v1)', compaction: 'Compact now',
  };
  for (const [origin, name] of Object.entries(names)) {
    assert.ok(summary(turnOf(origin)).startsWith(`${name} · `), origin);
  }
  // A row from before the origin was kept, and a word this page does not know.
  assert.ok(summary(turnOf(null)).startsWith('Chat reply · '));
  assert.ok(summary(turnOf('something new')).startsWith('Other · '));
  assert.ok(!said(turnOf('something new')).includes('something new'));
});

test('only a chat reply has a saving step', () => {
  assert.ok(said(turnOf('chat')).includes('Saving'));
  assert.ok(!said(turnOf('bot')).includes('Saving'));
});

test('a turn with several requests lists each of them', () => {
  const calls = ['one', 'two'].map((model_asked) => span('model_call', { origin: 'team', model_asked }));
  const text = said([span('turn', { origin: 'team', provider: null, model_asked: null }), ...calls]);
  assert.ok(text.includes('2 model requests'), text);
  assert.ok(text.includes('Model request 1: ollama · asked for one'), text);
  assert.ok(text.includes('Model request 2: ollama · asked for two'), text);
});

test('a finished turn does not give a failed request as its own reason', () => {
  const text = said(turnOf('cascade', { error_class: 'provider_declined' }));
  assert.ok(text.includes('a request inside it did not succeed'), text);
  assert.ok(!text.includes('no other model was asked'), text);
  const declined = said(turnOf('cascade', { status: 'declined', error_class: 'provider_declined' }));
  assert.ok(declined.includes('no other model was asked instead'), declined);
});

test('a finished turn says that the spending limit kept a request from being made', () => {
  const text = said(turnOf('cascade', { error_class: 'spend_refused' }));
  assert.ok(text.includes('a further request was not made: the spending limit refused it'), text);
});

test('a team whose second member declined says no other model was asked instead', () => {
  const turn = span('turn', { origin: 'team', status: 'declined', error_class: 'provider_declined', provider: null, model_asked: null });
  const calls = ['ok', 'declined'].map((status) => span('model_call', { origin: 'team', status }));
  const text = said([turn, ...calls]);
  assert.ok(text.includes('2 model requests · no other model was asked instead'), text);
});

test('a turn that asked no model says so', () => {
  const text = said([span('turn', { origin: 'compaction', provider: null, model_asked: null })]);
  assert.ok(text.includes('No model was asked'), text);
});

test('requests that belong to no chat are listed apart', async () => {
  gateway({
    'GET /api/trace/status': () => ({ enabled: true, spans: 4, max_spans: 20000, dropped: 0, declined: 0 }),
    'GET /api/trace/turns?session_id=s1': () => ({ turns: [turnOf('side_question')] }),
    'GET /api/trace/turns?session_id=': () => ({ turns: [turnOf('bot')] }),
  });
  const view = mount(Panel, { sessionId: 's1' });
  const tree = await view.settle();
  const turns = elements(tree).filter((e) => e.type === TurnView);
  assert.deepEqual(turns.map((e) => e.props.spans[0].origin), ['side_question', 'bot']);
  assert.ok(words(tree).includes('Outside any chat'));
  assert.equal(words(tree).split('Up to 20 are shown, newest first.').length, 3, words(tree));
  view.unmount();
});
