// The phone loses the connection, the reply ends, and the phone comes back.
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

const { useChat } = await import('./useChat.ts');

const json = (body) => new Response(JSON.stringify(body));
const frame = (event, data) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
const start =
  frame('snapshot', { run: { epoch: 'r1' } }) +
  frame('meta', { user_event: { id: 'u1', payload: { text: 'hello' } } }) +
  frame('delta', { delta: 'Part' });
const real = globalThis.fetch;
let view;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = real;
});

/**
 * Sends a message whose stream breaks after "Part", then looks again: `run` is
 * what the gateway then says of the run, `last` how its replay ends.
 */
async function comeBack(run, last) {
  let attached = 0;
  globalThis.fetch = async (address) => {
    const path = String(address).split('?')[0];
    if (path === '/api/settings/local-only') return json({ enabled: false, airplane: false });
    if (path === '/api/discovery') return json({ local_models: [] });
    if (path === '/api/model-picker/pin') return json({ pin: null });
    if (path === '/api/model-picker/chat') return json({ mode: 'fixed', effort: 'auto' });
    if (path === '/api/model-picker/use') return json({ provider: 'ollama', model_id: 'm' });
    if (path.endsWith('/events')) return json([]);
    if (path.endsWith('/run')) return json(run);
    if (path.endsWith('/attach')) {
      attached += 1;
      return new Response(start + last);
    }
    if (path.endsWith('/messages/stream')) {
      let sent = false;
      return new Response(
        new ReadableStream({
          pull(stream) {
            if (sent) return stream.error(new TypeError('network'));
            sent = true;
            stream.enqueue(new TextEncoder().encode(start));
          },
        }),
      );
    }
    return json({});
  };
  const options = { chatId: 's1', chatPrivacy: null, setChatId: () => {}, reachable: true, onListChanged: () => {}, showList: () => {}, showModels: () => {}, notHere: () => {} };
  view = mount(() => useChat(options));
  await view.settle();
  view.now.changePrompt('hello');
  await view.settle();
  await view.now.slash.submit();
  assert.equal((await view.settle()).streamingText, 'Part');
  view.now.reconnect();
  const chat = await view.settle();
  return { chat, attached, kept: chat.unsaved.map(({ text, why }) => [text, why]) };
}

const ended = { status: 'done', run: { epoch: 'r1' } };
const UNSAVED = 'The reply to “hello” could not be saved. Copy it now if you need it.';
const UNCONFIRMED = 'Could not confirm that the reply to “hello” was saved. Copy it now if you need it.';

describe('a reply that ended while the phone was away', () => {
  it('is kept and said to be unsaved when its closing frame says so', async () => {
    const { chat, kept } = await comeBack(ended, frame('done', { assistant_event: null }));
    assert.deepEqual(kept, [['Part', UNSAVED]]);
    assert.equal(chat.streamingText, null);
  });

  it('leaves no copy when its closing frame says it was saved', async () => {
    const { chat, attached, kept } = await comeBack(ended, frame('done', { assistant_event: { id: 'e1' } }));
    assert.equal(attached, 1);
    assert.deepEqual(kept, []);
    assert.equal(chat.streamingText, null);
    assert.equal(chat.error, null);
  });

  for (const [name, run] of [['is no longer known', { status: 'idle', run: null }], ['was followed by another', { status: 'done', run: { epoch: 'r2' } }]]) {
    it(`is kept, unconfirmed, when the run ${name}`, async () => {
      const { attached, kept } = await comeBack(run, '');
      assert.equal(attached, 0);
      assert.deepEqual(kept, [['Part', UNCONFIRMED]]);
    });
  }
});
