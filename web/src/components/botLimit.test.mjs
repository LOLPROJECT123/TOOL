import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { limitOutcome, limitText, readLimit, saveLimit, unconfirmedText, UNCONFIRMED_LIMIT, usedText } from './botLimit.ts';

describe('monthly limit words', () => {
  it('reads only a figure the gateway takes', () => {
    assert.deepEqual(['0', '2.5', ' 100000 '].map(readLimit), [0, 2.5, 100000]);
    for (const text of ['', '  ', '-1', '100000.01', 'NaN', 'Infinity', 'five']) {
      assert.equal(readLimit(text), null, text);
    }
  });

  it('never shows a figure that was not read as $0', () => {
    assert.equal(usedText(null), 'spend could not be read');
    assert.equal(usedText(undefined), 'spend could not be read');
    assert.equal(usedText(0), '$0.0000');
  });

  it('says when a limit could not be read', () => {
    assert.equal(limitText(null), 'limit could not be read');
    assert.equal(limitText(0), '$0.00');
  });

  it('says which part is not confirmed', () => {
    assert.equal(unconfirmedText(0.25), 'includes up to $0.2500 not confirmed yet');
    assert.equal(unconfirmedText(0), '');
    assert.equal(unconfirmedText(null), '');
  });

  it("says saved only with the gateway's figure", () => {
    assert.deepEqual(limitOutcome(200, { monthly_limit_usd: 0 }), { saved: true, said: 'Saved: $0.00 a month.', limit: 0 });
    assert.deepEqual(limitOutcome(400, { error: 'No.' }), { saved: false, said: 'The limit was not changed: No.' });
    for (const [status, data] of [[0, null], [200, {}], [200, null], [500, { error: 'x' }], [502, null]]) {
      assert.deepEqual(limitOutcome(status, data), { saved: false, said: UNCONFIRMED_LIMIT }, String(status));
    }
  });

  it('sends the figure to the bot, and a lost answer is not saved', async (t) => {
    const before = globalThis.fetch;
    t.after(() => (globalThis.fetch = before));
    const sent = [];
    globalThis.fetch = async (url, init) => {
      sent.push([url, init.method, JSON.parse(init.body)]);
      throw new TypeError('lost');
    };
    assert.deepEqual(await saveLimit('a/b', 3), { saved: false, said: UNCONFIRMED_LIMIT });
    assert.deepEqual(sent, [['/api/workspace/bots/a%2Fb/monthly-limit', 'PUT', { monthly_limit_usd: 3 }]]);
  });
});
