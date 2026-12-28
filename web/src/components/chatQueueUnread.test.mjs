// The waiting messages, when the gateway could not check for a question.

import assert from 'node:assert/strict';
import { it } from 'node:test';
import { gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { useChatQueue } = await import('./ChatQueue.tsx');

const item = { id: 'q1', mode: 'queue', state: 'queued', text: 'hello', provider: 'ollama', model_id: 'm', note: null, changed: null };
const view = (more) => ({ items: [item], paused: null, running: false, waiting_for_you: true, ...more });
const Queue = () => useChatQueue({ sessionId: 'a', watching: false, currentModel: 'm', onSent() {} }).panel;

async function shown(body) {
  gateway({ 'GET /api/chat-queue/a': () => body });
  const screen = mount(Queue);
  const text = words(await screen.settle());
  screen.unmount();
  return text;
}

it('says that a question could not be checked for, not that one waits', async () => {
  const text = await shown(view({ questions_unchecked: true }));
  assert.match(text, /Could not check whether a question is waiting for you\./);
  assert.doesNotMatch(text, /Waiting for your answer/);
});

it('says that it waits for an answer when a question was found', async () => {
  for (const body of [view({ questions_unchecked: false }), view()]) {
    const text = await shown(body);
    assert.match(text, /Waiting for your answer before sending more\./);
    assert.doesNotMatch(text, /Could not check/);
  }
});
