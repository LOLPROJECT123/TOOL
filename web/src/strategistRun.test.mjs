import { test } from 'node:test';
import assert from 'node:assert/strict';
import { costLine, leftLine, scoreLine, stepCost, stepTokens, totals } from './strategistRun.ts';

const local = { provider: 'ollama', model_id: 'small', name: 'Small', paid: false };
const paid = { provider: 'openai', model_id: 'big', name: 'Big', paid: true };
const step = (over) => ({
  trial_id: 't',
  strategist_model: 'm',
  status: 'done',
  score: 0.5,
  score_source: 'model_stated',
  tokens_used: 100,
  cost_usd: 0.01,
  cost_confirmed: true,
  answer: 'a',
  ...over,
});

test('the line before Start names what can cost money and the most it can cost', () => {
  assert.match(costLine(undefined, undefined, 1, 0.5), /Choose a model/);
  assert.match(costLine(local, undefined, 1, 0.5), /not billed/);
  assert.equal(
    costLine(local, paid, 1, 0.5),
    'Can cost money: one question to Big. At most $0.50 under the limits.',
  );
  assert.match(costLine(paid, undefined, 0.2, 0.5), /every step with Big\. At most \$0\.20/);
});

test('going on says what is left of the last run’s limits', () => {
  const left = {
    max_trials: 5, max_total_tokens: 1000, max_total_cost_usd: 0.1,
    used_trials: 2, used_tokens: 0, used_cost_usd: 0.04, halted: null,
  };
  assert.match(leftLine(left, null), /3 of 5 steps and \$0\.06 of \$0\.10 left/);
  // Never more than the gateway's own limits allow.
  assert.match(leftLine(left, { max_steps: 4, max_usd: 0.05 }), /2 of 4 steps and \$0\.01 of \$0\.05 left/);
});

test('unknown tokens and cost are said, never shown as zero', () => {
  assert.equal(stepTokens(step({ tokens_used: null })), 'tokens unknown');
  assert.equal(stepCost(step({ cost_usd: null })), 'cost unknown');
  assert.match(stepCost(step({ cost_confirmed: false })), /may have been billed/);
  assert.equal(stepCost(step({ cost_confirmed: false, status: 'in_flight' })), '$0.0100 reserved');
  assert.equal(totals([step({ tokens_used: null, cost_usd: null })]), 'tokens unknown · cost unknown');
});

test('a total with an unknown part says at least', () => {
  assert.equal(totals([step({}), step({})]), '200 tokens · $0.0200');
  assert.equal(
    totals([step({}), step({ tokens_used: null, cost_usd: null })]),
    'at least 100 tokens · at least $0.0100',
  );
});

test('a score of the model is called its own estimate, a test result is a test result', () => {
  assert.equal(scoreLine(step({})), "Score 0.50, the model's own estimate.");
  assert.equal(scoreLine(step({ score_source: 'sandbox_passed', score: 1 })), 'The tests passed.');
  assert.equal(scoreLine(step({ score: null, score_source: 'unparseable_reply' })), 'No score.');
});
