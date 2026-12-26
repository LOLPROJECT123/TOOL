// Stop on a bot's chat and on a team channel, on the real components.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { button, elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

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
const { TeamsAndRouterView } = await import('./Phase2Views.tsx');
const { ImprovePromptButton } = await import('./ImprovePromptButton.tsx');
const { BOT_STOP_FAILED, BOT_STOPPED, CHANNEL_STOPPED, STOP_FAILED, TEAM_LOST, TEAM_STOPPED } = await import('../stops.ts');

const json = (status, body) => new Response(JSON.stringify(body), { status });
const event = (value) => ({ preventDefault() {}, target: { value } });

const bot = {
  id: 'b1', name: 'Helper', job: 'Helps', shape: 'waddle', color: '#000000', harness_adapter: 'native_gateway',
  provider: 'ollama', model: 'qwen3', status: 'idle', created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
};

/** Reads answer at once; the turn waits for `turn`; a stop answers `stop()`. */
function gateway(turn, stop) {
  globalThis.fetch = async (url, init) => {
    if (url.startsWith('/api/stops/')) return stop();
    if (url === '/api/model-picker') return new Response(JSON.stringify({ entries: [] }));
    if (init?.method === 'POST') return turn.promise;
    if (url === '/api/bots') return json(200, { bots: [bot] });
    if (url === '/api/channels') return json(200, { channels: [{ id: 'c1', name: 'general', member_bot_ids: ['b1'] }] });
    return json(200, {});
  };
}

const lost = () => {
  throw new TypeError('the answer to the stop is lost');
};

const places = [
  {
    where: "a bot's chat",
    Component: AgentHubView,
    stopped: BOT_STOPPED,
    async send(view) {
      find(view.tree, (e) => e.type === 'input' && e.props.ref).props.onChange(event('Hello'));
      await view.settle();
      find(view.tree, (e) => e.type === 'form' && words(e).includes('Send')).props.onSubmit(event());
      await view.settle();
    },
  },
  {
    where: 'a team run',
    Component: TeamsAndRouterView,
    stopped: TEAM_STOPPED,
    result: { admission: { action: 'ok', note: '' }, turns: [], decision_log: [], total_tokens: 0, total_cost_usd: 0 },
    async send(view) {
      button(view.tree, 'Run Team Project').props.onClick();
      await view.settle();
    },
  },
  {
    where: 'a team channel',
    Component: TeamWorkspacePanel,
    stopped: CHANNEL_STOPPED,
    async send(view) {
      find(view.tree, (e) => e.type === 'form' && words(e).includes('Post to Channel')).props.onSubmit(event());
      await view.settle();
    },
  },
];

const suggestion = { changed: true, improved: 'A better draft', model: 'qwen3' };

for (const [how, reply, then] of [
  ['the reply says it was stopped', () => json(409, { stopped: true }), /TOOL ended the request/],
  ['the suggestion arrives', () => json(200, suggestion), /better/],
]) {
  test(`Improve prompt: a lost Stop answer goes away when ${how}`, async () => {
    const turn = held();
    gateway(turn, lost);
    const view = mount(ImprovePromptButton, { text: 'A draft', onAccept() {} });
    await view.settle();
    button(view.tree, 'Improve').props.onClick();
    await view.settle();
    button(view.tree, 'Stop improving').props.onClick({ detail: 1 });
    await view.settle();
    assert.ok(words(view.tree).includes(STOP_FAILED), words(view.tree));
    turn.give(reply());
    await view.settle();
    assert.ok(!words(view.tree).includes(STOP_FAILED), words(view.tree));
    assert.match(words(view.tree), then);
    if (how === 'the suggestion arrives') {
      // Nor does it come back when the suggestion is turned down.
      button(view.tree, 'Reject').props.onClick();
      await view.settle();
      assert.ok(!words(view.tree).includes(STOP_FAILED), words(view.tree));
    }
    view.unmount();
  });
}

test('Improve prompt: a late suggestion after Stopped is not shown', async () => {
  const turn = held();
  gateway(turn, () => json(200, { state: 'stopped' }));
  const view = mount(ImprovePromptButton, { text: 'A draft', onAccept() {} });
  await view.settle();
  button(view.tree, 'Improve').props.onClick();
  await view.settle();
  button(view.tree, 'Stop improving').props.onClick({ detail: 1 });
  await view.settle();
  turn.give(json(200, suggestion));
  await view.settle();
  assert.match(words(view.tree), /TOOL ended the request/);
  assert.doesNotMatch(words(view.tree), /better/);
  view.unmount();
});

test('Improve prompt: when both answers are lost, plain words are announced', async () => {
  gateway({ get promise() { return Promise.reject(new TypeError('Failed to fetch')); } }, lost);
  const view = mount(ImprovePromptButton, { text: 'A draft', onAccept() {} });
  await view.settle();
  button(view.tree, 'Improve').props.onClick();
  await view.settle();
  const said = elements(view.tree).filter((e) => e.props.role === 'status').map(words);
  assert.deepEqual(said, ['The connection was lost. Improve prompt got no answer.']);
  assert.doesNotMatch(words(view.tree), /TypeError|Failed to fetch/);
  view.unmount();
});

