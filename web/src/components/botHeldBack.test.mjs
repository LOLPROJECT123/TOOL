// A message, hand-off or channel post that did not go, on the real components.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The components also import React itself, which the stand-in does not give.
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
const { TeamWorkspacePanel } = await import('./TeamWorkspacePanel.tsx');
const { HELD_BACK_NOTICE, UNCONFIRMED_NOTICE, postMessage } = await import('./botSend.ts');
const { MAY_STILL_RUN } = await import('../stops.ts');
// What the page adds to a lost answer.
const lostSaid = (said) => `${said} ${MAY_STILL_RUN}`;

const json = (status, body) => new Response(JSON.stringify(body), { status });
const event = (value) => ({ preventDefault() {}, target: { value } });
const lost = () => Promise.reject(new TypeError('lost'));
const heldBack = () => json(200, { held_back: true, notice: 'Looks like a key. Not sent.' });

const bot = (id, name) => ({
  id, name, job: 'Helps', shape: 'waddle', color: '#000000', harness_adapter: 'native_gateway',
  provider: 'ollama', model: 'qwen3', status: 'idle', created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
});
const line = (id, content) => ({ id, role: 'assistant', sender_handle: 'x', sender_kind: 'bot', content, created_at: '2026-12-24T00:00:00Z' });

/** Two bots and two channels; what is posted waits for `post`, by default. */
function gateway({ post, slow = {}, stores, unreadable } = {}) {
  const seen = { posts: [], reads: [] };
  const stored = {};
  const turn = held();
  globalThis.fetch = async (url, init) => {
    if (url === '/api/model-picker') return json(200, { entries: [] });
    if (init?.method === 'POST') {
      const body = JSON.parse(init.body);
      seen.posts.push({ url, body });
      const of = /\/api\/(?:bots|channels)\/([^/]+)\//.exec(url)?.[1];
      // What the gateway writes down before it runs a bot.
      if (stores && of) (stored[of] ??= []).push({ ...line(`new-${seen.posts.length}`, ''), ...stores(body) });
      return post ? post(url) : turn.promise;
    }
    seen.reads.push(url);
    if (url === '/api/bots') return json(200, { bots: [bot('superbot', 'Alpha'), bot('b2', 'Beta')] });
    if (url === '/api/channels') {
      return json(200, { channels: ['c1', 'c2'].map((id) => ({ id, name: `room-${id}`, member_bot_ids: [] })) });
    }
    const of = /\/api\/(?:bots|channels)\/([^/]+)\/messages/.exec(url)?.[1];
    if (of) {
      await slow[of]?.promise;
      if (unreadable && seen.posts.length) return unreadable();
      return json(200, { messages: [line(`m-${of}`, `stored in ${of}`), ...(stored[of] ?? [])] });
    }
    return json(200, {});
  };
  return { seen, give: turn.give };
}

const box = (view) => find(view.tree, (e) => e.type === 'input' && /^Message /.test(e.props.placeholder));
const alerts = (view) => elements(view.tree).filter((e) => e.props.role === 'alert').map(words);
const shown = (view) => elements(view.tree).filter((e) => e.props.content !== undefined).map((e) => e.props.content);
// A bot in the list, and the hand-off button to it, both carry its name.
const botButton = (view, name, handOff) =>
  find(view.tree, (e) => e.type === 'button' && words(e).includes(name) && 'disabled' in e.props === handOff);
const open = async (view, name) => {
  botButton(view, name, false).props.onClick();
  await view.settle();
};
const type = async (view, text) => {
  box(view).props.onChange(event(text));
  await view.settle();
};
const submit = async (view, label) => {
  find(view.tree, (e) => e.type === 'form' && words(e).includes(label)).props.onSubmit(event());
  await view.settle();
};

async function chat(options) {
  const g = gateway(options);
  const view = mount(AgentHubView);
  await view.settle();
  return { ...g, view };
}

