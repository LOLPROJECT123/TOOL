// The full layout, when the gateway cannot check for a reply still being
// written; and the line the phone shows for the same.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { it } from 'node:test';
import { button, elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// Both layouts also use a layout effect, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    // The bot page's focus trap needs a real page.
    if (specifier === '../i18n/a11y') return { url: 'data:text/javascript,export const useFocusTrap = () => {};', shortCircuit: true };
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
const nothing = () => {};
Object.assign(globalThis.document, {
  documentElement: { setAttribute: nothing },
  querySelector: () => null,
  getElementById: () => null,
});
Object.assign(globalThis.window, {
  setInterval: () => 0,
  clearInterval: nothing,
  innerWidth: 1200,
  innerHeight: 800,
  alert: nothing,
  matchMedia: () => ({ matches: false, addEventListener: nothing, removeEventListener: nothing }),
});
const { default: App } = await import('../App.tsx');
const { Composer } = await import('../mobile/home/Composer.tsx');

const WHY = 'Could not read what needs you.';
const reply = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });

async function open() {
  const g = { run: () => reply(500, { error: WHY }), unread: null };
  const session = { id: 'a', title: 'Chat a', privacy_class: 'local_only', provider: 'local_builtin', model_id: 'm', efficiency_mode: 'Auto' };
  const real = globalThis.fetch;
  globalThis.fetch = async (input, init = {}) => {
    const url = new URL(String(input), 'http://gateway');
    const at = `${init.method ?? 'GET'} ${url.pathname}`;
    if (at === 'GET /api/settings/local-only') return reply(200, { enabled: false, airplane: false });
    if (at === 'GET /api/sessions') return reply(200, [session, { ...session, id: 'b', title: 'Chat b' }]);
    if (url.pathname.endsWith('/messages/stream')) return reply(200, 'event: done\ndata: {}\n\n');
    if (at === 'GET /api/model-picker/pin') return reply(200, { pin: null });
    if (at === 'GET /api/model-picker/chat') return reply(200, { mode: 'fixed', effort: 'auto', last_model: null });
    if (url.pathname.endsWith('/events')) return url.pathname.split('/')[3] === g.unread ? reply(500, {}) : reply(200, []);
    if (url.pathname.endsWith('/run')) return g.run(url.pathname.split('/')[3]);
    if (url.pathname.startsWith('/api/chat-queue/')) return reply(200, { items: [], paused: null, running: false, waiting_for_you: false });
    return reply(404, { error: 'no stand-in' });
  };
  const view = mount(App);
  await view.settle();
  const box = () => find(view.tree, (e) => e.props.id === 'chat-composer');
  return {
    g,
    view,
    box,
    text: () => words(view.tree),
    done: () => {
      view.unmount();
      globalThis.fetch = real;
    },
  };
}

it('the full layout says it in the words of the gateway, keeps the typed text, and looks again', async () => {
  const app = await open();
  try {
    app.box().props.onChange({ target: { value: 'half a message' } });
    await app.view.settle();
    assert.match(app.text(), /Could not check whether a reply is still being written\. Could not read what needs you\./);
    assert.equal(app.box().props.value, 'half a message');
    app.g.run = () => reply(200, { status: 'idle' });
    button(app.view.tree, 'Look again').props.onClick();
    await app.view.settle();
    assert.doesNotMatch(app.text(), /Could not read what needs you/);
    assert.equal(app.box().props.value, 'half a message');
  } finally {
    app.done();
  }
});

it('the full layout can put it away', async () => {
  const app = await open();
  try {
    find(app.view.tree, (e) => e.props['aria-label'] === 'Close this notice about the reply').props.onClick();
    await app.view.settle();
    assert.doesNotMatch(app.text(), /Could not read what needs you/);
  } finally {
    app.done();
  }
});

/** A second look at chat a whose answer the test holds back. */
async function lookHeld(app) {
  const late = held();
  app.g.run = () => late.promise;
  button(app.view.tree, 'Look again').props.onClick();
  await app.view.settle();
  return () => late.give(reply(500, { error: 'Late.' }));
}
const openChat = async (app, id) => {
  find(app.view.tree, (e) => e.props.className?.startsWith('session-item') && words(e).startsWith(`Chat ${id}`)).props.onClick();
  await app.view.settle();
};

it('the full layout does not show a late failure after a message was sent and answered', async () => {
  const app = await open();
  try {
    const give = await lookHeld(app);
    app.box().props.onChange({ target: { value: 'hello' } });
    await app.view.settle();
    find(app.view.tree, (e) => e.props.id === 'send-btn').props.onClick();
    await app.view.settle();
    give();
    await app.view.settle();
    assert.doesNotMatch(app.text(), /Could not check whether a reply/);
  } finally {
    app.done();
  }
});

it('the full layout keeps the note of the chat opened since', async () => {
  const app = await open();
  try {
    const give = await lookHeld(app);
    app.g.run = () => reply(500, { error: WHY });
    await openChat(app, 'b');
    assert.match(app.text(), /Could not read what needs you\./);
    give();
    await app.view.settle();
    assert.match(app.text(), /Could not read what needs you\./);
    assert.doesNotMatch(app.text(), /Late\./);
  } finally {
    app.done();
  }
});

it('the full layout does not bring it back from an older look once a later one was answered', async () => {
  const app = await open();
  try {
    const late = held();
    app.g.run = () => late.promise;
    button(app.view.tree, 'Look again').props.onClick();
    await app.view.settle();
    app.g.run = () => reply(200, { status: 'idle' });
    button(app.view.tree, 'Look again').props.onClick();
    await app.view.settle();
    late.give(reply(500, { error: 'Late.' }));
    await app.view.settle();
    assert.doesNotMatch(app.text(), /Late\./);
  } finally {
    app.done();
  }
});

it('the full layout keeps no note for a chat that was left while the look was on its way', async () => {
  const app = await open();
  try {
    const give = await lookHeld(app);
    // Chat b cannot be read, so no later look is begun.
    app.g.unread = 'b';
    await openChat(app, 'b');
    give();
    await app.view.settle();
    app.g.run = () => new Promise(() => {});
    await openChat(app, 'a');
    assert.doesNotMatch(app.text(), /Late\./);
  } finally {
    app.done();
  }
});

it('the phone shows it with a way to look again and to put it away', async () => {
  const pressed = [];
  // The dock measures the height there is for the text.
  globalThis.ResizeObserver = class {
    observe() {}
    disconnect() {}
  };
  Object.assign(globalThis.document, {
    createElement: () => ({ style: {}, getBoundingClientRect: () => ({ height: 16 }), remove: nothing }),
    body: { append: nothing },
  });
  const chat = {
    prompt: '',
    slash: { menu: null, onKeyDown: nothing, inputProps: {} },
    sending: false,
    btw: null,
    runNote: WHY,
    selected: { provider: 'ollama', model_id: 'm' },
    events: [],
    options: [],
    auto: { unknown: false },
    reconnect: () => pressed.push('again'),
    closeRunNote: () => pressed.push('close'),
  };
  const screen = mount(Composer, { chat, chatId: 'a', onSettings: nothing });
  const tree = await screen.settle();
  const line = find(tree, (e) => e.props['data-run-note']);
  assert.match(words(line), /Could not read what needs you\./);
  button(line, 'Look again').props.onClick();
  button(line, 'Close').props.onClick();
  assert.deepEqual(pressed, ['again', 'close']);
  assert.equal(elements(tree).filter((e) => e.props['data-run-note']).length, 1);
  screen.unmount();
});