for (const { where, Component, stopped, send, result = {} } of places) {
  test(`${where}: Stop says stopped only after the gateway does`, async () => {
    const turn = held();
    const stop = held();
    gateway(turn, () => stop.promise);
    const view = mount(Component);
    await view.settle();
    await send(view);
    button(view.tree, 'Stop').props.onClick({ detail: 1 });
    await view.settle();
    assert.ok(!words(view.tree).includes(stopped));
    assert.ok(button(view.tree, 'Stopping…').props.disabled);
    stop.give(json(200, { state: 'stopped' }));
    await view.settle();
    assert.ok(words(view.tree).includes(stopped), words(view.tree));
    turn.give(json(409, { stopped: true }));
    await view.settle();
    assert.ok(words(view.tree).includes(stopped), words(view.tree));
    view.unmount();
  });

  for (const [how, reply] of [
    ['the reply says it was stopped', () => json(409, { stopped: true })],
    ['the reply arrives', () => json(200, result)],
  ]) {
    test(`${where}: a lost Stop answer is said, and goes away when ${how}`, async () => {
      const turn = held();
      gateway(turn, lost);
      const view = mount(Component);
      await view.settle();
      await send(view);
      button(view.tree, 'Stop').props.onClick({ detail: 1 });
      await view.settle();
      assert.ok(words(view.tree).includes(BOT_STOP_FAILED), words(view.tree));
      turn.give(reply());
      await view.settle();
      assert.ok(!words(view.tree).includes(BOT_STOP_FAILED), words(view.tree));
      view.unmount();
    });
  }
}

// Stop and a message that was held back, together.
const heldBack = () => json(200, { held_back: true, notice: 'Looks like a key. Not sent.' });
const inBox = (view) => find(view.tree, (e) => e.type === 'input' && /^Message /.test(e.props.placeholder));
const alerts = (view) => elements(view.tree).filter((e) => e.props.role === 'alert').map(words);

// A team run takes no message of the owner's to a bot, so nothing is held back.
for (const { where, Component, stopped, send } of places.filter((p) => p.where !== 'a team run')) {
  test(`${where}: held back after a lost Stop answer is one alert and no Stop note`, async () => {
    const turn = held();
    gateway(turn, lost);
    const view = mount(Component);
    await view.settle();
    await send(view);
    const sent = inBox(view).props.value;
    button(view.tree, 'Stop').props.onClick({ detail: 1 });
    await view.settle();
    turn.give(heldBack());
    await view.settle();
    assert.deepEqual(alerts(view), ['Looks like a key. Not sent.']);
    assert.ok(!words(view.tree).includes(BOT_STOP_FAILED) && !words(view.tree).includes(stopped));
    assert.ok(inBox(view).props.value.length >= sent.length);
    view.unmount();
  });

  test(`${where}: a held-back answer after Stopped is not shown`, async () => {
    const turn = held();
    gateway(turn, () => json(200, { state: 'stopped' }));
    const view = mount(Component);
    await view.settle();
    await send(view);
    button(view.tree, 'Stop').props.onClick({ detail: 1 });
    await view.settle();
    turn.give(heldBack());
    await view.settle();
    assert.deepEqual(alerts(view), []);
    assert.ok(words(view.tree).includes(stopped));
    view.unmount();
  });
}

for (const [how, answerStop] of [
  ['the gateway says stopped', () => json(200, { state: 'stopped' })],
  ['only the reply says stopped', lost],
]) {
  test(`a team channel: words typed while waiting stay in the box when ${how}`, async () => {
    const turn = held();
    gateway(turn, answerStop);
    const view = mount(TeamWorkspacePanel);
    await view.settle();
    await places.find((p) => p.where === 'a team channel').send(view);
    inBox(view).props.onChange(event('typed since'));
    await view.settle();
    button(view.tree, 'Stop').props.onClick({ detail: 1 });
    await view.settle();
    turn.give(json(409, { stopped: true }));
    await view.settle();
    assert.equal(inBox(view).props.value, 'typed since');
    view.unmount();
  });
}

// Stop belongs to the chat or channel the run was started in.
/** Two bots and two channels; a post waits for `turn`, a stop answers `stop()`. */
function twoOfEach(turn, stop) {
  gateway(turn, stop);
  const one = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    if (url === '/api/bots') return json(200, { bots: [bot, { ...bot, id: 'b2', name: 'Other' }] });
    if (url === '/api/channels') {
      return json(200, { channels: ['c1', 'c2'].map((id) => ({ id, name: `room-${id}`, member_bot_ids: [] })) });
    }
    return one(url, init);
  };
}
const has = (view, label) => elements(view.tree).some((e) => e.type === 'button' && words(e).trim() === label);
const elsewhere = [
  {
    where: "a bot's chat",
    Component: AgentHubView,
    submit: 'Send',
    said: /Helper is still working\. You can stop it in its chat\./,
    stopped: BOT_STOPPED,
    async go(view, other) {
      const name = other ? 'Other' : 'Helper';
      find(view.tree, (e) => e.type === 'button' && !('disabled' in e.props) && words(e).includes(name)).props.onClick();
      await view.settle();
    },
  },
  {
    where: 'a team channel',
    Component: TeamWorkspacePanel,
    submit: 'Post to Channel',
    said: /A post to #room-c1 is still being answered\. You can stop it there\./,
    stopped: CHANNEL_STOPPED,
    async go(view, other) {
      find(view.tree, (e) => e.type === 'select' && elements(e).some((o) => o.props.value === 'c2'))
        .props.onChange(event(other ? 'c2' : 'c1'));
      await view.settle();
    },
  },
];