test('what an answer means for a send', async () => {
  for (const [reply, sent, notice] of [
    [() => json(200, { id: 'm' }), true, ''],
    [heldBack, false, 'Looks like a key. Not sent.'],
    [() => json(200, { held_back: true, notice: ' ' }), false, HELD_BACK_NOTICE],
    [() => json(200, { held_back: 'true' }), true, ''],
    [() => json(403, { error: 'Only the owner can do that.' }), false, 'Could not send: Only the owner can do that.'],
    [() => json(500, {}), false, 'Could not send: HTTP 500'],
    [() => new Response('<html>', { status: 200 }), false, UNCONFIRMED_NOTICE],
    [lost, false, UNCONFIRMED_NOTICE],
  ]) {
    globalThis.fetch = async () => reply();
    const result = await postMessage('/api/x', {});
    assert.deepEqual([result.sent, result.notice], [sent, notice]);
  }
});

for (const [how, reply, said] of [
  ['held back', heldBack, 'Looks like a key. Not sent.'],
  ['refused', () => json(500, { error: 'No model.' }), 'Could not send: No model.'],
  ['lost', lost, lostSaid(UNCONFIRMED_NOTICE)],
]) {
  test(`a bot's chat: a message ${how} puts the words back, says so and reads the chat again`, async () => {
    const { view, seen } = await chat({ post: reply });
    const before = seen.reads.length;
    await type(view, 'my words');
    await submit(view, 'Send');
    assert.equal(box(view).props.value, 'my words');
    assert.deepEqual(alerts(view), [said]);
    const read = seen.reads.slice(before);
    assert.ok(read.includes('/api/bots/superbot/messages') && read.includes('/api/bots'), read.join());
  });
}

test("a bot's chat: an accepted message leaves the box empty, and the old notice goes", async () => {
  let n = 0;
  const { view } = await chat({ post: () => (n++ ? json(200, { id: 'm' }) : heldBack()) });
  await type(view, 'first');
  await submit(view, 'Send');
  await submit(view, 'Send');
  assert.equal(box(view).props.value, '');
  assert.deepEqual(alerts(view), []);
});

test("a bot's chat: words typed while waiting are kept", async () => {
  const { view, give } = await chat();
  await type(view, 'first');
  await submit(view, 'Send');
  await type(view, 'second');
  give(heldBack());
  await view.settle();
  assert.equal(box(view).props.value, 'first second');
});

test('words that did not go stay with their bot', async () => {
  const { view, give, seen } = await chat();
  await type(view, 'for alpha');
  await submit(view, 'Send');
  await open(view, 'Beta');
  const before = seen.reads.length;
  give(heldBack());
  await view.settle();
  assert.equal(box(view).props.value, '');
  assert.deepEqual(alerts(view), []);
  // The other bot's conversation is not read over the one on screen.
  assert.ok(!seen.reads.slice(before).some((url) => url.includes('superbot')));
  assert.deepEqual(shown(view), ['stored in b2']);
  await open(view, 'Alpha');
  assert.equal(box(view).props.value, 'for alpha');
  assert.deepEqual(alerts(view), ['Looks like a key. Not sent.']);
  await open(view, 'Beta');
  assert.equal(box(view).props.value, '');
});

test('each bot has its own notice', async () => {
  let n = 0;
  const { view } = await chat({ post: () => (n++ ? json(403, { error: 'Beta may not.' }) : heldBack()) });
  await type(view, 'for alpha');
  await submit(view, 'Send');
  await open(view, 'Beta');
  await type(view, 'for beta');
  await submit(view, 'Send');
  assert.deepEqual(alerts(view), ['Could not send: Beta may not.']);
  await open(view, 'Alpha');
  assert.deepEqual(alerts(view), ['Looks like a key. Not sent.']);
});

test('the chat of the bot that was left is gone while the next one is read', async () => {
  const { view } = await chat({ slow: { b2: held() } });
  await open(view, 'Beta');
  assert.deepEqual(shown(view), []);
});

test('a slow read of the bot that was left does not show under the next one', async () => {
  const slow = { superbot: held() };
  const { view } = await chat({ slow });
  await open(view, 'Beta');
  slow.superbot.give();
  await view.settle();
  assert.deepEqual(shown(view), ['stored in b2']);
});

test('a hand-off that is held back is said, until the next one', async () => {
  let n = 0;
  const { view, seen } = await chat({ post: () => (n++ ? json(200, {}) : heldBack()) });
  const handOff = async () => {
    botButton(view, 'Beta', true).props.onClick();
    await view.settle();
  };
  await handOff();
  assert.match(seen.posts[0].url, /superbot\/delegate$/);
  assert.deepEqual(alerts(view), ['Looks like a key. Not sent.']);
  await handOff();
  assert.deepEqual(alerts(view), []);
});

