// A reply that ended in an error: the live text goes once the chat holds it.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { afterEach, describe, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

const { useChat } = await import('./useChat.ts');

const json = (body) => new Response(JSON.stringify(body));
const frame = (event, data) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
const real = globalThis.fetch;
let view;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = real;
});

/** Sends one message that is answered with "Part" and then `error`. */
async function failed(error) {
  let asked = 0;
  globalThis.fetch = async (address) => {
    const path = String(address).split('?')[0];
    if (path === '/api/settings/local-only') return json({ enabled: false, airplane: false });
    if (path === '/api/discovery') return json({ local_models: [] });
    if (path === '/api/model-picker/pin') return json({ pin: null });
    if (path === '/api/model-picker/chat') return json({ mode: 'fixed', effort: 'auto' });
    if (path === '/api/model-picker/use') return json({ provider: 'ollama', model_id: 'm' });
    if (path.endsWith('/events')) return json([]);
    if (path.endsWith('/messages/stream')) {
      asked += 1;
      return new Response(frame('delta', { delta: 'Part' }) + frame('error', error));
    }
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
  assert.equal(asked, 1);
  assert.equal(chat.error, error.error);
  return chat;
}

describe('a reply that ended in an error', () => {
  it('leaves no live copy of what the chat holds', async () => {
    const chat = await failed({ error: 'Too slow. What had arrived is kept.', saved: true });
    assert.equal(chat.streamingText, null);
  });

  for (const [name, extra] of [['could not be saved', { saved: false }], ['says nothing about saving', {}]]) {
    it(`keeps the text on screen when it ${name}`, async () => {
      const chat = await failed({ error: 'Broke.', ...extra });
      assert.equal(chat.streamingText, 'Part');
    });
  }

  // The page's chat is part of a component that cannot run here, so this reads
  // its source.
  it('is handled the same way by the page', () => {
    const app = fs.readFileSync(new URL('../../App.tsx', import.meta.url), 'utf8');
    const handler = app.slice(app.indexOf("currentEvent === 'error'"), app.indexOf("currentEvent === 'cancelled'"));
    assert.match(handler, /if \(payload\.declined \|\| payload\.saved === true\) setStreamingText\(null\);/);
  });
});
