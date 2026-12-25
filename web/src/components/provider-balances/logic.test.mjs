import assert from 'node:assert/strict';
import test from 'node:test';
import {
  ageWords,
  amountWords,
  answerWords,
  cannotAsk,
  clockWords,
  parseEntry,
  parseList,
  stateWords,
  takeKey,
} from './logic.ts';

const entry = (over = {}) => ({
  provider: 'deepseek',
  name: 'DeepSeek',
  host: 'api.deepseek.com',
  enabled: true,
  key_stored: true,
  what_on_means: 'TOOL asks api.deepseek.com.',
  state: 'Up to date.',
  old: false,
  amounts: [{ label: 'balance', kind: 'exact', value: '12.50', unit: 'USD', source: 'provider reported' }],
  measured_at: '2026-12-24T09:40:00Z',
  age_seconds: 720,
  note: null,
  ...over,
});

test('ages are said in words', () => {
  assert.equal(ageWords(0), 'Checked less than a minute ago when read.');
  assert.equal(ageWords(59), 'Checked less than a minute ago when read.');
  assert.equal(ageWords(60), 'Checked 1 minute ago when read.');
  assert.equal(ageWords(720), 'Checked 12 minutes ago when read.');
  assert.equal(ageWords(3600), 'Checked 1 hour ago when read.');
  assert.equal(ageWords(7300), 'Checked 2 hours ago when read.');
  assert.equal(ageWords(3 * 86400), 'Checked 3 days ago when read.');
});

test('an old answer is called old, with its time and its age', () => {
  const now = new Date(2026, 11, 24, 11, 45);
  const at = new Date(2026, 11, 24, 9, 40).toISOString();
  const old = parseEntry(entry({ old: true, measured_at: at, age_seconds: 7500 }));
  assert.equal(answerWords(old, now), 'Old answer from 09:40. Checked 2 hours ago when read.');
  // Only the gateway says it is old.
  assert.equal(answerWords(parseEntry(entry({ measured_at: at, age_seconds: 7500 })), now), 'Checked 2 hours ago when read.');
  assert.equal(clockWords(new Date(2026, 11, 23, 9, 40), now), '23 Dec, 09:40');
  assert.equal(clockWords(new Date(2025, 11, 23, 9, 40), now), '23 Dec 2025, 09:40');
});

test('what is unknown is called unknown and never 0', () => {
  const parsed = parseEntry(entry({ amounts: [{ label: 'balance', kind: 'unknown', unit: 'USD', reason: 'Not given.' }] }));
  assert.equal(amountWords(parsed.amounts[0]), 'unknown (Not given.)');
  assert.equal(amountWords({ label: 'x', kind: 'unknown', unit: 'USD' }), 'unknown');
  // An exact amount without its number, or an unknown one with a number, is wrong.
  assert.equal(parseEntry(entry({ amounts: [{ label: 'x', kind: 'exact', unit: 'USD' }] })), null);
  assert.equal(parseEntry(entry({ amounts: [{ label: 'x', kind: 'unknown', unit: 'USD', value: '0' }] })), null);
  assert.equal(parseEntry(entry({ amounts: [{ label: 'x', kind: 'estimate', unit: 'USD', value: '1' }] })), null);
  const none = parseEntry(entry({ amounts: [], measured_at: undefined, age_seconds: undefined }));
  assert.equal(answerWords(none, new Date()), null);
});

test('each currency keeps its own amount and digits', () => {
  const parsed = parseEntry(
    entry({
      amounts: [
        { label: 'balance', kind: 'exact', value: '110.00', unit: 'CNY' },
        { label: 'balance', kind: 'exact', value: '0.000000000000000000000001', unit: 'USD' },
        { label: 'left this week', kind: 'exact', value: '43', unit: 'percent' },
      ],
    }),
  );
  assert.deepEqual(parsed.amounts.map(amountWords), ['110.00 CNY', '0.000000000000000000000001 USD', '43 percent']);
});

test('every state the gateway can send is said plainly, and another is shown as sent', () => {
  const same = [
    'DeepSeek did not accept the key. TOOL stopped asking. Store the key again, or turn this off and on.',
    'OpenRouter does not let this key read the balance. TOOL stopped asking. Store the key again, or turn this off and on.',
    'Ollama Cloud does not let this key read the balance (or the account is suspended). TOOL stopped asking. Store the key again, or turn this off and on.',
    'Local Only is on, so nothing is sent.',
    'DeepSeek asked TOOL to wait before asking again.',
    'DeepSeek did not answer in time.',
    'DeepSeek could not be reached.',
    'DeepSeek sent TOOL elsewhere. TOOL does not follow.',
    'DeepSeek answered with error 500.',
    'TOOL could not set up the request.',
    'TOOL could not read the setting.',
    'TOOL could not keep its records.',
    'The setting or the key changed.',
    'The address was refused.',
    'The outgoing-connection check refused the request.',
    'The answer was too large to read.',
    'The answer was not in the expected format.',
    'The provider did not give this number.',
    'DeepSeek has not been asked yet.',
    'This answer is old.',
    'Up to date.',
    'Something a later gateway says.',
  ];
  for (const state of same) assert.equal(stateWords(state), state);
  assert.equal(stateWords('Off.'), 'Off. Nothing is sent.');
  assert.equal(stateWords('No key stored.'), 'No key stored');
  assert.equal(stateWords('  '), 'State unknown.');
  assert.equal(stateWords('x'.repeat(5000)).length, 401);
});

test('a malformed or half answer is an error, not an empty or shorter list', () => {
  assert.equal(parseList({ providers: [entry()] }).length, 1);
  assert.deepEqual(parseList({ providers: [] }), []);
  for (const bad of [null, [], {}, { providers: null }, { providers: {} }, { error: 'no' }]) {
    assert.equal(parseList(bad), null, JSON.stringify(bad));
  }
  for (const over of [
    { provider: '' },
    { name: undefined },
    { enabled: 'yes' },
    { key_stored: undefined },
    { what_on_means: undefined },
    { state: 1 },
    { old: undefined },
    { amounts: undefined },
    { amounts: [null] },
    { measured_at: undefined },
    { measured_at: 'soon' },
    { age_seconds: undefined },
    { age_seconds: -1 },
    { measured_at: undefined, age_seconds: undefined },
  ]) {
    const half = { providers: [entry({ provider: 'openrouter' }), entry(over)] };
    assert.equal(parseList(half), null, JSON.stringify(over));
  }
  assert.equal(parseList({ providers: [entry(), entry()] }), null);
});

test('the key is taken out of its field', () => {
  const field = { value: '  made-up-key  ' };
  assert.equal(takeKey(field), 'made-up-key');
  assert.equal(field.value, '');
});

test('there is something to ask only for a provider that is on, has a key and may be sent to', () => {
  const e = parseEntry(entry());
  assert.equal(cannotAsk(e, false), false);
  assert.equal(cannotAsk(e, true), true);
  assert.equal(cannotAsk({ ...e, enabled: false }, false), true);
  assert.equal(cannotAsk({ ...e, key_stored: false }, false), true);
});
