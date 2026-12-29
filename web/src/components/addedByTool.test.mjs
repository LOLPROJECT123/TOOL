import { test } from 'node:test';
import assert from 'node:assert/strict';
import { elements, words } from '../mobile/shell/testing/screenStand.mjs';
import { addedLines, newestReply } from './addedByTool.ts';

const figures = { preamble_bytes: 0, system_bytes_total: 1200, system_tokens_est: 300 };
const sent = `Sent along with your message: ${(1200).toLocaleString()} bytes (about 300 tokens, estimate): TOOL’s instructions, notes, skills and summaries.`;
const none = 'What was sent along with your message: not recorded.';
const short = (window) => `Of that, 200 bytes are a short added instruction for a small context window${window}.`;
const said = (added_by_tool) => addedLines({ added_by_tool });

test('says the measured bytes and the estimated tokens', () => {
  assert.deepEqual(said(figures), [sent]);
});

test('says the added instruction only where a profile was used', () => {
  const size = ` (up to ${(16384).toLocaleString()} tokens)`;
  assert.deepEqual(said({ ...figures, profile_id: 'small_16k', preamble_bytes: 200 }), [sent, short(size)]);
  // A name this page does not know is given no size.
  for (const profile_id of ['small_64k', 'constructor']) {
    assert.deepEqual(said({ ...figures, profile_id, preamble_bytes: 200 }), [sent, short('')], profile_id);
  }
  assert.deepEqual(said({ ...figures, preamble_bytes: 200 }), [sent]);
  assert.deepEqual(said({ ...figures, profile_id: 'small_16k' }), [sent]);
});

test('a reply without figures is not recorded, never zero', () => {
  for (const payload of [undefined, null, {}, { text: 'ok' }, { added_by_tool: null }, { added_by_tool: 5 }]) {
    assert.deepEqual(addedLines(payload), [none], JSON.stringify(payload));
  }
  for (const odd of [
    {},
    { system_bytes_total: 10 },
    { system_tokens_est: 3 },
    { system_bytes_total: '10', system_tokens_est: 3 },
    { system_bytes_total: -1, system_tokens_est: 3 },
    { system_bytes_total: 10, system_tokens_est: 1.5 },
  ]) {
    assert.deepEqual(said(odd), [none], JSON.stringify(odd));
  }
});

const event = (seq, over) => ({ session_id: 'a', seq, actor_kind: 'assistant', event_type: 'message', payload: {}, ...over });

test('takes the newest reply of the open chat only', () => {
  const events = [
    event(4),
    event(2),
    event(9, { session_id: 'b' }),
    event(7, { actor_kind: 'user' }),
    event(8, { event_type: 'compaction_summary' }),
  ];
  assert.equal(newestReply(events, 'a').seq, 4);
  assert.equal(newestReply(events, 'c'), undefined);
});

test('the Context tab shows it for the newest reply, with what was shortened', async () => {
  const { ContextPanel } = await import('./ContextPanel.tsx');
  const card = (props) => elements(ContextPanel(props)).find((e) => e.type?.name === 'NewestReply');
  const older = event(1, { payload: { added_by_tool: { ...figures, system_bytes_total: 7 } } });
  const newer = event(3, { payload: { added_by_tool: figures, shortened: { messages: 2, current_message_long: false } } });
  const shown = card({ sessionId: 'a', events: [older, newer] });
  const text = words(shown.type(shown.props));
  assert.ok(text.includes(sent), text);
  assert.ok(text.includes('2 earlier messages or tool results'), text);
  for (const props of [{ sessionId: 'a', events: [] }, { sessionId: 'b', events: [newer] }, { sessionId: null, events: [newer] }]) {
    assert.equal(card(props), undefined, JSON.stringify(props.sessionId));
  }
});
