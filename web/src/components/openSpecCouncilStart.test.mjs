import assert from 'node:assert/strict';
import test from 'node:test';
import {
  COUNCIL_LENSES,
  allowsEndpoint,
  buildCouncilStartPayload,
  councilStartStatusMessage,
  createDefaultCouncilDraft,
} from './openSpecCouncilStart.ts';

const ALLOWED_TOP_KEYS = new Set([
  'openspec_change_id',
  'reviewers',
  'privacy_class',
  'allow_paid',
  'budget',
]);
const ALLOWED_REVIEWER_KEYS = new Set(['provider', 'model_id', 'endpoint']);
const ALLOWED_BUDGET_KEYS = new Set([
  'max_tokens_per_reviewer',
  'max_input_tokens_per_reviewer',
  'max_total_cost_usd',
  'ttl_secs',
]);

test('default draft matches the three locked lenses and safe local defaults', () => {
  const draft = createDefaultCouncilDraft();
  assert.deepEqual(
    COUNCIL_LENSES.map((l) => l.id),
    ['security', 'architecture', 'verification'],
  );
  assert.equal(draft.privacy_class, 'local_only');
  assert.equal(draft.allow_paid, false);
  assert.equal(draft.reviewers.length, 3);
  for (const r of draft.reviewers) {
    assert.equal(r.provider, 'ollama');
  }
});

test('valid local payload omits blank budget and blank endpoints with zero unknown keys', () => {
  const res = buildCouncilStartPayload('  rate-limit  ', {
    reviewers: [
      { provider: 'ollama', model_id: ' qwen3:8b ', endpoint: '  ' },
      { provider: 'llamacpp', model_id: 'llama', endpoint: ' http://127.0.0.1:8080/v1 ' },
      { provider: 'LMSTUDIO', model_id: 'gemma' },
    ],
  });

  assert.equal(res.ok, true);
  assert.deepEqual(res.payload, {
    openspec_change_id: 'rate-limit',
    reviewers: [
      { provider: 'ollama', model_id: 'qwen3:8b' },
      { provider: 'llamacpp', model_id: 'llama', endpoint: 'http://127.0.0.1:8080/v1' },
      { provider: 'lmstudio', model_id: 'gemma' },
    ],
    privacy_class: 'local_only',
    allow_paid: false,
  });
  assert.equal('budget' in res.payload, false);
  for (const k of Object.keys(res.payload)) {
    assert.ok(ALLOWED_TOP_KEYS.has(k), `unexpected top key: ${k}`);
  }
  for (const r of res.payload.reviewers) {
    for (const k of Object.keys(r)) {
      assert.ok(ALLOWED_REVIEWER_KEYS.has(k), `unexpected reviewer key: ${k}`);
    }
  }
});

test('explicit api_ok + allow_paid with valid budget fields', () => {
  const res = buildCouncilStartPayload('add-retry', {
    privacy_class: 'api_ok',
    allow_paid: true,
    reviewers: [
      { provider: 'claude', model_id: 'claude-sonnet-4-20250514' },
      { provider: 'openai', model_id: 'gpt-4o' },
      { provider: 'openai_compat', model_id: 'custom-model', endpoint: 'https://example.com/v1' },
    ],
    budget: {
      max_tokens_per_reviewer: '2048',
      max_input_tokens_per_reviewer: '8192',
      max_total_cost_usd: '0.25',
      ttl_secs: '600',
    },
  });

  assert.equal(res.ok, true);
  assert.equal(res.payload.privacy_class, 'api_ok');
  assert.equal(res.payload.allow_paid, true);
  assert.deepEqual(res.payload.budget, {
    max_tokens_per_reviewer: 2048,
    max_input_tokens_per_reviewer: 8192,
    max_total_cost_usd: 0.25,
    ttl_secs: 600,
  });
  for (const k of Object.keys(res.payload.budget)) {
    assert.ok(ALLOWED_BUDGET_KEYS.has(k), `unexpected budget key: ${k}`);
  }
});

test('endpoint refused on named third-party provider and required on openai_compat', () => {
  assert.equal(allowsEndpoint('ollama'), true);
  assert.equal(allowsEndpoint('openai_compat'), true);
  assert.equal(allowsEndpoint('claude'), false);
  assert.equal(allowsEndpoint('openai'), false);

  const cloudEndpoint = buildCouncilStartPayload('add-retry', {
    reviewers: [
      { provider: 'claude', model_id: 'claude-sonnet-4-20250514', endpoint: 'http://evil.test' },
      { provider: 'ollama', model_id: 'qwen3:8b' },
      { provider: 'ollama', model_id: 'llama3:8b' },
    ],
  });
  assert.equal(cloudEndpoint.ok, false);
  assert.match(cloudEndpoint.error, /endpoint URL can only be set/i);

  const missingCompat = buildCouncilStartPayload('add-retry', {
    reviewers: [
      { provider: 'openai_compat', model_id: 'custom' },
      { provider: 'ollama', model_id: 'qwen3:8b' },
      { provider: 'ollama', model_id: 'llama3:8b' },
    ],
  });
  assert.equal(missingCompat.ok, false);
  assert.match(missingCompat.error, /needs an endpoint URL/i);
});

