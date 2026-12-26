// The team page, bots, skills, voice, adapters and the local engine, run against
// a gateway whose reads fail: none may then show none, 0 or a switch as off.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The focus trap needs a real page.
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === '../i18n/a11y'
      ? { url: 'data:text/javascript,export%20const%20useFocusTrap%3D()%3D%3E%7B%7D%3B', shortCircuit: true }
      : next(specifier, context),
});

const { TeamWorkspacePanel } = await import('./TeamWorkspacePanel.tsx');
const { AgentHubView } = await import('./AgentHubView.tsx');
const { SkillPacksPanel } = await import('./SkillPacksPanel.tsx');
const { VoiceSettingsPanel } = await import('./VoiceSettingsPanel.tsx');
const { LoraAdaptersPanel } = await import('./LoraAdaptersPanel.tsx');
const { EngineHostPanel } = await import('./EngineHostPanel.tsx');

const lost = () => Promise.reject(new TypeError('lost'));
const never = () => new Promise(() => {});

const bot = { id: 'superbot', name: 'Alpha', job_title: '', shape: 'waddle', color: '#1a73e8', status: 'idle', tools: [], skills: [] };
const skill = { name: 'tidy', approx_tokens: 1, active_version_id: 'v1', versions: [] };

/** Each panel: its reads when nothing is there, what it may then say, and what
 * it says when the reads fail. */
const panels = [
  {
    name: 'the team page',
    Screen: TeamWorkspacePanel,
    reads: {
      '/api/workspace/members': { members: [], total_pool_budget_usd: 0, total_pool_spent_usd: 0 },
      '/api/channels': { channels: [] },
      '/api/tickets': { tickets: [] },
    },
    none: [/Spent \$0/, /limits add up to \$0/, /No channel messages yet/, /0 ticket/],
    failed: [/spend and limits not known/, /unknown ticket/, /The list of channels could not be read/, /The list of tickets could not be read/],
  },
  {
    name: 'the bots',
    Screen: AgentHubView,
    reads: { '/api/bots': { bots: [] } },
    also: { 'POST /api/model-picker': () => ({ models: [] }) },
    own: ['superbot/messages', 'superbot/memory', 'superbot/routines'],
    none: [/0 Bots/],
    failed: [/unknown Bots/, /The list of bots, the chat, the saved memories and the routines could not be read/],
  },
  {
    name: 'the skills',
    Screen: SkillPacksPanel,
    props: { activeSessionId: null },
    reads: { '/api/skill-packs': { skills: [] } },
    none: [/No skills yet/],
    failed: [/The list of skills could not be read/],
  },
  {
    name: 'the adapters',
    Screen: LoraAdaptersPanel,
    reads: { '/api/lora-adapters': { adapters: [] }, '/api/models/integrity': { files: [] } },
    none: [/No adapters yet/],
    failed: [/The list of adapters and the list of model files could not be read/],
  },
];

const routes = (p, reply) => ({
  ...Object.fromEntries(Object.entries(p.reads).map(([url, good]) => [`GET ${url}`, reply ?? (() => good)])),
  ...Object.fromEntries(
    (p.own ?? []).map((path) => [`GET /api/bots/${path}`, reply ?? (() => ({ messages: [], memories: [], routines: [] }))]),
  ),
  ...p.also,
});

async function open(Screen, given, props) {
  gateway(given);
  const screen = mount(Screen, props);
  await screen.settle();
  return screen;
}

for (const p of panels) {
  describe(p.name, () => {
    const shown = async (reply) => {
      const screen = await open(p.Screen, routes(p, reply), p.props);
      const text = words(await screen.settle());
      screen.unmount();
      return text;
    };

    it('says that there is nothing only after reading that', async () => {
      const text = await shown();
      for (const one of p.none) assert.match(text, one);
      assert.doesNotMatch(text, /could not be read|not known|unknown/i);
    });

    it('says nothing that reads as none while it is still reading', async () => {
      const text = await shown(never);
      for (const one of p.none) assert.doesNotMatch(text, one);
    });

    it('says when it could not be read, and nothing that reads as none', async () => {
      for (const reply of [lost, () => answer(500, {}), () => ({ something: 'else' })]) {
        const text = await shown(reply);
        for (const one of p.none) assert.doesNotMatch(text, one);
        for (const one of p.failed) assert.match(text, one);
      }
    });
  });
}