async function channel(options) {
  const g = gateway(options);
  const view = mount(TeamWorkspacePanel);
  await view.settle();
  return { ...g, view };
}
const pick = async (view, id) => {
  find(view.tree, (e) => e.type === 'select' && elements(e).some((o) => o.props.value === 'c2')).props.onChange(event(id));
  await view.settle();
};

for (const [how, reply, said] of [
  ['held back', heldBack, 'Looks like a key. Not sent.'],
  ['refused', () => json(403, { error: 'Not allowed.' }), 'Could not send: Not allowed.'],
  ['lost', lost, lostSaid(UNCONFIRMED_NOTICE)],
]) {
  test(`a channel: a post ${how} leaves the box, says so and reads the channel again`, async () => {
    const { view, seen } = await channel({ post: reply });
    await type(view, 'my post');
    const before = seen.reads.length;
    await submit(view, 'Post to Channel');
    assert.equal(box(view).props.value, 'my post');
    assert.deepEqual(alerts(view), [said]);
    assert.ok(seen.reads.slice(before).includes('/api/channels/c1/messages'));
  });
}

test('a channel: the box is emptied of an accepted post, not of what was typed since', async () => {
  for (const [typed, left] of [[null, ''], ['my post and more', 'my post and more']]) {
    const { view, give } = await channel();
    await type(view, 'my post');
    await submit(view, 'Post to Channel');
    if (typed) await type(view, typed);
    give(json(200, { id: 'm' }));
    await view.settle();
    assert.equal(box(view).props.value, left);
  }
});

test('a channel: the notice and the messages stay with their channel', async () => {
  const { view, give } = await channel();
  await submit(view, 'Post to Channel');
  await pick(view, 'c2');
  give(heldBack());
  await view.settle();
  assert.deepEqual(alerts(view), []);
  assert.deepEqual(shown(view), ['stored in c2']);
  await pick(view, 'c1');
  assert.deepEqual(alerts(view), ['Looks like a key. Not sent.']);
});

test('a slow read of the channel that was left does not show under the next one', async () => {
  const slow = { c1: held() };
  const { view } = await channel({ slow });
  await pick(view, 'c2');
  slow.c1.give();
  await view.settle();
  assert.deepEqual(shown(view), ['stored in c2']);
});

// How the gateway writes down a message, a hand-off and a channel post.
const asMessage = (body) => ({ sender: 'user', content: body.content });
const asHandOff = (body) => ({ sender: 'handoff', content: `Handed off to **Beta**: ${body.task}` });
const asPost = (body) => ({ sender_kind: 'human', content: body.content });
const noModel = () => json(422, { error: 'No model.' });
const UNSEEN =
  'Could not confirm that your message was sent. It may be in the chat without being shown here. A paid model may still bill it.';
const cannotTell = (reason) => `${UNSEEN} The gateway said: ${reason}`;

for (const [how, reply, said] of [
  ['refused', noModel, 'Your message is in the chat, but Alpha did not reply: No model.'],
  ['lost', lost, 'Your message is in the chat, but the answer was lost. Alpha may have replied or may still be working. A paid model may still bill it.'],
]) {
  test(`a bot's chat: a stored message whose answer is ${how} is not put back to be sent twice`, async () => {
    const { view } = await chat({ post: reply, stores: asMessage });
    await type(view, 'my words');
    await submit(view, 'Send');
    assert.equal(box(view).props.value, '');
    assert.deepEqual(alerts(view), [said]);
    assert.ok(shown(view).includes('my words'));
  });
}

test("a bot's chat: the same words sent before do not count", async () => {
  let n = 0;
  let write = true;
  const { view } = await chat({
    post: () => (n++ ? noModel() : json(200, { id: 'm' })),
    stores: (body) => (write ? asMessage(body) : { sender: 'bot', content: 'other' }),
  });
  await type(view, 'again');
  await submit(view, 'Send');
  write = false;
  await type(view, 'again');
  await submit(view, 'Send');
  assert.equal(box(view).props.value, 'again');
  assert.deepEqual(alerts(view), ['Could not send: No model.']);
});