test('missing change id, missing model_id, unsupported provider, and wrong reviewer count fail closed', () => {
  assert.equal(
    buildCouncilStartPayload('   ', {
      reviewers: [
        { provider: 'ollama', model_id: 'a' },
        { provider: 'ollama', model_id: 'b' },
        { provider: 'ollama', model_id: 'c' },
      ],
    }).ok,
    false,
  );

  assert.equal(
    buildCouncilStartPayload('x', {
      reviewers: [
        { provider: 'ollama', model_id: 'a' },
        { provider: 'ollama', model_id: '  ' },
        { provider: 'ollama', model_id: 'c' },
      ],
    }).ok,
    false,
  );

  assert.equal(
    buildCouncilStartPayload('x', {
      reviewers: [
        { provider: 'bogus', model_id: 'a' },
        { provider: 'ollama', model_id: 'b' },
        { provider: 'ollama', model_id: 'c' },
      ],
    }).ok,
    false,
  );

  assert.equal(
    buildCouncilStartPayload('x', {
      reviewers: [{ provider: 'ollama', model_id: 'a' }],
    }).ok,
    false,
  );
});

test('budget bounds reject out-of-range and non-numeric values and include only non-blank fields', () => {
  const baseReviewers = [
    { provider: 'ollama', model_id: 'a' },
    { provider: 'ollama', model_id: 'b' },
    { provider: 'ollama', model_id: 'c' },
  ];

  const partial = buildCouncilStartPayload('x', {
    reviewers: baseReviewers,
    budget: { ttl_secs: '300', max_tokens_per_reviewer: '' },
  });
  assert.equal(partial.ok, true);
  assert.deepEqual(partial.payload.budget, { ttl_secs: 300 });

  for (const bad of [
    { max_tokens_per_reviewer: '511' },
    { max_tokens_per_reviewer: '4001' },
    { max_tokens_per_reviewer: '1000.5' },
    { max_input_tokens_per_reviewer: '511' },
    { max_input_tokens_per_reviewer: '64001' },
    { max_total_cost_usd: '0' },
    { max_total_cost_usd: '0.51' },
    { max_total_cost_usd: 'abc' },
    { ttl_secs: '59' },
    { ttl_secs: '3601' },
  ]) {
    const res = buildCouncilStartPayload('x', { reviewers: baseReviewers, budget: bad });
    assert.equal(res.ok, false, `expected failure for ${JSON.stringify(bad)}`);
  }
});

test('unsupported privacy_class fails closed', () => {
  const res = buildCouncilStartPayload('x', {
    privacy_class: 'byok_allowed',
    reviewers: [
      { provider: 'ollama', model_id: 'a' },
      { provider: 'ollama', model_id: 'b' },
      { provider: 'ollama', model_id: 'c' },
    ],
  });
  assert.equal(res.ok, false);
  assert.match(res.error, /Choose a privacy level/i);
});

test('gemini model_id rejects slashes and model_id rejects traversal characters', () => {
  const geminiSlash = buildCouncilStartPayload('x', {
    reviewers: [
      { provider: 'gemini', model_id: 'models/gemini-2.5-pro' },
      { provider: 'ollama', model_id: 'b' },
      { provider: 'ollama', model_id: 'c' },
    ],
  });
  assert.equal(geminiSlash.ok, false);

  const traversal = buildCouncilStartPayload('x', {
    reviewers: [
      { provider: 'ollama', model_id: '../secret' },
      { provider: 'ollama', model_id: 'b' },
      { provider: 'ollama', model_id: 'c' },
    ],
  });
  assert.equal(traversal.ok, false);
});

test('councilStartStatusMessage reports honest status labels', () => {
  assert.match(councilStartStatusMessage({ status: 'approved' }), /approved/i);
  assert.match(councilStartStatusMessage({ status: 'not_approved' }), /did not approve/i);
  assert.match(councilStartStatusMessage({ status: 'stopped' }), /stopped/i);
  assert.match(councilStartStatusMessage({ status: 'running' }), /running/i);
});

test('an unreadable or unfinished answer is not known', () => {
  for (const data of [null, undefined, {}, { status: 'weird' }, { status: 'interrupted' }]) {
    assert.match(councilStartStatusMessage(data), /not known/);
    assert.doesNotMatch(councilStartStatusMessage(data), /finished:/);
  }
});

test('messages use the words of the form, not field names', () => {
  const reviewers = ['a', 'b', 'c'].map((model_id) => ({ provider: 'ollama', model_id }));
  const said = (draft, id = 'x') => buildCouncilStartPayload(id, { reviewers, ...draft }).error;
  const all = [
    said({}, ' '),
    said({ privacy_class: 'nope' }),
    said({ reviewers: [{ provider: 'ollama', model_id: '' }, ...reviewers.slice(1)] }),
    said({ reviewers: [{ provider: 'ollama', model_id: 'a'.repeat(201) }, ...reviewers.slice(1)] }),
    said({ budget: { max_tokens_per_reviewer: '1' } }),
    said({ budget: { max_input_tokens_per_reviewer: 'x' } }),
    said({ budget: { max_total_cost_usd: '9' } }),
    said({ budget: { ttl_secs: '1' } }),
  ];
  for (const text of all) assert.doesNotMatch(text, /[a-z]_[a-z]/, text);
  assert.match(all[4], /Max output tokens per reviewer/);
  assert.match(all[6], /Max total cost \(USD\)/);
});
