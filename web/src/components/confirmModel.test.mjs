import assert from 'node:assert/strict';
import fs from 'node:fs';
import { describe, it } from 'node:test';
import { askToUse } from './confirmModel.ts';

const model = { provider: 'ollama', model_id: 'm', name: 'M', endpoint: null };
const answer = (body, status = 200) => () => Promise.resolve(new Response(body, { status }));

describe('askToUse', () => {
  it('takes an answer that names the model', async () => {
    assert.deepEqual(await askToUse({}, answer(JSON.stringify(model))), { picked: model });
  });

  it('confirms nothing on a 200 that names no model', async () => {
    for (const body of ['{}', 'null', '[]', '<html>', '', '{"provider":"ollama"}', '{"provider":"","model_id":"m","name":"M"}']) {
      assert.deepEqual(await askToUse({}, answer(body)), { unconfirmed: true }, body);
    }
  });

  it('confirms nothing when the gateway cannot be reached', async () => {
    assert.deepEqual(await askToUse({}, () => Promise.reject(new TypeError('offline'))), { unconfirmed: true });
  });

  it('passes on why it was refused, whatever the body is', async () => {
    assert.deepEqual(await askToUse({}, answer('{"error":"Not allowed."}', 409)), { why: 'Not allowed.' });
    for (const body of ['null', '<html>', '{"error":5}']) {
      assert.deepEqual(await askToUse({}, answer(body, 500)), { why: '' }, body);
    }
  });
});

describe('the send path of the full layout', () => {
  const app = fs.readFileSync(new URL('../App.tsx', import.meta.url), 'utf8');

  it('asks through this check and stops when the model is not confirmed', () => {
    assert.match(app, /const answer = await askToUse\(/);
    assert.match(app, /if \('unconfirmed' in answer\) return \{ error: MODEL_NOT_CONFIRMED \};/);
    assert.doesNotMatch(app, /fetch\('\/api\/model-picker\/use'/);
  });
});