for (const [how, unreadable] of [['refuses', () => json(500, {})], ['does not answer', lost]]) {
  test(`a bot's chat: words go back when the chat ${how} the read`, async () => {
    const { view } = await chat({ post: noModel, stores: asMessage, unreadable });
    await type(view, 'my words');
    await submit(view, 'Send');
    assert.equal(box(view).props.value, 'my words');
    assert.deepEqual(alerts(view), [cannotTell('No model.')]);
  });
}

// More lines than the gateway lists: it gives the oldest 200.
const full = () => json(200, { messages: Array.from({ length: 200 }, (_, i) => line(`old-${i}`, `old ${i}`)) });

test("a bot's chat: 200 lines without the message cannot be told from a stored one", async () => {
  const send = async (view) => {
    await type(view, 'my words');
    await submit(view, 'Send');
  };
  const handOff = async (view) => {
    botButton(view, 'Beta', true).props.onClick();
    await view.settle();
  };
  for (const [go, left] of [[send, 'my words'], [handOff, '']]) {
    const { view } = await chat({ post: noModel, unreadable: full });
    await go(view);
    assert.equal(box(view).props.value, left);
    assert.deepEqual(alerts(view), [cannotTell('No model.')]);
  }
});

test("a bot's chat: a lost answer with 200 lines does not say to look at the messages", async () => {
  const { view } = await chat({ post: lost, unreadable: full });
  await type(view, 'my words');
  await submit(view, 'Send');
  assert.equal(box(view).props.value, 'my words');
  assert.deepEqual(alerts(view), [`${UNSEEN} It may still be running.`]);
});

test('a hand-off: a lost answer with 200 lines says it may be there unseen', async () => {
  const { view } = await chat({ post: lost, unreadable: full });
  botButton(view, 'Beta', true).props.onClick();
  await view.settle();
  assert.deepEqual(alerts(view), [`${UNSEEN} It may still be running.`]);
});

test('a channel: a lost answer with 200 lines says it may be there unseen', async () => {
  const { view } = await channel({ post: lost, unreadable: full });
  await type(view, 'my post');
  await submit(view, 'Post to Channel');
  assert.equal(box(view).props.value, 'my post');
  assert.deepEqual(alerts(view), [`${UNSEEN} It may still be running.`]);
});

test('an answer given before anything is stored is still "Could not send"', async () => {
  for (const status of [400, 401, 403, 404, 413, 415]) {
    const { view } = await chat({ post: () => json(status, { error: 'No.' }), unreadable: lost });
    await type(view, 'my words');
    await submit(view, 'Send');
    assert.deepEqual(alerts(view), ['Could not send: No.'], String(status));
  }
});

test('known lines are not kept past a send', async () => {
  let posts = 0;
  const { view } = await chat({
    post: () => (posts++ ? noModel() : json(200, { id: 'm' })),
    stores: (body) => (posts ? { sender: 'bot', content: 'other' } : asMessage(body)),
    // The read after the first send fails; the next one shows its line.
    unreadable: () =>
      posts === 1 ? json(500, {}) : json(200, { messages: [{ ...line('first', 'again'), sender: 'user' }] }),
  });
  await type(view, 'again');
  await submit(view, 'Send');
  await type(view, 'again');
  await submit(view, 'Send');
  assert.equal(box(view).props.value, 'again');
  assert.deepEqual(alerts(view), [cannotTell('No model.')]);
});

test('the notice names the bot the message was for', async () => {
  const { view } = await chat({ post: noModel, stores: asMessage });
  await open(view, 'Beta');
  await type(view, 'my words');
  await submit(view, 'Send');
  assert.deepEqual(alerts(view), ['Your message is in the chat, but Beta did not reply: No model.']);
});

test('a new line that is not the hand-off does not count as it', async () => {
  const { view } = await chat({ post: noModel, stores: () => ({ sender: 'bot', content: 'something else' }) });
  botButton(view, 'Beta', true).props.onClick();
  await view.settle();
  assert.deepEqual(alerts(view), ['Could not send: No model.']);
});