for (const { where, Component, submit, said, stopped, go } of elsewhere) {
  test(`${where}: Stop and its note are only where the run belongs`, async () => {
    const turn = held();
    twoOfEach(turn, () => json(200, { state: 'stopped' }));
    const view = mount(Component);
    await view.settle();
    await places.find((p) => p.where === where).send(view);
    await go(view, true);
    // With words in the box, so that only the run keeps the button off.
    find(view.tree, (e) => e.type === 'input' && /^Message /.test(e.props.placeholder)).props.onChange(event('next'));
    await view.settle();
    assert.ok(!has(view, 'Stop'));
    assert.match(words(view.tree), said);
    assert.ok(find(view.tree, (e) => e.type === 'button' && words(e).trim() === submit).props.disabled);
    await go(view, false);
    button(view.tree, 'Stop').props.onClick({ detail: 1 });
    await view.settle();
    assert.ok(words(view.tree).includes(stopped), words(view.tree));
    await go(view, true);
    assert.ok(!words(view.tree).includes(stopped), words(view.tree));
    view.unmount();
  });

  test(`${where}: a lost connection says that it may still be running and billed`, async () => {
    twoOfEach({ get promise() { return Promise.reject(new TypeError('lost')); } }, lost);
    const view = mount(Component);
    await view.settle();
    await places.find((p) => p.where === where).send(view);
    // The chat cannot be read here, so both are said: it may go on, and be billed.
    assert.match(alerts(view).join(), /may still bill/);
    assert.match(alerts(view).join(), /It may still be running/);
    view.unmount();
  });
}

// A team run: a lost answer is said, and no earlier result stands for it.
const teamRun = places.find((p) => p.where === 'a team run');

for (const [how, reply] of [
  ['the connection is lost', { get promise() { return Promise.reject(new TypeError('lost')); } }],
  ["the answer isn't JSON", { get promise() { return Promise.resolve(new Response('<html>Bad gateway</html>', { status: 502 })); } }],
]) {
  test(`a team run: when ${how}, it says the run may still be going`, async () => {
    gateway(reply, lost);
    const view = mount(TeamsAndRouterView);
    await view.settle();
    await teamRun.send(view);
    assert.deepEqual(alerts(view), [TEAM_LOST]);
    view.unmount();
  });
}

test('a team run: an earlier result is not left below a stopped run', async () => {
  const note = 'first run';
  const first = { ...teamRun.result, admission: { action: 'ok', note } };
  const turns = [held(), held()];
  let n = 0;
  gateway({ get promise() { return turns[n++].promise; } }, () => json(200, { state: 'stopped' }));
  const view = mount(TeamsAndRouterView);
  await view.settle();
  await teamRun.send(view);
  turns[0].give(json(200, first));
  await view.settle();
  assert.ok(words(view.tree).includes(note));
  await teamRun.send(view);
  button(view.tree, 'Stop').props.onClick({ detail: 1 });
  await view.settle();
  assert.ok(words(view.tree).includes(TEAM_STOPPED));
  assert.ok(!words(view.tree).includes(note));
  view.unmount();
});
test('Improve prompt: a success answer that cannot be read is an error, not "no changes"', async () => {
  for (const [how, answer] of [
    ['not JSON', () => new Response('<html>ok</html>', { status: 200 })],
    ['null', () => json(200, null)],
    ['empty', () => json(200, {})],
    ['changed without a text', () => json(200, { changed: true })],
  ]) {
    gateway({ get promise() { return Promise.resolve(answer()); } }, lost);
    const view = mount(ImprovePromptButton, { text: 'A draft', onAccept() {} });
    await view.settle();
    button(view.tree, 'Improve').props.onClick();
    await view.settle();
    const said = elements(view.tree).filter((e) => e.props.role === 'status').map(words);
    assert.deepEqual(said, ['Improve prompt got an answer it could not read.'], how);
    view.unmount();
  }
});

test('a team run: an answer that is valid JSON but empty counts as unreadable', async () => {
  for (const [status, body] of [[200, null], [502, null], [200, {}]]) {
    gateway({ get promise() { return Promise.resolve(json(status, body)); } }, lost);
    const view = mount(TeamsAndRouterView);
    await view.settle();
    await teamRun.send(view);
    assert.deepEqual(alerts(view), [TEAM_LOST], `${status} ${JSON.stringify(body)}`);
    view.unmount();
  }
});
