import assert from 'node:assert/strict';
import test from 'node:test';
import {
  actorName,
  actorNotes,
  chatName,
  chatNotes,
  inputText,
  leftOutNotes,
  parseReport,
  reusedText,
  settledText,
  unconfirmedText,
} from './format.ts';

const actor = {
  kind: 'you',
  name: null,
  calls: 3,
  settled_usd: 0.5,
  unconfirmed_calls: 0,
  unconfirmed_usd_max: 0,
  not_readable: 0,
};
const chat = {
  kind: 'chat',
  title: 'Plans',
  calls: 4,
  not_reported_calls: 3,
  input_tokens: 1000,
  cached_tokens: 600,
  not_readable: 0,
};
const answer = (actors, chats) => ({
  days: 30,
  by_actor: { rows: actors, groups_left_out: 0, older_rows_left_out: false },
  by_chat: { rows: chats, groups_left_out: 0, older_rows_left_out: false },
});

test('an answer is read, and a malformed one is not', () => {
  assert.ok(parseReport(answer([actor], [chat])));
  assert.equal(parseReport(null), null);
  assert.equal(parseReport({ days: 30 }), null);
  assert.equal(parseReport(answer([{ ...actor, settled_usd: undefined }], [])), null);
  assert.equal(parseReport(answer([], [{ ...chat, input_tokens: '1000' }])), null);
});

test('what is not known is not shown as 0', () => {
  assert.equal(settledText({ ...actor, settled_usd: null }), 'not readable');
  assert.equal(unconfirmedText({ ...actor, unconfirmed_calls: 2, unconfirmed_usd_max: null }), '2 calls, amount not known');
  const silent = { ...chat, input_tokens: null, cached_tokens: null };
  assert.equal(inputText(silent), 'not known');
  assert.equal(reusedText(silent), 'not known');
});

test('unconfirmed amounts are words of their own', () => {
  assert.equal(unconfirmedText(actor), 'none');
  assert.equal(unconfirmedText({ ...actor, unconfirmed_calls: 1, unconfirmed_usd_max: 0.25 }), '1 call, at most $0.2500');
  assert.equal(settledText(actor), '$0.5000');
});

test('a bound is rounded up and a small amount is not shown as nothing', () => {
  const bound = (unconfirmed_usd_max) => unconfirmedText({ ...actor, unconfirmed_calls: 1, unconfirmed_usd_max });
  assert.equal(bound(0.12341), '1 call, at most $0.1235');
  assert.equal(bound(0.1234), '1 call, at most $0.1234');
  assert.equal(bound(0.000001), '1 call, at most $0.0001');
  assert.equal(bound(0), '1 call, at most $0.0000');
  assert.equal(settledText({ ...actor, settled_usd: 0.000001 }), 'under $0.0001');
  assert.equal(settledText({ ...actor, settled_usd: 0 }), '$0.0000');
});

test('calls that did not report cache use are said', () => {
  assert.deepEqual(chatNotes(chat), ['3 calls did not report cache use.']);
  assert.equal(reusedText(chat), '600 (60%)');
  assert.deepEqual(actorNotes({ ...actor, not_readable: 1 }), ['1 call had an amount that is not readable.']);
});

test('a share that is almost all or almost nothing is not rounded to it', () => {
  const of = (cached_tokens) => reusedText({ ...chat, input_tokens: 1000, cached_tokens });
  assert.equal(of(996), '996 (over 99%)');
  assert.equal(of(4), '4 (under 1%)');
  assert.equal(of(1000), '1,000 (100%)');
  assert.equal(of(0), '0 (0%)');
});

test('lines have plain names', () => {
  assert.equal(actorName(actor), 'You');
  assert.equal(actorName({ ...actor, kind: 'bot', name: 'helper' }), 'Bot helper');
  assert.equal(chatName(chat), 'Plans');
  assert.equal(chatName({ ...chat, kind: 'temporary', title: null }), 'Temporary chats');
  assert.equal(chatName({ ...chat, kind: 'other', title: null }), 'Other calls');
});

test('rows and lines that were left out are said', () => {
  assert.deepEqual(leftOutNotes({ rows: [], groups_left_out: 0, older_rows_left_out: false }), []);
  const notes = leftOutNotes({ rows: [], groups_left_out: 2, older_rows_left_out: true });
  assert.equal(notes.length, 2);
  assert.equal(notes[1], '2 more lines are not shown.');
});