test('a channel just made has no lines, so a lost first post is found in it', async () => {
  const stored = [];
  globalThis.fetch = async (url, init) => {
    if (init?.method === 'POST') {
      if (url === '/api/channels') return json(201, { id: 'c9' });
      stored.push({ ...line('new', JSON.parse(init.body).content), sender_kind: 'human' });
      return lost();
    }
    return json(200, url.endsWith('/messages') ? { messages: stored } : { channels: [] });
  };
  const view = mount(TeamWorkspacePanel);
  await view.settle();
  await type(view, 'my post');
  await submit(view, 'Post to Channel');
  assert.equal(box(view).props.value, '');
  assert.match(alerts(view).join(), /^Your post is in the channel, but the answer was lost/);
});

for (const [how, reply, said] of [
  ['refused', noModel, 'The task was handed off, but no result came back: No model.'],
  ['lost', lost, 'The task was handed off, but the answer was lost. The other bot may have replied or may still be working. A paid model may still bill it.'],
]) {
  test(`a hand-off that was stored and is ${how} is said as handed off`, async () => {
    const { view } = await chat({ post: reply, stores: asHandOff });
    botButton(view, 'Beta', true).props.onClick();
    await view.settle();
    assert.deepEqual(alerts(view), [said]);
  });
}

const suggest = async (view) => {
  find(view.tree, (e) => e.type === 'button' && words(e).trim() === 'What do you remember?').props.onClick();
  await view.settle();
};

test("the suggestion button leaves what is typed alone, sent or not", async () => {
  for (const reply of [() => json(200, { id: 'm' }), heldBack, noModel]) {
    const { view } = await chat({ post: reply });
    await type(view, 'half typed');
    await suggest(view);
    assert.equal(box(view).props.value, 'half typed');
  }
});

test('a channel: a stored post whose answer is lost empties the box', async () => {
  const { view } = await channel({ post: lost, stores: asPost });
  await type(view, 'my post');
  await submit(view, 'Post to Channel');
  assert.equal(box(view).props.value, '');
  assert.deepEqual(alerts(view), ['Your post is in the channel, but the answer was lost. Bots you named may have replied or may still be working. A paid model may still bill it.']);
});

test('a channel: the bots that did not reply are named', async () => {
  const errors = [{ bot: 'developer', error: 'No model.' }, { bot: 'qa-scout-1a2b3c', error: '<b>Local Only</b>' }];
  const { view } = await channel({ post: () => json(201, { message: {}, agent_errors: errors }) });
  await type(view, 'my post');
  await submit(view, 'Post to Channel');
  assert.equal(box(view).props.value, '');
  assert.deepEqual(alerts(view), [
    'Your post is in the channel, but not every bot replied. @developer: No model. @qa-scout: <b>Local Only</b>',
  ]);
});

test('a channel: the old notice goes at the next post', async () => {
  let n = 0;
  const { view } = await channel({ post: () => (n++ ? new Promise(() => {}) : heldBack()) });
  await submit(view, 'Post to Channel');
  await submit(view, 'Post to Channel');
  assert.deepEqual(alerts(view), []);
});

for (const [how, made] of [
  ['is refused', () => json(500, { id: 'c9' })],
  ['answers without a channel', () => json(200, {})],
]) {
  test(`a channel: when making the first one ${how}, that is said and nothing is posted`, async () => {
    const posts = [];
    globalThis.fetch = async (url, init) => {
      if (init?.method !== 'POST') return json(200, { channels: [] });
      posts.push(url);
      return url === '/api/channels' ? made() : json(200, {});
    };
    const view = mount(TeamWorkspacePanel);
    await view.settle();
    await type(view, 'my post');
    await submit(view, 'Post to Channel');
    assert.deepEqual(posts, ['/api/channels']);
    assert.deepEqual(alerts(view), ['Could not send: no channel could be opened.']);
    assert.equal(box(view).props.value, 'my post');
  });
}

test('the words are never put in storage, the address or the log', () => {
  for (const name of ['AgentHubView.tsx', 'TeamWorkspacePanel.tsx', 'botSend.ts']) {
    const source = readFileSync(new URL(name, import.meta.url), 'utf8');
    assert.doesNotMatch(source, /\b(localStorage|sessionStorage|indexedDB|console\.\w+|window\.location|pushState|replaceState)\b/, name);
  }
});
