// What a bot can be given, and the two model lists on the real component.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { button, elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const react = 'export default {}; export const { useState, useRef, useEffect } = globalThis.standInReact;';
// The focus trap needs a real page; newBotDialog.test.mjs looks at how it is used.
const trap = 'export const useFocusTrap = () => {};';
registerHooks({
  resolve: (specifier, context, next) => {
    const stand = specifier === 'react' ? react : specifier === '../i18n/a11y' ? trap : null;
    return stand ? { url: `data:text/javascript,${encodeURIComponent(stand)}`, shortCircuit: true } : next(specifier, context);
  },
});

const { AgentHubView } = await import('./AgentHubView.tsx');
const {
  BUILTIN, BUILTIN_HINT, LIST_READING, LIST_UNREAD, LOCAL_ONLY, OWN_SERVER, PAID_OFF, STILL_LOOKING,
  chosen, choiceKey, editChoices, firstChoice, listLines, offered, readModelList,
} = await import('./botModels.ts');

const entry = (provider, model_id, more = {}) => ({
  provider, model_id, name: model_id, paid: false, running: true, endpoint: null, group: 'device',
  not_for_chat: null, file_check: null, allowed_by_privacy: true, ...more,
});
const ollama = (id, more) => entry('ollama', id, { endpoint: 'http://127.0.0.1:11434/v1', ...more });
const llama = (id, more) => entry('llamacpp', id, { endpoint: 'http://127.0.0.1:8080/v1', ...more });
const lmstudio = (id, more) => entry('lmstudio', id, { endpoint: 'http://127.0.0.1:1234/v1', ...more });
const paid = entry('openrouter', 'openai/gpt-4.1', { name: 'GPT-4.1 (OpenRouter)', paid: true, group: 'api' });
const stub = entry('local_builtin', 'qwen3-4b-local', {
  name: 'Built-in diagnostic (not a real model)', not_for_chat: 'It only echoes text for testing.',
});
const answer = (entries, allow_paid = false) => ({ entries, allow_paid });
const list = (entries, allow) => readModelList(answer(entries, allow));
const ids = (choices) => choices.map((c) => c.model);

test('paid models are offered only when the picker says they are allowed', () => {
  const entries = [paid, ollama('a'), stub];
  assert.deepEqual(ids(offered(list(entries, true))), ['a', BUILTIN.model, paid.model_id]);
  for (const allow of [false, undefined, 'true', 1, null]) {
    const read = readModelList({ entries, allow_paid: allow });
    assert.equal(read.allowPaid, false, String(allow));
    assert.deepEqual(ids(offered(read)), ['a', BUILTIN.model], String(allow));
  }
});

test('an unreadable answer offers only the built-in model', () => {
  for (const reply of [null, 'no', {}, { entries: {} }, { allow_paid: true }]) {
    assert.equal(readModelList(reply), null);
  }
  assert.deepEqual(offered(null), [BUILTIN]);
  assert.deepEqual(chosen(null, choiceKey({ provider: 'openrouter', model: 'x' })), BUILTIN);
});

test('only models a turn can reach are offered', () => {
  const entries = [
    ollama('a'), llama('b'), lmstudio('c'),
    llama('own', { hosted: true, endpoint: 'http://127.0.0.1:50123/v1' }),
    llama('elsewhere-port', { endpoint: 'http://127.0.0.1:9999/v1' }),
    llama('file', { endpoint: null, running: false }),
    lmstudio('stopped', { running: false }),
    ollama('embed', { not_for_chat: 'It is an embedding model, not a chat model.' }),
    ollama('blocked', { file_check: { status: 'suspicious', blocked: true } }),
    ollama('unread', { file_check: { status: 'unreadable', blocked: false } }),
    ollama('barred', { allowed_by_privacy: false }),
    entry('vllm', 'v', { endpoint: 'http://127.0.0.1:8000/v1' }),
    stub,
  ];
  assert.deepEqual(ids(offered(list(entries, true))), ['a', 'b', 'c', BUILTIN.model]);
});

