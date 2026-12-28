import { test } from 'node:test';
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { elements, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import { shortenedMarks } from './shortened.ts';

const said = (shortened) => shortenedMarks({ shortened });
const long = 'Your message is over the size TOOL shortens at; it was sent whole.';
const earlier = (what) => `Sent shortened, to fit the window TOOL counts with: ${what}`;

test('says how many earlier messages or tool results were shortened', () => {
  assert.deepEqual(said({ messages: 1, current_message_long: false }), [earlier('1 earlier message or tool result')]);
  assert.deepEqual(said({ messages: 3, current_message_long: false }), [earlier('3 earlier messages or tool results')]);
});

test('says that a long current message was sent whole', () => {
  assert.deepEqual(said({ messages: 0, current_message_long: true }), [long]);
  assert.deepEqual(said({ messages: 2, current_message_long: true }), [earlier('2 earlier messages or tool results'), long]);
});

test('says nothing without the field or about a value that is not well formed', () => {
  for (const payload of [undefined, null, 'x', 3, [], {}, { shortened: null }, { shortened: 'yes' }, { shortened: [] }]) {
    assert.deepEqual(shortenedMarks(payload), [], JSON.stringify(payload));
  }
  const odd = [
    {},
    { messages: 0, current_message_long: false },
    { messages: 2 },
    { current_message_long: true },
    { messages: -1, current_message_long: true },
    { messages: 1.5, current_message_long: false },
    { messages: '3', current_message_long: false },
    { messages: NaN, current_message_long: false },
    { messages: Infinity, current_message_long: false },
    { messages: 2, current_message_long: 'yes' },
    { messages: 0, current_message_long: 1 },
  ];
  for (const value of odd) assert.deepEqual(said(value), [], JSON.stringify(value));
});

test('the Context tab calls a window nobody named TOOL’s default', async () => {
  const { ContextPanel } = await import('./ContextPanel.tsx');
  const chat = find(ContextPanel({ sessionId: 'a' }), (e) => e.type?.name === 'ContextForChat');
  const row = (limit_stated) => ({
    provider: 'ollama', model_asked: 'm', model_served: null, served_tracked: true, declined: false, cut_off: false,
    context_limit: 16384, limit_stated, unreadable: false, parts: [], total_bytes: 0, adds_up: true, replied: true,
  });
  const turn = (seq, stated) => ({ seq, at: '2026-01-01T00:00:00Z', request: row(stated), previous: null, actions: [], more_actions: false, note: null });
  gateway({
    'GET /api/sessions/a/context': () => ({ turns: [turn(3, false), turn(1, true)], next_before: null, limit_note: null, not_linked: [], more_not_linked: false }),
    'GET /api/sessions/a/context/tucked': () => ({ tucked: [], next_before: null }),
  });
  const real = globalThis.fetch;
  const view = mount(chat.type, chat.props);
  try {
    await view.settle();
    const shown = elements(view.tree).filter((e) => e.type?.name === 'Request').map((e) => words(e.type(e.props)));
    const limit = (16384).toLocaleString();
    assert.match(shown[0], new RegExp(`of TOOL’s default window, ${limit} tokens \\(estimate\\)`));
    assert.match(shown[1], new RegExp(`of ${limit} tokens \\(estimate\\)`));
  } finally {
    view.unmount();
    globalThis.fetch = real;
  }
});

test('the desktop layout shows the words under the reply', async () => {
  // The full layout also uses a layout effect, which the stand lacks.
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
  Object.assign(globalThis.document, { documentElement: { setAttribute: nothing }, querySelector: () => null, getElementById: () => null });
  Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerWidth: 1200, alert: nothing });
  const { default: App } = await import('../App.tsx');

  const chat = { id: 'a', title: 'Chat a', privacy_class: 'local_only', provider: 'local_builtin', model_id: 'qwen3-4b-local', efficiency_mode: 'Auto' };
  const answer = {
    id: 'e1', session_id: 'a', seq: 1, actor_kind: 'assistant', actor_id: 'm', event_type: 'message', pinned: false, compacted: false,
    created_at: '2026-01-01T00:00:00Z', payload: { text: 'ok', shortened: { messages: 2, current_message_long: true } },
  };
  const real = globalThis.fetch;
  globalThis.fetch = async (input) => {
    const { pathname } = new URL(String(input), 'http://gateway');
    const body = {
      '/api/settings/local-only': { enabled: false, airplane: false },
      '/api/sessions': [chat],
      '/api/sessions/a/events': [answer],
      '/api/sessions/a/run': { status: 'idle' },
    }[pathname];
    return new Response(JSON.stringify(body ?? { error: 'no stand-in' }), { status: body ? 200 : 404 });
  };
  const view = mount(App);
  try {
    await view.settle();
    const row = find(view.tree, (e) => e.props.className?.startsWith('session-item'));
    row.props.onClick();
    await view.settle();
    const shown = words(view.tree);
    for (const mark of [earlier('2 earlier messages or tool results'), long]) assert.ok(shown.includes(mark), shown);
  } finally {
    view.unmount();
    globalThis.fetch = real;
  }
});