describe('the voice switch', () => {
  const settings = { enabled: true, stt_provider_id: 's', tts_provider_id: 't', offline_only: false };
  const box = (tree) => elements(tree).find((e) => e.type === 'input' && e.props.type === 'checkbox');

  it('cannot be used until the settings are read, and saves nothing made up', async () => {
    for (const reply of [never, lost, () => ({ providers: [] })]) {
      const screen = await open(VoiceSettingsPanel, { 'GET /api/voice/providers': reply });
      const tree = await screen.settle();
      assert.equal(box(tree).props.disabled, true);
      assert.match(words(tree), /not known whether it is on/);
      // A change that arrives all the same sends nothing: there is no stand-in.
      box(tree).props.onChange({ target: { checked: true } });
      assert.doesNotMatch(words(await screen.settle()), /not saved/);
    }
  });

  it('saves the read settings with the one change', async () => {
    let sent;
    const screen = await open(VoiceSettingsPanel, {
      'GET /api/voice/providers': () => ({ providers: [], settings }),
      'PUT /api/voice/settings': () => ({}),
    });
    const fetched = globalThis.fetch;
    globalThis.fetch = (url, init) => {
      if (init?.body) sent = JSON.parse(init.body);
      return fetched(url, init);
    };
    box(await screen.settle()).props.onChange({ target: { checked: false } });
    assert.equal(box(await screen.settle()).props.checked, false);
    assert.deepEqual(sent, { ...settings, enabled: false });
  });
});

