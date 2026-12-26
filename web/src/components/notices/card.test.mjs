import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { afterEach, beforeEach, test } from 'node:test';
import { fileURLToPath } from 'node:url';

// The section imports its neighbours without an extension.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !/\.[a-z]+$/i.test(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(fileURLToPath(candidate))) return nextResolve(candidate.href, context);
    }
    return nextResolve(specifier, context);
  },
});

const { createNotices } = await import('./card.ts');
const { signedOut } = await import('../../mobile/shell/reach.ts');

const notice = {
  key: 'low-balance.deepseek.USD.balance',
  event: '1|5',
  kind: 'low_balance',
  name: 'DeepSeek',
  amounts: [{ label: 'balance', amount: '1' }],
  currency: 'USD',
  limit: '5',
  age_seconds: 10,
  old: false,
};
const PUT_AWAY = `POST /api/notices/${encodeURIComponent(notice.key)}/put-away`;
const SAVE = 'PUT /api/notices/low-balance/deepseek';

let calls;
let answers;
let list;
const json = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });
const originalFetch = globalThis.fetch;

beforeEach(() => {
  calls = [];
  answers = {};
  list = [notice];
  globalThis.fetch = async (url, init) => {
    const what = `${init?.method ?? 'GET'} ${url}`;
    calls.push({ what, body: init?.body });
    if (answers[what]) return answers[what]();
    if (what === 'GET /api/notices') return json(200, { notices: list, chat_gaps: [], unread: [], limits: [] });
    if (what === PUT_AWAY) {
      list = [];
      return json(200, { ok: true });
    }
    if (what === SAVE) return json(200, { limits: [] });
    return json(404, { error: 'no' });
  };
});
afterEach(() => {
  globalThis.fetch = originalFetch;
});

const opened = async () => {
  const notices = createNotices();
  await notices.open();
  return notices;
};

test('the notices are read when opened and after a change', async () => {
  const notices = await opened();
  assert.equal(notices.get().report.notices.length, 1);
  await notices.putAway(notices.get().report.notices[0]);
  assert.deepEqual(
    calls.map((c) => c.what),
    ['GET /api/notices', PUT_AWAY, 'GET /api/notices'],
  );
  assert.equal(calls[1].body, JSON.stringify({ event: '1|5' }));
  assert.equal(notices.get().report.notices.length, 0);
  assert.equal(notices.get().status, 'The notice was put away.');
});

test('a list that could not be read is said, not shown as empty', async () => {
  for (const answer of [() => json(500, { error: 'Could not read or save the notices.' }), () => json(200, { notices: [] })]) {
    answers['GET /api/notices'] = answer;
    const notices = await opened();
    assert.equal(notices.get().report, null);
    assert.match(notices.get().problem, /^Could not read/);
  }
});

test('a later read that fails drops what was shown', async () => {
  const notices = await opened();
  answers['GET /api/notices'] = () => json(500, { error: 'x' });
  await notices.refresh();
  assert.equal(notices.get().report, null);
});

test('a lost answer says it could not be confirmed', async () => {
  answers[PUT_AWAY] = () => {
    throw new TypeError('network');
  };
  answers[SAVE] = () => json(500, { error: 'x' });
  const notices = await opened();
  await notices.putAway(notice);
  assert.equal(notices.get().status, 'Could not confirm that the notice was put away.');
  await notices.saveLimit('deepseek', 'USD', '5');
  assert.equal(notices.get().status, 'Could not confirm that the limit was saved.');
  await notices.saveLimit('deepseek', 'USD', '');
  assert.equal(notices.get().status, 'Could not confirm that the limit was removed.');
});

test('a refusal is said with its reason', async () => {
  answers[PUT_AWAY] = () => json(409, { error: 'This notice has changed. Look again.' });
  const notices = await opened();
  await notices.putAway(notice);
  assert.equal(notices.get().status, 'Could not put the notice away. This notice has changed. Look again.');
});

test('one change at a time', async () => {
  const notices = await opened();
  await Promise.all([notices.putAway(notice), notices.putAway(notice)]);
  assert.equal(calls.filter((c) => c.what === PUT_AWAY).length, 1);
});

test('signing out empties the section, which can be asked again', async () => {
  const notices = await opened();
  signedOut();
  assert.equal(notices.get().report, null);
  assert.equal(notices.get().problem, 'Not signed in.');
  // Signed in again, with no reload.
  await notices.refresh();
  assert.equal(notices.get().report.notices.length, 1);
  assert.equal(notices.get().problem, '');
});

test('how a change ended is not told to the next owner', async () => {
  let answer;
  let asked;
  const sent = new Promise((resolve) => (asked = resolve));
  answers[PUT_AWAY] = () => {
    asked();
    return new Promise((resolve) => (answer = resolve));
  };
  const notices = await opened();
  const putting = notices.putAway(notice);
  await sent;
  signedOut();
  answer(json(200, { ok: true }));
  await putting;
  assert.equal(notices.get().status, '');
  assert.equal(notices.get().busy, false);
  assert.equal(calls.length, 2);
});

test('how a change ended is not told to a section that was closed meanwhile', async () => {
  let answer;
  let asked;
  const sent = new Promise((resolve) => (asked = resolve));
  answers[PUT_AWAY] = () => {
    asked();
    return new Promise((resolve) => (answer = resolve));
  };
  const notices = await opened();
  const putting = notices.putAway(notice);
  await sent;
  notices.close();
  await notices.open();
  answer(json(200, { ok: true }));
  await putting;
  assert.equal(notices.get().status, '');
});

test('a closed section is left empty by a sign-out', async () => {
  const notices = await opened();
  notices.close();
  signedOut();
  assert.equal(notices.get().problem, '');
  await notices.refresh();
  assert.equal(calls.length, 1);
});