test('the first choice is a model on this computer, else the built-in one, never a paid one', () => {
  assert.equal(firstChoice(list([paid, stub, llama('b')], true)).model, 'b');
  assert.equal(firstChoice(list([paid, stub], true)).model, BUILTIN.model);
  assert.equal(firstChoice(list([ollama('far:cloud', { paid: true, group: 'api' })], true)).model, BUILTIN.model);
  assert.equal(firstChoice(list([ollama('x', { refusals_removed: 'name' }), stub], true)).model, BUILTIN.model);
});

test('a model that may not fit or may be split is listed but not preselected', () => {
  const read = list([ollama('big', { fit: { badge: 'too_large' } }), ollama('parts', { split_unknown: true }), ollama('ok'), stub]);
  assert.deepEqual(ids(offered(read)), ['big', 'parts', 'ok', BUILTIN.model]);
  assert.equal(firstChoice(read).model, 'ok');
});

test('a model whose location is unknown is marked so and not offered', () => {
  const far = ollama('far', { device: 'Location unknown', paid: true, group: 'api' });
  const read = list([far, stub], true);
  assert.deepEqual(ids(offered(read)), [BUILTIN.model]);
  assert.equal(editChoices(read, { provider: 'ollama', model: 'far' })[0].label, 'far (location not known)');
});

test('engines of your own are never marked paid', () => {
  for (const provider of ['vllm', 'basalt', 'magnitude']) {
    const stored = { provider, model: 'm' };
    assert.equal(editChoices(list([stub]), stored)[0].label, 'm (not in the list)', provider);
    const listed = list([entry(provider, 'm', { paid: true }), stub], true);
    assert.equal(editChoices(listed, stored)[0].label, 'm (not in the list)', provider);
    assert.deepEqual(ids(offered(listed)), [BUILTIN.model], provider);
  }
});

test('what is said about the list', () => {
  assert.deepEqual(listLines(null, false), [LIST_READING]);
  assert.deepEqual(listLines(null, true), [LIST_UNREAD]);
  assert.deepEqual(listLines(list([]), false), [STILL_LOOKING]);
  assert.deepEqual(listLines(list([stub]), false), [PAID_OFF]);
  assert.deepEqual(listLines(list([stub], true), false), []);
  for (const allow_paid of [false, true]) {
    const locked = readModelList({ entries: [stub], allow_paid, privacy_class: 'local_only' });
    assert.deepEqual(listLines(locked, false), [LOCAL_ONLY]);
  }
});

test('names are the ones the picker gives', () => {
  const read = list([ollama('a', { name: 'Alpha 7B' }), lmstudio('a2', { name: 'Alpha 7B' }), stub, paid], true);
  assert.deepEqual(offered(read).map((c) => c.label), [
    'Alpha 7B · ollama', 'Alpha 7B · lmstudio', stub.name, 'GPT-4.1 (OpenRouter) (paid)',
  ]);
});

test('the edit list always holds the stored model', () => {
  const gone = { provider: 'ollama', model: 'removed' };
  // An unfinished look says nothing about what is missing.
  assert.equal(editChoices(list([]), gone)[0].label, 'removed');
  assert.equal(editChoices(list([stub]), gone)[0].label, 'removed (not in the list)');
  const stored = { provider: paid.provider, model: paid.model_id };
  assert.equal(editChoices(list([paid, stub]), stored)[0].label, 'GPT-4.1 (OpenRouter) (paid)');
  assert.equal(editChoices(list([stub]), stored)[0].label, 'openai/gpt-4.1 (paid) (not in the list)');
  assert.equal(editChoices(null, stored)[0].label, 'openai/gpt-4.1 (paid)');
  for (const read of [null, list([stub]), list([paid, stub]), list([paid, stub], true)]) {
    assert.equal(editChoices(read, stored).filter((c) => choiceKey(c) === choiceKey(stored)).length, 1);
  }
  // With paid models off, no other paid model comes with it.
  const other = entry('openai', 'gpt-4.1', { paid: true, group: 'api' });
  assert.deepEqual(ids(editChoices(list([paid, other, stub]), stored)), [paid.model_id, BUILTIN.model]);
});

