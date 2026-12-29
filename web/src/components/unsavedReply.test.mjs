// A reply that could not be saved stays on the desktop page while the message
// waiting behind it is answered.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { elements, find, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const UNSAVED = 'The reply could not be saved. Copy it now if you need it.';
const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
const frame = (event, data) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;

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

/**
 * Chat a has a reply being written, which cannot be saved, and a message
 * waiting; `runs` names the run of the first and the second look.
 */
async function withTwoReplies(runs, check) {
  const chat = { id: 'a', title: 'Chat a', privacy_class: 'local_only', provider: 'local_builtin', model_id: 'qwen3-4b-local', efficiency_mode: 'Auto' };
  const waiting = { id: 'q1', state: 'queued', text: 'and then?', provider: 'local_builtin', model_id: 'm', note: null, changed: null };
  let replies = 0;
  const real = globalThis.fetch;
  globalThis.fetch = async (input) => {
    const { pathname } = new URL(String(input), 'http://gateway');
    if (pathname === '/api/sessions/a/attach') {
      const run = runs[replies++];
      return new Response(frame('snapshot', { run: { epoch: run } }) + frame('delta', { delta: `reply ${replies}` }) + frame('done', { assistant_event: null }));
    }
    const body = {
      '/api/settings/local-only': { enabled: false, airplane: false },
      '/api/sessions': [chat, { ...chat, id: 'b', title: 'Chat b' }],
      '/api/sessions/a/events': [],
      '/api/sessions/b/events': [],
      '/api/sessions/b/run': { status: 'idle' },
      '/api/sessions/a/run': { status: replies < 2 ? 'working' : 'idle' },
      // The message waits until the first reply is being written, then goes.
      '/api/chat-queue/a': { items: replies ? [] : [waiting], paused: null, running: false, waiting_for_you: false },
    }[pathname];
    return body ? json(body) : json({ error: 'no stand-in' }, 404);
  };
  const view = mount(App);
  const shown = () => elements(view.tree).filter((e) => e.type?.name === 'MarkdownRenderer').map((e) => e.props.content);
  const open = async (n) => {
    elements(view.tree).filter((e) => e.props.className?.startsWith('session-item'))[n].props.onClick();
    await view.settle();
  };
  try {
    await view.settle();
    await open(0);
    for (let i = 0; i < 5 && replies < 2; i++) await view.settle();
    await view.settle();
    assert.equal(replies, 2);
    await check({ view, shown, open });
  } finally {
    view.unmount();
    globalThis.fetch = real;
  }
}

test('two unsaved replies stay readable, with a message waiting between them', () =>
  withTwoReplies(['r1', 'r2'], async ({ view, shown, open }) => {
    assert.deepEqual(shown(), ['reply 1', 'reply 2']);
    assert.equal(words(view.tree).split(UNSAVED).length - 1, 2);
    const copies = elements(view.tree).filter((e) => e.type?.name === 'CopyButton').map((e) => e.props.text);
    assert.deepEqual(copies, ['reply 1', 'reply 2']);
    find(view.tree, (e) => e.props['aria-label'] === 'Close this unsaved reply').props.onClick();
    await view.settle();
    assert.deepEqual(shown(), ['reply 2']);
    await open(1);
    assert.deepEqual(shown(), []);
  }));

test('a run looked at twice is kept once', () =>
  withTwoReplies(['r1', 'r1'], ({ shown }) => {
    assert.deepEqual(shown(), ['reply 1']);
  }));
