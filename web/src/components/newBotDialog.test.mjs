// The New Bot dialog: what it tells the focus trap, and closing it while a bot is being made.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { button, elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const react = 'export default {}; export const { useState, useRef, useEffect } = globalThis.standInReact;';
const trap = 'export const useFocusTrap = (ref, active, escape) => { globalThis.trapped = { ref, active, escape }; };';
registerHooks({
  resolve: (specifier, context, next) => {
    const stand = specifier === 'react' ? react : specifier === '../i18n/a11y' ? trap : null;
    return stand ? { url: `data:text/javascript,${encodeURIComponent(stand)}`, shortCircuit: true } : next(specifier, context);
  },
});

const { AgentHubView } = await import('./AgentHubView.tsx');

const json = (status, body) => new Response(JSON.stringify(body), { status });
const event = (value) => ({ preventDefault() {}, target: { value } });
const bot = {
  id: 'b1', name: 'Helper', job: 'Helps', avatar_shape: 'waddle', avatar_color: '#000000',
  provider: 'local_builtin', model: 'qwen3-4b-local', status: 'idle', is_main: true, created_at: '2026-12-24T00:00:00Z',
};

async function page(make) {
  const seen = { made: 0, asked: [] };
  globalThis.fetch = async (url, init) => {
    seen.asked.push(url);
    if (url === '/api/bots' && init?.method === 'POST') {
      seen.made += 1;
      return make();
    }
    if (url === '/api/bots') return json(200, { bots: seen.made ? [bot, { ...bot, id: 'b2', name: 'Scout', is_main: false }] : [bot] });
    return json(200, {});
  };
  const view = mount(AgentHubView);
  await view.settle();
  return { view, seen };
}
const dialog = (view) => elements(view.tree).find((e) => e.props.role === 'dialog');
const open = async (view) => {
  button(view.tree, '+ New Bot').props.onClick();
  await view.settle();
};
const name = (view) => find(view.tree, (e) => e.type === 'input' && e.props.required);

test('the dialog is named, modal, and holds focus only while it is open', async () => {
  const { view } = await page(() => json(500, {}));
  assert.equal(dialog(view), undefined);
  assert.equal(globalThis.trapped.active, false);
  await open(view);
  assert.equal(dialog(view).props['aria-modal'], 'true');
  const title = find(view.tree, (e) => e.props.id === dialog(view).props['aria-labelledby']);
  assert.equal(words(title), 'Create New Bot');
  assert.equal(globalThis.trapped.active, true);
  assert.equal(globalThis.trapped.ref, dialog(view).props.ref, 'the trap holds the dialog');
  globalThis.trapped.escape();
  await view.settle();
  assert.equal(dialog(view), undefined);
  assert.equal(globalThis.trapped.active, false);
});

test('closing keeps what was typed', async () => {
  const { view, seen } = await page(() => json(500, {}));
  await open(view);
  name(view).props.onChange(event('Scout'));
  await view.settle();
  globalThis.trapped.escape();
  await view.settle();
  await open(view);
  assert.equal(name(view).props.value, 'Scout');
  assert.equal(seen.made, 0);
});

test('closing while a bot is being made does not throw it away', async () => {
  const answer = held();
  const { view, seen } = await page(() => answer.promise);
  await open(view);
  name(view).props.onChange(event('Scout'));
  await view.settle();
  find(view.tree, (e) => e.type === 'form' && words(e).includes('Create Bot')).props.onSubmit(event());
  await view.settle();
  globalThis.trapped.escape();
  await view.settle();
  assert.equal(dialog(view), undefined);
  answer.give(json(201, { ...bot, id: 'b2', name: 'Scout' }));
  await view.settle();
  assert.equal(seen.made, 1);
  assert.ok(seen.asked.includes('/api/bots/b2/messages'), 'the new bot is the one shown');
  await open(view);
  assert.equal(name(view).props.value, '', 'and the next dialog starts fresh');
});

test('an answer that comes late leaves a dialog opened again as it is', async () => {
  const answer = held();
  const { view, seen } = await page(() => answer.promise);
  await open(view);
  name(view).props.onChange(event('Scout'));
  await view.settle();
  find(view.tree, (e) => e.type === 'form' && words(e).includes('Create Bot')).props.onSubmit(event());
  await view.settle();
  globalThis.trapped.escape();
  await view.settle();
  await open(view);
  name(view).props.onChange(event('Second'));
  await view.settle();
  answer.give(json(201, { ...bot, id: 'b2', name: 'Scout' }));
  await view.settle();
  assert.ok(dialog(view), 'still open');
  assert.equal(name(view).props.value, 'Second');
  assert.ok(seen.asked.includes('/api/bots/b2/messages'), 'the first bot is made and shown all the same');
});

