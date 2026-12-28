// What `useChat` gives dictation: adding to the draft, and telling one chat's
// box from another's.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { mount } from './testing/hookStand.mjs';

globalThis.fetch = async () => new Response('[]', { status: 200 });
const { useChat } = await import('./useChat.ts');

function open(reachable = false) {
  const where = { chatId: 'a' };
  const view = mount(() =>
    useChat({
      chatId: where.chatId,
      chatPrivacy: null,
      setChatId: (id) => (where.chatId = id),
      reachable,
      onListChanged: () => {},
      showList: () => {},
      showModels: () => {},
      notHere: () => {},
    }),
  );
  view.where = where;
  /** Opens a chat the way the shell does. */
  view.go = async (id) => {
    where.chatId = id;
    view.now.changePrompt(view.now.prompt);
    view.now.closeKept();
    view.now.setBtw({ sid: 'x', question: '', n: Math.random() });
    return view.settle();
  };
  return view;
}

describe('the draft', () => {
  it('gets added text behind it, with a space, or a line where it has lines', async () => {
    const view = open();
    const added = async (before, text) => {
      view.now.changePrompt(before);
      await view.settle();
      view.now.addToDraft(text);
      return (await view.settle()).prompt;
    };
    assert.equal(await added('', 'Spoken.'), 'Spoken.');
    assert.equal(await added('Typed.', 'Spoken.'), 'Typed. Spoken.');
    assert.equal(await added('Typed. ', 'Spoken.'), 'Typed. Spoken.');
    assert.equal(await added('One\nTwo', 'Spoken.'), 'One\nTwo\nSpoken.');
    view.unmount();
  });

  it('stays the same box when a first message gives the new chat its id', async () => {
    const stand = globalThis.fetch;
    globalThis.fetch = async (input, init = {}) => {
      const at = `${init.method ?? 'GET'} ${String(input).split('?')[0]}`;
      const reply = (body) => new Response(JSON.stringify(body), { status: 200 });
      if (at === 'GET /api/settings/local-only') return reply({ enabled: false, airplane: false });
      if (at === 'GET /api/discovery') return reply({ local_models: [] });
      if (at === 'GET /api/model-picker/starting-model') return new Response('{}', { status: 404 });
      if (at === 'POST /api/model-picker/use') return reply({ provider: 'ollama', model_id: 'q', hosted: false });
      if (at === 'POST /api/sessions') return reply({ id: 'made', title: 'Made', privacy_class: 'api_ok' });
      if (at.endsWith('/messages/stream')) return new Response('event: done\ndata: {}\n\n');
      return reply([]);
    };
    const view = open(true);
    view.where.chatId = null;
    await view.go(null);
    view.now.chooseModel({ provider: 'ollama', model_id: 'q', hosted: false, name: 'q' });
    await view.settle();
    const mark = view.now.draftMark();
    view.now.changePrompt('hello');
    await view.settle();
    await view.now.slash.submit();
    await view.settle();
    assert.equal(view.where.chatId, 'made');
    assert.equal(view.now.sameDraft(mark), true);
    view.unmount();
    globalThis.fetch = stand;
  });

  it('knows whether the box is still that of the same chat', async () => {
    const view = open();
    const inA = view.now.draftMark();
    assert.equal(view.now.sameDraft(inA), true);
    await view.go('b');
    assert.equal(view.now.sameDraft(inA), false);
    await view.go('a');
    assert.equal(view.now.sameDraft(inA), true);

    view.now.newChat();
    await view.settle();
    const inNew = view.now.draftMark();
    assert.equal(view.now.sameDraft(inNew), true);
    await view.go('b');
    assert.equal(view.now.sameDraft(inNew), false);
    view.now.newChat();
    await view.settle();
    assert.equal(view.now.sameDraft(inNew), false, 'another new chat is another box');
    view.unmount();
  });
});
