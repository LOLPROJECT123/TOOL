// The temporary chat screen itself, with a stand-in gateway.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, elements, gateway, mount, words } from '../shell/testing/screenStand.mjs';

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