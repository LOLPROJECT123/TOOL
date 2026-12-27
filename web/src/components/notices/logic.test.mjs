import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const { ageWords, detailWords, nothingWords, noticeWords, parseReport, subjectWords, UNREAD_WORDS } = await import('./logic.ts');

const base = { key: 'k', event: 'e' };
const low = {
  ...base,
  kind: 'low_balance',
  name: 'DeepSeek',
  amounts: [{ label: 'balance', amount: '1.80' }],
  currency: 'USD',
  limit: '5.00',
  age_seconds: 7300,
  old: false,
};
const chats = { ...base, kind: 'chat_failures', count: 4, at_least: false };
const cap = { ...base, kind: 'provider_cap', name: 'Claude', used_usd: 5, cap_usd: 5, held_usd: null };
const bot = { ...base, kind: 'bot_cap', name: 'Scout', used_usd: 2.0004, unconfirmed_usd: 0, limit_usd: 2, held_usd: null };
const report = (over = {}) => ({ notices: [], chat_gaps: [], unread: [], limits: [], ...over });

test('each notice says its words', () => {
  assert.equal(noticeWords(low), 'DeepSeek balance is low: 1.80 USD, your limit is 5.00. Checked 2 hours ago.');
  assert.equal(noticeWords(chats), '4 chat replies failed since yesterday.');
  assert.equal(noticeWords({ ...chats, count: 1 }), '1 chat reply failed since yesterday.');
  assert.equal(noticeWords({ ...chats, count: 1000, at_least: true }), 'At least 1,000 chat replies failed since yesterday.');
  assert.equal(
    noticeWords({
      ...low,
      name: 'OpenRouter',
      amounts: [{ label: 'account credits left', amount: '1.80' }],
      old: true,
      age_seconds: 90000,
    }),
    'OpenRouter balance is low (account credits left): 1.80 USD, your limit is 5.00. Old answer, checked 25 hours ago.',
  );
  assert.equal(
    noticeWords({
      ...low,
      name: 'Ollama Cloud',
      amounts: [
        { label: 'included credits left', amount: '0' },
        { label: 'purchased credits left', amount: '3' },
      ],
    }),
    'Ollama Cloud balance is low: included credits left 0 USD and purchased credits left 3 USD, each below your limit of 5.00. Checked 2 hours ago.',
  );
  assert.equal(noticeWords(cap), 'Claude spending cap is reached: 5.00 of 5.00 USD used or held.');
  assert.equal(noticeWords(bot), 'Scout has reached its monthly limit: 2.0004 of 2.00 USD used or held.');
  assert.equal(
    noticeWords({ ...cap, used_usd: 4.95, held_usd: 0.12 }),
    'Claude: 0.05 of 5.00 USD is left; the last call was held at 0.12, so the next one may be refused.',
  );
  assert.equal(
    noticeWords({ ...bot, used_usd: 1.95, held_usd: 0.12 }),
    'Scout: 0.05 of 2.00 USD is left; the last call was held at 0.12, so the next one may be refused.',
  );
});

test('an age that is not known is never said as a number', () => {
  assert.equal(ageWords(null, true), 'When it was checked is not known.');
  assert.equal(ageWords(5, false), 'Checked less than a minute ago.');
});

test('a whole answer is read, and half of one is refused', () => {
  const good = report({ notices: [low, chats], limits: [{ provider: 'deepseek', name: 'DeepSeek', currency: 'USD', limit: '5' }] });
  assert.equal(parseReport(good).notices.length, 2);
  for (const bad of [
    null,
    {},
    report({ notices: undefined }),
    report({ notices: [{ ...low, amounts: [] }] }),
    report({ notices: [{ ...low, amounts: [{ label: 'balance' }] }] }),
    report({ notices: [{ ...low, age_seconds: undefined }] }),
    report({ notices: [{ ...chats, count: 0 }] }),
    report({ notices: [{ ...cap, used_usd: null }] }),
    report({ notices: [{ ...cap, held_usd: undefined }] }),
    report({ notices: [{ ...base, kind: 'approval', name: 'x' }] }),
    report({ unread: ['other'] }),
    report({ limits: [{ provider: 'deepseek' }] }),
    report({ limits: [{ provider: 'deepseek', name: 'DeepSeek', currency: 'USD', limit: '5', problem: 1 }] }),
  ]) {
    assert.equal(parseReport(bad), null, JSON.stringify(bad));
  }
});

