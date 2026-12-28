// A later screen opens a chat: the real shell and screen host, with the parts
// around them stood in for.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { button, elements, find, mount } from './testing/screenStand.mjs';

const url = (code) => `data:text/javascript,${encodeURIComponent(code)}`;
const named = (...names) => names.map((n) => `export const ${n} = () => null;`).join('');
const STUBS = {
  '../home/HomeScreen': named('HomeScreen'),
  '../home/Sidebar': named('Sidebar'),
  '../home/useChat': 'export const useChat = () => ({ sending: false, retrySetup() {}, newChat() {} });',
  '../home/useSessions':
    'export const useSessions = () => ({ sessions: [], problem: null, refresh: async () => { globalThis.listReads += 1; } });',
  './device':
    'export const storageWorks = () => true; export const useHeight = () => "enough"; export const useKeyboard = () => false;' +
    'export const useSignInNotice = () => globalThis.signInWords ?? null;export const useTheme = () => ["dark", () => {}]; export const useWholeScreenViewport = () => {};',
  './layout': 'export const NOT_SWITCHED = "x"; export const switchLayout = () => {};',
  './offline': 'export const keepShellFiles = () => {}; export const useReachable = () => true;',
  './icons': named('Icon'),
  './MoreScreen': named('MoreScreen'),
  './ProfilesSheet': named('ProfilesSheet'),
  './RecentsSheet': named('RecentsSheet', 'EntryRecents'),
  './TabBar': named('TabBar'),
  './waiting':
    'export const useWaitingBadge = (reachable, signedOut) => (signedOut ? null : (globalThis.badge ?? null));' +
    'export const waiting = { signedIn() { globalThis.askedAgain += 1; } };',
  './registry':
    'export const useRegistry = () => ({ loaded: true, problems: [], entries: [{ id: "library", title: "Library", place: "tile", Component: () => null }, { id: "images", title: "Images", place: "tab", Component: () => null }] });',
};
registerHooks({
  resolve(specifier, context, next) {
    // The stand's React has no classes: the host's two are all it needs.
    if (specifier === 'react' && context.parentURL?.endsWith('/ScreenHost.tsx')) {
      return { url: url('export class Component {} export const Suspense = "suspense";'), shortCircuit: true };
    }
    const shell = context.parentURL?.endsWith('/MobileShell.tsx');
    return shell && specifier in STUBS ? { url: url(STUBS[specifier]), shortCircuit: true } : next(specifier, context);
  },
});

globalThis.listReads = 0;
globalThis.askedAgain = 0;
globalThis.document.documentElement = { dataset: {} };
globalThis.document.querySelector = () => null;
const saved = JSON.stringify({
  active: 'p',
  list: [{ id:'p', name: 'Me', pins: [], recent: [], last: { tab: 'more', screen: 'library', chatId: null } }],
});
globalThis.localStorage.getItem = () => saved;

const { default: MobileShell } = await import('./MobileShell.tsx');
const { ScreenHost } = await import('./ScreenHost.tsx');

test('the screen host hands the way to open a chat to the screen', () => {
  const Component = () => null;
  const openChat = () => {};
  const view = mount(ScreenHost, { entry: { id: 'library', Component }, itemId: null, openChat });
  assert.equal(find(view.tree, (e) => e.type === Component).props.openChat, openChat);
});

const shown = (tree, name) => elements(tree).find((e) => e.type?.name === name);

test('opening a chat shows it on Home, with a way back to the screen', async () => {
  const view = mount(MobileShell);
  await view.settle();
  const host = () => shown(view.tree, 'ScreenHost');
  const main = () => find(view.tree, (e) => e.type === 'main' && e.props.hidden !== undefined);
  assert.equal(main().props.hidden, true);
  host().props.openChat('s9');
  await view.settle();
  assert.equal(main().props.hidden, false);
  assert.equal(shown(view.tree, 'HomeScreen').props.chatId, 's9');
  assert.equal(globalThis.listReads, 1, 'the chat list is read again, for the chat’s privacy');
  const back = button(view.tree, 'Back to Library');
  assert.equal(back.props.autoFocus, true);
  back.props.onClick();
  await view.settle();
  assert.equal(main().props.hidden, true);
  assert.ok(host());
  assert.ok(!elements(view.tree).some((e) => e.props.children === 'Back to Library'));
});

test('what waits for the owner reaches the tabs and the grid, and is read again after sign-in', async () => {
  globalThis.localStorage.getItem = () => saved.replace('"screen":"library"', '"screen":null');
  globalThis.badge = { text: '2', said: '2 waiting on you' };
  globalThis.signInWords = 'Sign in';
  const view = mount(MobileShell);
  await view.settle();
  globalThis.localStorage.getItem = () => saved;
  assert.equal(shown(view.tree, 'TabBar').props.badge, null);
  globalThis.signInWords = null;
  const before = globalThis.askedAgain;
  shown(view.tree, 'HomeScreen').props.setModelsOpen(true);
  await view.settle();
  assert.equal(globalThis.askedAgain, before + 1);
  assert.equal(shown(view.tree, 'TabBar').props.badge, globalThis.badge);
  assert.equal(shown(view.tree, 'MoreScreen').props.badge, globalThis.badge);
  globalThis.badge = null;
});

test('a tab screen is not given a way to open chats, as it would have no way back', async () => {
  globalThis.localStorage.getItem = () => saved.replace('"tab":"more"', '"tab":"images"');
  const view = mount(MobileShell);
  await view.settle();
  globalThis.localStorage.getItem = () => saved;
  const host = shown(view.tree, 'ScreenHost');
  assert.equal(host.props.entry.id, 'images');
  assert.equal(host.props.openChat, undefined);
});

test('the way back goes away once the person moves on', async () => {
  const view = mount(MobileShell);
  await view.settle();
  shown(view.tree, 'ScreenHost').props.openChat('s9');
  await view.settle();
  button(view.tree, 'Back to Library');
  shown(view.tree, 'HomeScreen').props.openChat('s2');
  await view.settle();
  assert.throws(() => button(view.tree, 'Back to Library'));
});
