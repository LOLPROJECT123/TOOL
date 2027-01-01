// The phone counts a reply's speed from its first words, not from the request.
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

const { useChat } = await import('./useChat.ts');

const json = (body) => new Response(JSON.stringify(body));
const frame = (event, data) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
const realFetch = globalThis.fetch;
const realNow = performance.now;
let view;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = realFetch;
  performance.now = realNow;
});

describe('the speed while a reply is written', () => {
  it('is counted from the first words', async () => {
    let clock = 0;
    performance.now = () => clock;
    const words = { delta: 'a'.repeat(40), ttft_source: 'measured' };
    // A long wait for the first words, then one second for the next ones.
    const frames = [
      [60_000, frame('delta', words)],
      [61_000, frame('delta', words)],
      [61_000, frame('error', { error: 'stopped here' })],
    ];
    const stream = new ReadableStream(
      {
        pull(controller) {
          const next = frames.shift();
          if (!next) return controller.close();
          clock = next[0];
          controller.enqueue(new TextEncoder().encode(next[1]));
        },
      },
      { highWaterMark: 0 },
    );
    globalThis.fetch = async (address) => {
      const path = String(address).split('?')[0];
      if (path === '/api/settings/local-only') return json({ enabled: false, airplane: false });
      if (path === '/api/discovery') return json({ local_models: [] });
      if (path === '/api/model-picker/pin') return json({ pin: null });
      if (path === '/api/model-picker/chat') return json({ mode: 'fixed', effort: 'auto' });
      if (path === '/api/model-picker/use') return json({ provider: 'ollama', model_id: 'm' });
      if (path.endsWith('/events')) return json([]);
      if (path.endsWith('/messages/stream')) return new Response(stream);
      return json({});
    };
    const options = {
      chatId: 's1',
      chatPrivacy: null,
      setChatId: () => {},
      reachable: true,
      onListChanged: () => {},
      showList: () => {},
      showModels: () => {},
      notHere: () => {},
    };
    view = mount(() => useChat(options));
    await view.settle();
    view.now.changePrompt('hello');
    await view.settle();
    await view.now.slash.submit();
    const chat = await view.settle();
    assert.equal(chat.error, 'stopped here');
    assert.equal(chat.metrics.tokPerSec, 20);
  });
});