test('no fixed list of paid models is left in the page', () => {
  const page = readFileSync(new URL('./AgentHubView.tsx', import.meta.url), 'utf8');
  assert.doesNotMatch(page, /MODEL_OPTIONS|gemini|openrouter|gpt-|claude-sonnet|deepseek|qwen/i);
});

// ---- The page. ----

const json = (status, body) => new Response(JSON.stringify(body), { status });
const event = (value) => ({ preventDefault() {}, target: { value } });
const bot = {
  id: 'b1', name: 'Helper', job: 'Helps', avatar_shape: 'waddle', avatar_color: '#000000', harness_adapter: 'native_gateway',
  provider: 'openrouter', model: 'openai/gpt-4.1', status: 'idle', is_main: true, screen_enabled: true, created_at: '2026-12-24T00:00:00Z',
};

/** The page with one bot, on a paid model unless said; `picker` answers the model list. */
async function page(picker, onPage = bot) {
  const seen = { lists: 0, posts: [] };
  globalThis.fetch = async (url, init) => {
    if (url === '/api/model-picker') {
      seen.lists += 1;
      return picker();
    }
    if (init?.method === 'POST') {
      seen.posts.push({ url, body: JSON.parse(init.body) });
      return url === '/api/bots' ? json(201, { ...bot, id: 'b2' }) : json(200, {});
    }
    if (url === '/api/bots') return json(200, { bots: [onPage] });
    // A bot with nothing said, remembered or scheduled.
    return json(200, { messages: [], memories: [], routines: [] });
  };
  const view = mount(AgentHubView);
  await view.settle();
  return { view, seen };
}
const read = () => json(200, answer([paid, ollama('a'), ollama('z'), stub]));
const selects = (view) => elements(view.tree).filter((e) => e.type === 'select');
const newSelect = (view) => selects(view).find((e) => e.props['aria-label'] === 'Model');
const editSelect = (view) => selects(view).find((e) => words(e).includes('(paid)'));
const open = async (view) => {
  button(view.tree, '+ New Bot').props.onClick();
  await view.settle();
};
const create = async (view) => {
  find(view.tree, (e) => e.type === 'input' && e.props.required).props.onChange(event('Scout'));
  await view.settle();
  find(view.tree, (e) => e.type === 'form' && words(e).includes('Create Bot')).props.onSubmit(event());
  await view.settle();
};

test('the page reads the list once when it opens, and changes no model', async () => {
  const { view, seen } = await page(read);
  assert.equal(seen.lists, 1);
  assert.equal(editSelect(view).props.value, choiceKey(bot));
  assert.match(words(editSelect(view)), /GPT-4\.1 \(OpenRouter\) \(paid\)/);
  assert.deepEqual(seen.posts, []);
});

test('the dialog sends a model on this computer, and the next dialog starts fresh', async () => {
  const { view, seen } = await page(read);
  await open(view);
  assert.ok(words(view.tree).includes(PAID_OFF));
  assert.ok(!words(view.tree).includes(LIST_UNREAD));
  assert.ok(!words(view.tree).includes(OWN_SERVER));
  newSelect(view).props.onChange(event(choiceKey({ provider: 'ollama', model: 'z' })));
  await view.settle();
  await create(view);
  assert.equal(seen.posts[0].body.provider, 'ollama');
  assert.equal(seen.posts[0].body.model, 'z');
  await open(view);
  assert.equal(newSelect(view).props.value, choiceKey({ provider: 'ollama', model: 'a' }));
});

test('a list that is slow or fails leaves the chat usable and offers the built-in model', async () => {
  for (const picker of [() => held().promise, () => json(403, {}), () => Promise.reject(new TypeError('lost'))]) {
    const { view, seen } = await page(picker);
    find(view.tree, (e) => e.type === 'input' && e.props.ref).props.onChange(event('Hello'));
    await view.settle();
    find(view.tree, (e) => e.type === 'form' && words(e).includes('Send')).props.onSubmit(event());
    await view.settle();
    assert.match(seen.posts[0].url, /b1\/messages$/);
    await open(view);
    assert.equal(newSelect(view).props.value, choiceKey(BUILTIN));
  }
});