test('a bot without a name does not refuse the whole answer', () => {
  assert.equal(parseReport(report({ notices: [{ ...bot, name: '' }, low] })).notices.length, 2);
});

test('why a limit cannot work is kept', () => {
  const limit = { provider: 'deepseek', name: 'DeepSeek', currency: 'USD', limit: '5', problem: 'No balance yet' };
  assert.equal(parseReport(report({ limits: [limit] })).limits[0].problem, 'No balance yet');
});

test('nothing to show is not said while something could not be read', () => {
  assert.equal(nothingWords(report()), 'No notices to show.');
  assert.equal(nothingWords(report({ chat_gaps: ['Records were off.'] })), 'No notices from what was recorded.');
  assert.equal(nothingWords(report({ unread: ['chats'] })), '');
  assert.equal(nothingWords(report({ notices: [low] })), '');
});

test('Show says the count, the time and where to read on', () => {
  assert.deepEqual(detailWords(chats), [
    '4 chat replies failed in the last 24 hours.',
    'The full list is under Benchmark · Eval, in Failure types.',
  ]);
});

test('a bot that is refused and one that is nearly there say different things', () => {
  assert.deepEqual(detailWords(bot), ['Its paid calls are refused until next month, or until you raise the limit.']);
  assert.deepEqual(detailWords({ ...bot, held_usd: 0.12 }), ['A smaller call may still be made.']);
});

test('each notice names its own buttons', () => {
  const key = { ...low, amounts: [{ label: "left on this key's limit", amount: '1' }] };
  const names = [chats, low, key, cap, bot].map(subjectWords);
  assert.equal(new Set(names).size, names.length, names.join());
});