test('the fields on the page take its colours', () => {
  const view = readFileSync(new URL('./AgentHubView.tsx', import.meta.url), 'utf8');
  assert.match(view, /^import '\.\/botFields\.css';/m);
  assert.match(view, /className="bot-page"/);
  const source = readFileSync(new URL('./botFields.css', import.meta.url), 'utf8');
  assert.match(source, /:where\(\.bot-page\) input, :where\(\.bot-page\) select, :where\(\.bot-page\) textarea, :where\(\.bot-page\) option \{ color: var\(--text-primary\); background-color: var\(--bg-surface\); \}/);
  assert.match(source, /:where\(\.bot-page\) ::placeholder \{ color:/);
  // A rule that names the class outright would outweigh a field's own.
  assert.doesNotMatch(source, /^\.bot-page /m);
});

const submit = (view) => find(view.tree, (e) => e.type === 'form' && words(e).includes('Avatar Shape')).props.onSubmit(event());
const createButton = (view) => find(view.tree, (e) => e.type === 'button' && e.props.type === 'submit' && /Creat/.test(words(e)));
const fill = async (view, text) => {
  await open(view);
  name(view).props.onChange(event(text));
  await view.settle();
};

test('pressing Create twice makes one bot', async () => {
  const answer = held();
  const { view, seen } = await page(() => answer.promise);
  await fill(view, 'Scout');
  const press = find(view.tree, (e) => e.type === 'form' && words(e).includes('Avatar Shape')).props.onSubmit;
  // Twice before the page is drawn again, and once after.
  press(event());
  press(event());
  await view.settle();
  submit(view);
  await view.settle();
  assert.equal(seen.made, 1);
  assert.equal(words(createButton(view)), 'Creating…');
  assert.equal(createButton(view).props.disabled, true);
  assert.ok(!words(view.tree).includes('is still being made'), 'not said in the dialog that sent it');
  answer.give(json(201, { ...bot, id: 'b2', name: 'Scout' }));
  await view.settle();
  assert.equal(dialog(view), undefined);
});

test('opened again while a bot is being made, it says so and starts empty', async () => {
  const answer = held();
  const { view, seen } = await page(() => answer.promise);
  await fill(view, 'Scout');
  submit(view);
  await view.settle();
  globalThis.trapped.escape();
  await view.settle();
  await open(view);
  assert.ok(words(view.tree).includes('Scout is still being made.'));
  assert.equal(name(view).props.value, '');
  assert.equal(createButton(view).props.disabled, true);
  // What is typed now is kept over another close.
  name(view).props.onChange(event('Second'));
  await view.settle();
  globalThis.trapped.escape();
  await view.settle();
  await open(view);
  assert.equal(name(view).props.value, 'Second');
  answer.give(json(201, { ...bot, id: 'b2', name: 'Scout' }));
  await view.settle();
  assert.ok(!words(view.tree).includes('is still being made'));
  assert.equal(createButton(view).props.disabled, false);
  assert.equal(seen.made, 1);
});

test('a bot that was not made, or may not have been, is said', async () => {
  const NOT_MADE = 'Could not make the bot.';
  const UNSURE = 'Could not confirm that the bot was made. Look at the list before you try again.';
  const cases = [
    ['refused', () => json(400, { error: 'no' }), NOT_MADE],
    ['gateway error', () => json(500, {}), NOT_MADE],
    ['no connection', () => Promise.reject(new TypeError('failed to fetch')), UNSURE],
    ['unreadable answer', () => new Response('{', { status: 201 }), UNSURE],
  ];
  for (const [what, make, said] of cases) {
    const { view, seen } = await page(make);
    await fill(view, 'Scout');
    const lists = () => seen.asked.filter((url) => url === '/api/bots').length - seen.made;
    const before = lists();
    submit(view);
    await view.settle();
    assert.ok(words(view.tree).includes(said), what);
    // A bot that may have been made is looked for in the list again.
    assert.equal(lists() - before, said === UNSURE ? 1 : 0, what);
    assert.equal(name(view).props.value, 'Scout', `${what}: what was typed is kept`);
    // It can be tried again, and closing clears what was said.
    assert.equal(createButton(view).props.disabled, false, what);
    submit(view);
    await view.settle();
    assert.equal(seen.made, 2, what);
    globalThis.trapped.escape();
    await view.settle();
    await open(view);
    assert.ok(!words(view.tree).includes(said), `${what}: gone after closing`);
  }
});

test('a failure that comes after closing is said the next time, with the name', async () => {
  const cases = [
    [json(500, {}), 'Could not make Scout.'],
    [new Response('{', { status: 201 }), 'Could not confirm that Scout was made. Look at the list before you try again.'],
  ];
  for (const [reply, said] of cases) {
    const answer = held();
    const { view } = await page(() => answer.promise);
    await fill(view, 'Scout');
    submit(view);
    await view.settle();
    globalThis.trapped.escape();
    await view.settle();
    answer.give(reply);
    await view.settle();
    await open(view);
    assert.ok(words(view.tree).includes(said), said);
    assert.equal(name(view).props.value, 'Scout');
  }
});

test('focus goes to the name field, after the trap has noted the button', () => {
  const source = readFileSync(new URL('./AgentHubView.tsx', import.meta.url), 'utf8');
  const trapped = source.indexOf('useFocusTrap(newBotDialog, showNewBotModal,');
  const named = source.indexOf('if (showNewBotModal) newNameInput.current?.focus();');
  assert.ok(trapped > 0 && named > trapped, 'the field is focused after the trap is set up');
  assert.match(source, /<input\s+ref=\{newNameInput\}/);
  // It would run before the trap, which would then return there on closing.
  assert.doesNotMatch(source, /autoFocus/);
});