test('a list still being read is not called unreadable', async () => {
  const { view } = await page(() => held().promise);
  await open(view);
  assert.ok(words(view.tree).includes(LIST_READING));
  assert.ok(!words(view.tree).includes(LIST_UNREAD));
});

test('a list that failed is called unreadable', async () => {
  const { view } = await page(() => json(500, {}));
  await open(view);
  assert.ok(words(view.tree).includes(LIST_UNREAD));
  assert.ok(!words(view.tree).includes(LIST_READING));
});

// The edit list is the only one with a focus handler.
const storedList = (view) => find(view.tree, (e) => e.type === 'select' && e.props.onFocus);

test('a new opening after a failed read says reading, not failed', async () => {
  let n = 0;
  const { view } = await page(() => (n++ ? held().promise : json(500, {})));
  assert.ok(words(view.tree).includes(LIST_UNREAD));
  await open(view);
  assert.ok(words(view.tree).includes(LIST_READING));
  assert.ok(!words(view.tree).includes(LIST_UNREAD));
});

test('after a failed read the edit list says so, and focus reads again', async () => {
  let n = 0;
  const { view, seen } = await page(() => (n++ ? read() : json(500, {})));
  // The dialog is closed: the line is the one by the edit list.
  assert.ok(words(view.tree).includes(LIST_UNREAD));
  storedList(view).props.onFocus();
  await view.settle();
  assert.equal(seen.lists, 2);
  assert.ok(!words(view.tree).includes(LIST_UNREAD));
  assert.ok(words(storedList(view)).includes('GPT-4.1 (OpenRouter) (paid)'));
});

test('the routines tab says that routines are saved and not run', async () => {
  const { view } = await page(read);
  button(view.tree, 'routines').props.onClick();
  await view.settle();
  const shown = words(view.tree);
  assert.match(shown, /Routines saved for/);
  assert.ok(shown.includes("TOOL doesn't run these by itself yet. The bot is told about them when you write to it."), shown);
  assert.match(shown, /No routines saved yet\./);
  button(view.tree, 'Save Routine');
  assert.doesNotMatch(shown, /scheduled|cron routines|Add Routine/i);
});

test('the page says only what is done about secrets and memory', async () => {
  const { view } = await page(read);
  const shown = words(view.tree);
  assert.ok(shown.includes('A message that looks like it holds a password or key is held back.'), shown);
  assert.ok(shown.includes('Each Bot keeps its own memory.'), shown);
  assert.doesNotMatch(shown, /draft-before-send|guardrails|files (&|and) memory/i);
});

test('the page shows no bot screen and no screen switch', async () => {
  const { view, seen } = await page(read);
  const buttons = () => elements(view.tree).filter((e) => e.type === 'button').map(words);
  assert.ok(!buttons().some((label) => /screen|^Disable$|^Enable$/i.test(label)), buttons().join('|'));
  // The details drawer is open: its tabs are the three it has something for.
  button(view.tree, 'Hide Details');
  button(view.tree, 'routines');
  assert.doesNotMatch(words(view.tree), /screen|safety rail|take back control/i);
  assert.deepEqual(seen.posts, []);
});

test('an unfinished look is said as such, and read again on focus and when the dialog opens', async () => {
  let entries = [];
  const { view, seen } = await page(() => json(200, answer(entries)));
  assert.ok(words(view.tree).includes(STILL_LOOKING));
  assert.ok(!words(view.tree).includes('(not in the list)'));
  storedList(view).props.onFocus();
  await view.settle();
  assert.equal(seen.lists, 2);
  await open(view);
  assert.equal(seen.lists, 3);
  entries = [paid, stub];
  storedList(view).props.onFocus();
  await view.settle();
  assert.ok(!words(view.tree).includes(STILL_LOOKING));
  // A finished list is not read again on focus.
  storedList(view).props.onFocus();
  await view.settle();
  assert.equal(seen.lists, 4);
});