describe('after a good read', () => {
  it('a channel that cannot be read again keeps its lines, marked as older', async () => {
    const line = { id: 'm1', sender_handle: 'x', sender_kind: 'human', content: 'hi', cost_usd: 0 };
    const screen = await open(TeamWorkspacePanel, {
      'GET /api/workspace/members': () => ({ members: [] }),
      'GET /api/channels': () => ({ channels: [{ id: 'c1', name: 'room', owner_bot_id: 'a' }] }),
      'GET /api/tickets': () => ({ tickets: [] }),
      'GET /api/channels/c1/messages': (n) => (n === 0 ? lost() : { messages: [line] }),
    });
    let tree = await screen.settle();
    assert.match(words(tree), /The messages of this channel could not be read\./);
    assert.doesNotMatch(words(tree), /No channel messages yet/);
    button(tree, 'Try again').props.onClick();
    tree = await screen.settle();
    assert.doesNotMatch(words(tree), /messages of this channel could not be read/);
    assert.match(words(tree), /@x/);
  });

  const older = /What is shown is from the last time it was read/;
  const roster = [bot, { ...bot, id: 'two', name: 'Beta' }];
  const botRoutes = (more) => ({
    'GET /api/bots': () => ({ bots: roster }),
    'POST /api/model-picker': () => ({ models: [] }),
    'GET /api/bots/superbot/messages': () => ({ messages: [] }),
    'GET /api/bots/superbot/memory': () => ({ memories: [] }),
    'GET /api/bots/superbot/routines': () => ({ routines: [] }),
    'GET /api/bots/two/messages': () => ({ messages: [] }),
    'GET /api/bots/two/memory': () => ({ memories: [] }),
    'GET /api/bots/two/routines': () => ({ routines: [] }),
    ...more,
  });
  const said = (id, content) => ({ id, sender: 'bot', content, created_at: '' });
  const formWith = (tree, text) => elements(tree).find((e) => e.type === 'form' && words(e).includes(text));
  const pick = (tree, name) => elements(tree).find((e) => e.type === 'button' && words(e).includes(name)).props.onClick();
  /** Saves a memory for the bot on screen. */
  const save = async (screen) => {
    button(await screen.settle(), 'memory').props.onClick();
    elements(await screen.settle()).find((e) => e.props.placeholder?.startsWith('Add a rule')).props.onChange({ target: { value: 'note' } });
    formWith(await screen.settle(), 'Save').props.onSubmit({ preventDefault: () => {} });
    await screen.settle();
  };

  it("an action that ends on a bot left behind does not drop the answer of the one shown", async () => {
    // The action ends while the other bot is still being read, and after it was.
    for (const late of [true, false]) {
      const slow = held();
      const saved = held();
      const screen = await open(AgentHubView, botRoutes({
        'GET /api/bots/two/messages': () => (late ? slow.promise : { messages: [said('b', 'from Beta')] }),
        'POST /api/bots/superbot/memory': () => saved.promise,
      }));
      let tree = await screen.settle();
      button(tree, 'memory').props.onClick();
      tree = await screen.settle();
      elements(tree).find((e) => e.props.placeholder?.startsWith('Add a rule')).props.onChange({ target: { value: 'note' } });
      tree = await screen.settle();
      formWith(tree, 'Save').props.onSubmit({ preventDefault: () => {} });
      tree = await screen.settle();
      pick(tree, 'Beta');
      await screen.settle();
      saved.give({});
      await screen.settle();
      slow.give({ messages: [said('b', 'from Beta')] });
      tree = await screen.settle();
      assert.match(JSON.stringify(elements(tree).map((e) => e.props.content ?? null)) + words(tree), /from Beta/);
      screen.unmount();
    }
  });

  it('Try again reads each part of a bot once, and only a failed re-read is called older', async () => {
    let asked = 0;
    const screen = await open(AgentHubView, botRoutes({
      'GET /api/bots/superbot/messages': () => (asked++, lost()),
      'GET /api/bots/superbot/memory': lost,
      'GET /api/bots/superbot/routines': lost,
    }));
    let tree = await screen.settle();
    assert.doesNotMatch(words(tree), older);
    button(tree, 'Try again').props.onClick();
    tree = await screen.settle();
    assert.equal(asked, 2);
    assert.doesNotMatch(words(tree), older);
  });

  const room = (messages) => ({
    'GET /api/workspace/members': () => ({ members: [] }),
    'GET /api/channels': () => ({ channels: [{ id: 'c1', name: 'room', owner_bot_id: 'a' }, { id: 'c2', name: 'hall', owner_bot_id: 'a' }] }),
    'GET /api/tickets': () => ({ tickets: [] }),
    'GET /api/channels/c1/messages': messages,
    'GET /api/channels/c2/messages': () => ({ messages: [] }),
  });
  const line = (content) => ({ id: content, sender_handle: content, sender_kind: 'human', content, cost_usd: 0 });

  it('a post that ends in a channel left behind does not drop the answer of the one shown', async () => {
    for (const late of [true, false]) {
      const slow = held();
      const posted = held();
      const screen = await open(TeamWorkspacePanel, {
        ...room(() => ({ messages: [] })),
        'GET /api/channels/c2/messages': () => (late ? slow.promise : { messages: [line('other')] }),
        'POST /api/channels/c1/messages': () => posted.promise,
      });
      let tree = await screen.settle();
      elements(tree).find((e) => e.props.placeholder?.startsWith('Message team')).props.onChange({ target: { value: 'hi' } });
      tree = await screen.settle();
      formWith(tree, 'Post to Channel').props.onSubmit({ preventDefault: () => {} });
      tree = await screen.settle();
      elements(tree).find((e) => e.type === 'select' && e.props.value === 'c1').props.onChange({ target: { value: 'c2' } });
      await screen.settle();
      posted.give({});
      await screen.settle();
      slow.give({ messages: [line('other')] });
      tree = await screen.settle();
      assert.match(words(tree), /@other/);
      screen.unmount();
    }
  });

  it('a first failed read of a channel is not called older', async () => {
    const screen = await open(TeamWorkspacePanel, room(lost));
    assert.doesNotMatch(words(await screen.settle()), older);
  });

  it('nothing is posted and no channel is made while the channels are not read', async () => {
    const screen = await open(TeamWorkspacePanel, { ...room(lost), 'GET /api/channels': lost });
    let tree = await screen.settle();
    elements(tree).find((e) => e.props.placeholder?.startsWith('Message team')).props.onChange({ target: { value: 'hi' } });
    tree = await screen.settle();
    const real = globalThis.fetch;
    let sent = 0;
    globalThis.fetch = (url, init) => (init?.method === 'POST' && sent++, real(url, init));
    formWith(tree, 'Post to Channel').props.onSubmit({ preventDefault: () => {} });
    tree = await screen.settle();
    globalThis.fetch = real;
    assert.equal(sent, 0);
    assert.match(words(tree), /Could not send: the list of channels has not been read/);
  });

  it('with the team unread, the ticket form shows who gets the ticket', async () => {
    const screen = await open(TeamWorkspacePanel, { ...room(lost), 'GET /api/workspace/members': lost });
    const tree = await screen.settle();
    const option = elements(tree).find((e) => e.type === 'option' && e.props.value === 'developer');
    assert.equal(words(option).replace(/\s/g, ''), '@developer');
  });

  it('team money read again in vain is marked as older, and an untyped limit cannot be saved', async () => {
    const member = { id: 'm1', bot_id: 'superbot', handle: 'sam', display_name: 'Sam', kind: 'agent', role: 'member', monthly_budget_usd: 5, spend_tracked: true, spent_this_month_usd: 1.25 };
    const screen = await open(TeamWorkspacePanel, {
      ...room(() => ({ messages: [] })),
      'GET /api/workspace/members': (n) => (n === 0 ? { members: [member], total_pool_budget_usd: 5, total_pool_spent_usd: 1.25 } : lost()),
      'GET /api/tickets': () => ({ tickets: [{ id: 't1', title: 'x', status: 'todo', assignee_handle: 'sam' }] }),
      'POST /api/tickets/t1/update': () => ({}),
    });
    let tree = await screen.settle();
    assert.equal(button(tree, 'Save').props.disabled, false);
    elements(tree).find((e) => e.type === 'button' && /^todo/.test(words(e).trim())).props.onClick();
    tree = await screen.settle();
    assert.match(words(tree), /The team with its spend and limits could not be read\. What is shown is from the last time/);
    assert.match(words(tree), /Spent \$1\.25/);
    assert.equal(button(tree, 'Save').props.disabled, true);
    elements(tree).find((e) => e.props['aria-label'] === 'Monthly limit in dollars for Sam').props.onChange({ target: { value: '7' } });
    tree = await screen.settle();
    assert.equal(button(tree, 'Save').props.disabled, false);
  });

  it('skills that cannot be read again are marked as older, and a first failure is not', async () => {
    const first = await open(SkillPacksPanel, { 'GET /api/skill-packs': lost }, { activeSessionId: null });
    assert.doesNotMatch(words(await first.settle()), older);
    const screen = await open(SkillPacksPanel, { 'GET /api/skill-packs': (n) => (n === 0 ? { skills: [skill] } : lost()) }, { activeSessionId: null });
    button(await screen.settle(), 'Refresh').props.onClick();
    assert.match(words(await screen.settle()), older);
  });

  const button_ = (tree, pattern) => elements(tree).find((e) => e.type === 'button' && pattern.test(words(e).trim()));

  it("a ticket's status is not changed from a list that could not be read again", async () => {
    let sent = 0;
    const screen = await open(TeamWorkspacePanel, {
      ...room(() => ({ messages: [] })),
      'GET /api/tickets': (n) => (n === 0 ? { tickets: [{ id: 't1', title: 'x', status: 'done', assignee_handle: 'sam' }] } : lost()),
      'POST /api/tickets/t1/update': () => (sent++, {}),
    });
    let tree = await screen.settle();
    assert.equal(button_(tree, /^done/).props.disabled, false);
    button_(tree, /^done/).props.onClick();
    tree = await screen.settle();
    assert.equal(sent, 1);
    assert.equal(button_(tree, /^done/).props.disabled, true);
    assert.match(words(tree), /status cannot be changed until the list has been read again/);
    button_(tree, /^done/).props.onClick();
    await screen.settle();
    assert.equal(sent, 1);
  });

  const post = async (screen) => {
    let tree = await screen.settle();
    elements(tree).find((e) => e.props.placeholder?.startsWith('Message team')).props.onChange({ target: { value: 'hi' } });
    tree = await screen.settle();
    formWith(tree, 'Post to Channel').props.onSubmit({ preventDefault: () => {} });
    return words(await screen.settle());
  };

  it('why nothing is posted fits what is known of the channel list', async () => {
    for (const [reply, said] of [
      [never, /Could not send: the list of channels is still being read\./],
      [lost, /Could not send: the list of channels has not been read\. Try again above first\./],
      [() => answer(401, {}), /Could not send: this browser is not signed in\. Sign in again\./],
      [() => answer(403, {}), /Could not send: you are not allowed to see the list of channels\./],
    ]) {
      const screen = await open(TeamWorkspacePanel, { ...room(lost), 'GET /api/channels': reply });
      assert.match(await post(screen), said);
      screen.unmount();
    }
  });

  it('a channel whose making was not confirmed is looked for before another is made', async () => {
    for (const reply of [lost, () => answer(200, undefined)]) {
      let made = 0;
      const posts = [];
      const screen = await open(TeamWorkspacePanel, {
        ...room(() => ({ messages: [] })),
        'GET /api/channels': (n) => ({ channels: n === 0 ? [] : [{ id: 'c9', name: 'general-team', owner_bot_id: 'superbot' }] }),
        'GET /api/channels/c9/messages': () => ({ messages: [] }),
        'POST /api/channels': () => (made++, reply()),
        'POST /api/channels/c9/messages': () => (posts.push('c9'), {}),
      });
      assert.match(await post(screen), /Could not confirm that a channel was made\. Your message was not sent\./);
      assert.doesNotMatch(await post(screen), /Could not confirm that a channel/);
      assert.equal(made, 1);
      assert.deepEqual(posts, ['c9']);
      screen.unmount();
    }
  });

  it('back on the first bot, what an action reads then is shown', async () => {
    const saved = held();
    const screen = await open(AgentHubView, botRoutes({
      'GET /api/bots/superbot/messages': (n) => ({ messages: n < 2 ? [] : [said('a', 'after the save')] }),
      'POST /api/bots/superbot/memory': () => saved.promise,
    }));
    await save(screen);
    pick(await screen.settle(), 'Beta');
    pick(await screen.settle(), 'Alpha');
    await screen.settle();
    saved.give({});
    const tree = await screen.settle();
    assert.match(JSON.stringify(elements(tree).map((e) => e.props.content ?? null)), /after the save/);
    assert.equal(button_(tree, /^Reading/), undefined);
  });

  it('an action that ends after the other bot or channel was read leaves no read shown as under way', async () => {
    const saved = held();
    const bots = await open(AgentHubView, botRoutes({
      'GET /api/bots/two/messages': lost,
      'POST /api/bots/superbot/memory': () => saved.promise,
    }));
    await save(bots);
    pick(await bots.settle(), 'Beta');
    await bots.settle();
    saved.give({});
    assert.equal(button(await bots.settle(), 'Try again').props['aria-disabled'], false);
    bots.unmount();

    const posted = held();
    const team = await open(TeamWorkspacePanel, {
      ...room(() => ({ messages: [] })),
      'GET /api/channels/c2/messages': lost,
      'POST /api/channels/c1/messages': () => posted.promise,
    });
    await post(team);
    elements(await team.settle()).find((e) => e.type === 'select' && e.props.value === 'c1').props.onChange({ target: { value: 'c2' } });
    await team.settle();
    posted.give({});
    assert.equal(button(await team.settle(), 'Try again').props['aria-disabled'], false);
  });

  it('a chat that may no longer be read is taken off', async () => {
    const line = { id: 'm1', sender: 'user', content: 'private words', created_at: '' };
    const screen = await open(AgentHubView, {
      'GET /api/bots': () => ({ bots: [bot] }),
      'POST /api/model-picker': () => ({ models: [] }),
      'GET /api/bots/superbot/messages': () => answer(401, {}),
      'GET /api/bots/superbot/memory': () => ({ memories: [] }),
      'GET /api/bots/superbot/routines': () => ({ routines: [line] }),
    });
    assert.match(words(await screen.settle()), /The chat could not be read: this browser is not signed in/);
  });

  it('a skill is not shown as off for a chat when that is not known', async () => {
    const screen = await open(
      SkillPacksPanel,
      { 'GET /api/skill-packs': () => ({ skills: [skill] }), 'GET /api/skill-packs/session/c1': lost },
      { activeSessionId: 'c1' },
    );
    const tree = await screen.settle();
    assert.match(words(tree), /Use in this chat \(not known whether it is on\)/);
    assert.equal(elements(tree).find((e) => e.props.type === 'checkbox' && e.props.disabled !== undefined).props.disabled, true);
  });

  it('the local engine does not say that no program is installed when the list was not read', async () => {
    globalThis.window.setInterval = () => 0;
    globalThis.window.clearInterval = () => {};
    for (const [reply, none] of [[() => ({ programs: [], models: [], hidden_programs: 0 }), true], [lost, false], [never, false]]) {
      const screen = await open(EngineHostPanel, {
        'GET /api/engine-host/options': reply,
        'GET /api/engine-host': () => ({ state: 'stopped' }),
        'GET /api/engine-host/settings': () => ({}),
      });
      assert.equal(/No llama-server found/.test(words(await screen.settle())), none);
      screen.unmount();
    }
  });
});
