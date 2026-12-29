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
let options;
afterEach(() => {
  view?.unmount();
  globalThis.fetch = real;
});

/** Sends one message that is answered with "Part" and then the `last` frame. */
async function sent(last, data) {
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
      return new Response(frame('delta', { delta: 'Part' }) + frame(last, data));
    }
    return json({});
  };
  options = {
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
  return chat;
}

/** Sends one message that is answered with "Part" and then `error`. */
async function failed(error) {
  const chat = await sent('error', error);
  assert.equal(chat.error, error.error);
  return chat;
}

const UNSAVED = 'The reply could not be saved. Copy it now if you need it.';

const kept = (chat) => chat.unsaved.map(({ text, why }) => [text, why]);

describe('a finished reply', () => {
  it('stays on screen, and says so, when the chat could not take it', async () => {
    const chat = await sent('done', { assistant_event: null });
    assert.deepEqual(kept(chat), [['Part', UNSAVED]]);
    assert.equal(chat.streamingText, null);
    view.now.closeUnsaved(chat.unsaved[0].n);
    assert.deepEqual((await view.settle()).unsaved, []);
  });

  it('leaves no live copy when the chat holds it', async () => {
    const chat = await sent('done', { assistant_event: { id: 'e1' } });
    assert.equal(chat.streamingText, null);
    assert.deepEqual(chat.unsaved, []);
  });

  /** The next look finds a reply being written and attaches to it. */
  const nextRun = async (run, question, last, data) => {
    const first = globalThis.fetch;
    globalThis.fetch = async (address) => {
      const path = String(address).split('?')[0];
      if (path.endsWith('/run')) return json({ status: 'working' });
      if (path.endsWith('/attach')) {
        const meta = { user_event: { id: run, payload: { text: question } } };
        return new Response(frame('snapshot', { run: { epoch: run } }) + frame('meta', meta) + frame('delta', { delta: 'Next' }) + frame(last, data));
      }
      return first(address);
    };
    globalThis.standInQueueSent('s1');
    const chat = await view.settle();
    globalThis.fetch = first;
    return chat;
  };

  it('keeps a stopped reply that could not be saved, naming its question', async () => {
    await sent('done', { assistant_event: { id: 'e1' } });
    const chat = await nextRun('r1', 'What is the tallest mountain on Mars called?', 'cancelled', { saved: false });
    assert.deepEqual(kept(chat), [
      ['Next', 'The reply to “What is the tallest mountain on…” was stopped, but what was written could not be saved. Copy it now if you need it.'],
    ]);
  });

  it('is kept once when the same run is looked at twice', async () => {
    await sent('done', { assistant_event: { id: 'e1' } });
    await nextRun('r1', 'and then?', 'done', { assistant_event: null });
    const chat = await nextRun('r1', 'and then?', 'done', { assistant_event: null });
    assert.deepEqual(kept(chat), [['Next', 'The reply to “and then?” could not be saved. Copy it now if you need it.']]);
  });

  it('is not shown in another chat', async () => {
    await sent('done', { assistant_event: null });
    options.chatId = 's2';
    view.now.closeError();
    view.now.changePrompt('elsewhere');
    assert.deepEqual((await view.settle()).unsaved, []);
  });

  it('stays readable while the message waiting behind it is answered, until the chat is left', async () => {
    await sent('done', { assistant_event: null });
    const first = globalThis.fetch;
    globalThis.fetch = async (address) => {
      const path = String(address).split('?')[0];
      if (path.endsWith('/run')) return json({ status: 'working' });
      if (path.endsWith('/attach')) return new Response(frame('delta', { delta: 'Next' }) + frame('done', { assistant_event: null }));
      return first(address);
    };
    globalThis.standInQueueSent('s1');
    const chat = await view.settle();
    assert.deepEqual(kept(chat), [
      ['Part', UNSAVED],
      ['Next', UNSAVED],
    ]);
    view.now.newChat();
    options.chatId = null;
    assert.deepEqual((await view.settle()).unsaved, []);
  });
});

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
