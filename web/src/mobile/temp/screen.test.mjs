// The temporary chat screen itself, with a stand-in gateway.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, elements, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

// The screen's hosted-model watch asks on a timer, which this test has no use for.
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: () => {} });

const { default: TempChatScreen } = await import('./TempChatScreen.tsx');

describe('a temporary chat refused before it was sent', () => {
  it('reads the lock again, so that one turned on elsewhere shows, and gives the words back', async () => {
    let lock = false;
    gateway({
      'GET /api/settings/local-only': () => ({ enabled: lock, source: lock ? 'settings' : null, airplane: false }),
      'GET /api/discovery': () => ({ runtimes: [], local_models: [], api_providers: [] }),
      'GET /api/model-picker/starting-model': () => ({ model: null, local_models: false, changed_only: false }),
      'GET /api/engine-host': () => answer(404, {}),
      'POST /api/temp-chat/destination': () => ({ leaves: false }),
      'POST /api/temp-chat/reply': () => {
        lock = true;
        return answer(409, { error: 'Kept local.', type: 'local_only', sent: false });
      },
    });
    const chat = mount(TempChatScreen).tree;
    const view = mount(chat.type, chat.props);
    const on = (matches) => elements(view.tree).find(matches);
    const shown = () => words(on((e) => e.type === 'button' && e.props.className === 'm-pill' && !e.props['aria-pressed']));
    const box = () => on((e) => e.type === 'textarea');
    try {
      await view.settle();
      on((e) => e.type === 'button' && e.props.className === 'm-pill').props.onClick();
      await view.settle();
      on((e) => e.type === 'button' && words(e).startsWith('My own computers')).props.onClick();
      await view.settle();
      assert.equal(shown(), 'My own computers');
      box().props.onChange({ target: { value: 'hello' } });
      await view.settle();
      on((e) => e.props['aria-label'] === 'Send').props.onClick();
      await view.settle();
      assert.equal(shown(), 'Local Only lock on');
      assert.equal(box().props.value, 'hello');
      assert.match(words(view.tree), /Kept local\./);
    } finally {
      view.unmount();
    }
  });
});

describe('looking for saved text in a temporary chat', () => {
  it('sends the words on the screen, says what was looked at, and drops the result on the next send', async () => {
    let asked;
    gateway({
      'GET /api/settings/local-only': () => ({ enabled: false, airplane: false, source: null }),
      'GET /api/discovery': () => ({ runtimes: [], local_models: [], api_providers: [] }),
      'GET /api/model-picker/starting-model': () => ({ model: null, local_models: false, changed_only: false }),
      'GET /api/engine-host': () => answer(404, {}),
      'POST /api/temp-chat/destination': () => ({ leaves: false }),
      'POST /api/temp-chat/reply': () => ({ text: 'the reply of the model' }),
      'POST /api/temp-chat/saved-text': () => ({
        checked_tables: ['events', 'sessions'],
        unread_tables: [],
        found: [],
        searched: 2,
        not_searched: 0,
      }),
    });
    const stand = globalThis.fetch;
    globalThis.fetch = (input, init) => {
      if (input === '/api/temp-chat/saved-text') asked = JSON.parse(init.body).messages;
      return stand(input, init);
    };
    const chat = mount(TempChatScreen).tree;
    const view = mount(chat.type, chat.props);
    const on = (matches) => elements(view.tree).find(matches);
    const send = async (text) => {
      on((e) => e.type === 'textarea').props.onChange({ target: { value: text } });
      await view.settle();
      on((e) => e.props['aria-label'] === 'Send').props.onClick();
      await view.settle();
    };
    try {
      await view.settle();
      await send('my first question');
      on((e) => e.type === 'button' && words(e) === 'Look for saved text').props.onClick();
      await view.settle();
      assert.deepEqual(asked, ['my first question', 'the reply of the model']);
      assert.match(words(view.tree), /The start of 2 messages of this chat was not found in 2 tables/);
      assert.match(words(view.tree), /events, sessions/);
      await send('another question');
      assert.doesNotMatch(words(view.tree), /was not found in/);
    } finally {
      view.unmount();
    }
  });
});

describe('a temporary chat shown again', () => {
  for (const [was, before, now] of [['Off', false, true], ['On', true, false]]) {
    it(`an older "${was}" for Airplane Mode is not left standing, and a send in between stays here`, async () => {
      const listeners = [];
      const add = document.addEventListener;
      document.addEventListener = (type, run) => type === 'visibilitychange' && listeners.push(run);
      let airplane = before;
      let slow = null;
      const switches = () => ({ enabled: false, airplane, source: airplane ? 'airplane' : null });
      const reply = held();
      gateway({
        'GET /api/settings/local-only': () => (slow ? slow.promise : switches()),
        'GET /api/discovery': () => ({ runtimes: [], local_models: [], api_providers: [] }),
        'GET /api/model-picker/starting-model': () => ({ model: null, local_models: false, changed_only: false }),
        'GET /api/engine-host': () => answer(404, {}),
        'POST /api/temp-chat/destination': () => ({ leaves: false }),
        'POST /api/temp-chat/reply': () => reply.promise,
      });
      const sent = [];
      const asked = globalThis.fetch;
      globalThis.fetch = (input, init) => {
        if (input === '/api/temp-chat/reply') sent.push(JSON.parse(init.body));
        return asked(input, init);
      };
      const chat = mount(TempChatScreen).tree;
      const view = mount(chat.type, chat.props);
      const on = (matches) => elements(view.tree).find(matches);
      const pill = () => on((e) => e.type === 'button' && e.props.className === 'm-pill' && !e.props['aria-pressed']);
      try {
        await view.settle();
        pill().props.onClick();
        await view.settle();
        on((e) => e.type === 'button' && words(e).startsWith('API allowed')).props.onClick();
        await view.settle();
        assert.doesNotMatch(words(pill()), /Unknown/);
        slow = held();
        airplane = now;
        for (const run of listeners) run();
        await view.settle();
        assert.equal(words(pill()), 'Unknown — treating as on');
        on((e) => e.type === 'textarea').props.onChange({ target: { value: 'hello' } });
        await view.settle();
        on((e) => e.props['aria-label'] === 'Send').props.onClick();
        await view.settle();
        assert.deepEqual(sent.map((b) => b.privacy_class), ['local_only']);
        slow.give(switches());
        slow = null;
        reply.give({ text: 'ok' });
        await view.settle();
        assert.doesNotMatch(words(pill()), /Unknown/);
        assert.equal(/Airplane/.test(words(pill())), now);
      } finally {
        document.addEventListener = add;
        view.unmount();
      }
    });
  }
});