test('a notice offers Show and Put away, and no way to answer or approve', () => {
  const view = readFileSync(new URL('NoticesSection.tsx', import.meta.url), 'utf8');
  assert.match(view, /'Hide' : 'Show'/);
  assert.match(view, /Put away/);
  assert.doesNotMatch(view, /Approve|Deny|Reply|decide|answer\(/);
});

test('nothing is read on a timer, and no provider is asked', () => {
  const folder = new URL('.', import.meta.url);
  for (const name of readdirSync(folder).filter((f) => /\.tsx?$/.test(f))) {
    const source = readFileSync(new URL(name, folder), 'utf8');
    assert.doesNotMatch(source, /setInterval|setTimeout|provider-balances|refresh`|EventSource/, name);
  }
});

// Reminders of scheduled tasks (#140).

test('a reminder for an event says what happened, how often and since when', () => {
  const event = { kind: 'reminder', key: 'reminder.t', event: 'r', title: 'X', due: '2026-12-20T14:05:00+00:00', late: false, earlier: 0, at_least: false };
  const since = new Date(event.due).toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' });
  const read = (more) => parseReport({ notices: [{ ...event, ...more }], chat_gaps: [], unread: [], limits: [] });
  const words = (more) => noticeWords(read(more).notices[0]);
  assert.equal(words({ happened: 'on_approval_resolved', times: 3 }), `Reminder: “X”: an approval was decided, 3 times since ${since}.`);
  assert.equal(words({ happened: 'on_session_complete', times: 1 }), `Reminder: “X”: a chat reply finished at ${since}.`);
  assert.equal(
    words({ happened: 'on_session_complete', times: 1, earlier: 1 }),
    `Reminder: “X”: a chat reply finished at ${since}. 1 earlier reminder of it came before.`,
  );
  assert.equal(read({ happened: 7, times: 1 }), null);
});

// As the gateway sends it.
const sent = {
  key: 'reminder.3f0e', event: '9a1c', kind: 'reminder', title: 'X', due: '2026-12-20T14:05:00+00:00',
  late: false, earlier: 0, at_least: false, happened: 'on_approval_resolved', times: 3,
};
const sentSince = new Date(sent.due).toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' });
const readSent = (notice) => parseReport({ notices: [notice], chat_gaps: [], unread: [], limits: [] });

test('an event reminder with no usable count is shown without one', () => {
  const { times: _, ...missing } = sent;
  for (const notice of [missing, ...[0, -1, 1.5, '3', null].map((times) => ({ ...sent, times }))]) {
    assert.equal(
      noticeWords(readSent(notice).notices[0]),
      `Reminder: “X”: an approval was decided since ${sentSince}; how often is not known.`,
      JSON.stringify(notice),
    );
  }
});

test('an event with no words here is shown with its name', () => {
  for (const happened of ['on_something_new', 'constructor']) {
    assert.equal(noticeWords(readSent({ ...sent, happened }).notices[0]), `Reminder: “X”: ${happened}, 3 times since ${sentSince}.`);
  }
});

const reminder = { ...base, kind: 'reminder', title: 'Water the plants', due: '2026-12-20T09:00:00+00:00', late: false, earlier: 0, at_least: false };
const when = new Date(reminder.due).toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' });

test('a reminder says its task, when it was due, late and the earlier ones', () => {
  assert.equal(noticeWords(reminder), `Reminder: “Water the plants” was due ${when}.`);
  assert.equal(noticeWords({ ...reminder, late: true }), `Reminder: “Water the plants” was due ${when} and is shown late.`);
  assert.equal(noticeWords({ ...reminder, earlier: 1 }), `Reminder: “Water the plants” was due ${when}. 1 earlier reminder of it came before.`);
  assert.equal(noticeWords({ ...reminder, earlier: 12 }), `Reminder: “Water the plants” was due ${when}. 12 earlier reminders of it came before.`);
  assert.equal(noticeWords({ ...reminder, earlier: 199, at_least: true }), `Reminder: “Water the plants” was due ${when}. At least 199 earlier reminders of it came before.`);
  assert.equal(subjectWords(reminder), 'reminder “Water the plants”');
  assert.deepEqual(detailWords(reminder), ['It only reminds you: nothing was run.', 'Putting it away does not change the task.']);
});

test('a reminder is read whole or not at all', () => {
  const read = parseReport(report({ notices: [reminder] }));
  assert.deepEqual(read.notices[0], reminder);
  // A title is the owner's text: bounded, and otherwise as written.
  assert.equal(parseReport(report({ notices: [{ ...reminder, title: '<img src=x>' }] })).notices[0].title, '<img src=x>');
  assert.equal(parseReport(report({ notices: [{ ...reminder, title: 'a'.repeat(500) }] })).notices[0].title.length, 201);
  for (const bad of [{ title: 1 }, { due: 'soon' }, { due: undefined }, { late: 'no' }, { earlier: -1 }, { earlier: undefined }, { at_least: 'yes' }, { at_least: undefined }]) {
    assert.equal(parseReport(report({ notices: [{ ...reminder, ...bad }] })), null, JSON.stringify(bad));
  }
});

test('reminders that could not be read are said, never as nothing', () => {
  const read = parseReport(report({ unread: ['reminders'] }));
  assert.equal(nothingWords(read), '');
  assert.equal(UNREAD_WORDS.reminders, 'Could not read the reminders, so some may be missing.');
});

test('the words of a notice are shown as text, never as markup', () => {
  const view = readFileSync(new URL('NoticesSection.tsx', import.meta.url), 'utf8');
  assert.doesNotMatch(view, /dangerouslySetInnerHTML|innerHTML/);
});