test('the edit list sends the provider and model of the line chosen', async () => {
  const { view, seen } = await page(() => json(200, answer([ollama('same'), lmstudio('same'), stub])));
  storedList(view).props.onChange(event(choiceKey({ provider: 'lmstudio', model: 'same' })));
  await view.settle();
  assert.deepEqual(seen.posts.map((p) => p.body), [{ provider: 'lmstudio', model: 'same' }]);
});

test('a bot is made and edited without a harness adapter or a screen setting, and no adapter is shown', async () => {
  const { view, seen } = await page(read, { ...bot, harness_adapter: 'codex_cli' });
  const absent = () => {
    assert.ok(!selects(view).some((e) => e.props['aria-label'] === 'Harness Adapter'));
    assert.doesNotMatch(words(view.tree), /harness|codex|claude code|hermes|grok build/i);
  };
  absent();
  storedList(view).props.onChange(event(choiceKey({ provider: 'ollama', model: 'a' })));
  await view.settle();
  await open(view);
  absent();
  await create(view);
  assert.equal(seen.posts.length, 2);
  for (const post of seen.posts) {
    assert.ok(!('harness_adapter' in post.body), JSON.stringify(post.body));
    assert.ok(!('screen_enabled' in post.body), JSON.stringify(post.body));
  }
});

test('an older read that answers last is ignored', async () => {
  const reads = [held(), held()];
  let n = 0;
  const { view } = await page(() => reads[n++].promise);
  await open(view);
  reads[1].give(json(200, answer([ollama('new'), stub])));
  await view.settle();
  reads[0].give(json(200, answer([ollama('old'), stub])));
  await view.settle();
  assert.equal(newSelect(view).props.value, choiceKey({ provider: 'ollama', model: 'new' }));
});

test('the dialog reads again and keeps no old list meanwhile', async () => {
  let n = 0;
  const { view, seen } = await page(() => (n++ ? held().promise : json(200, answer([paid, ollama('a'), stub], true))));
  await open(view);
  assert.equal(seen.lists, 2);
  assert.deepEqual(elements(newSelect(view)).filter((e) => e.type === 'option').map(words), [BUILTIN.label]);
});

test('allowed paid models are listed and nothing says they are off', async () => {
  const { view } = await page(() => json(200, answer([paid, ollama('a'), stub], true)));
  await open(view);
  assert.ok(words(newSelect(view)).includes('GPT-4.1 (OpenRouter) (paid)'));
  assert.ok(!words(view.tree).includes(PAID_OFF));
});

test('a bot on the built-in model is never shown by its id, and the chat says what it is', async () => {
  const onStub = { ...bot, provider: BUILTIN.provider, model: BUILTIN.model };
  const { view } = await page(read, onStub);
  assert.ok(words(view.tree).includes(BUILTIN_HINT));
  assert.ok(!words(view.tree).includes(BUILTIN.model));
  const other = await page(read);
  assert.ok(!words(other.view.tree).includes(BUILTIN_HINT));
});

test('a message written by the built-in model is shown under its name', async () => {
  const { view } = await page(read);
  const before = globalThis.fetch;
  globalThis.fetch = async (url, init) =>
    url.endsWith('/messages')
      ? json(200, { messages: [{ id: 'm', bot_id: 'b1', sender: 'bot', sender_label: 'Helper', content: 'hi', model_used: BUILTIN.model, created_at: bot.created_at }] })
      : before(url, init);
  find(view.tree, (e) => e.type === 'button' && words(e).trim() === 'What do you remember?').props.onClick();
  await view.settle();
  assert.ok(words(view.tree).includes(BUILTIN.label));
  assert.ok(!words(view.tree).includes(BUILTIN.model));
});

test("the dialog says that TOOL's own llama.cpp models are not for bots, only when there is one", async () => {
  const own = llama('own', { hosted: true, endpoint: 'http://127.0.0.1:50123/v1' });
  const { view } = await page(() => json(200, answer([own, stub])));
  await open(view);
  assert.ok(words(view.tree).includes(OWN_SERVER));
});
