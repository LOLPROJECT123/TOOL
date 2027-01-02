// What the agents of a chat sent each other, with a stand-in gateway. The
// messages here are made up.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { AgentTeamMessages } = await import('./AgentTeamMessages.tsx');
const { AgentWorktreesPanel } = await import('./AgentWorktreesPanel.tsx');

const LOG = 'GET /api/agents/team/log?session_id=chat-1';
const props = { sessions: [{ id: 'chat-1', title: 'First' }], chats: 'ready' };
const message = { id: 'm1', from_name: 'lead', to_name: 'peer', text: 'Tests pass.', sent_at: '2027-01-01T10:00:00Z', read_at: null };

/** The section opened, with the one chat picked. */
async function picked(routes) {
  gateway(routes);
  const view = mount(AgentTeamMessages, props);
  button(await view.settle(), 'Show messages').props.onClick();
  find(await view.settle(), (e) => e.type === 'select').props.onChange({ target: { value: 'chat-1' } });
  return view;
}

describe('messages between agents', () => {
  it('reads nothing before it is opened and a chat is picked', async () => {
    let reads = 0;
    gateway({ [LOG]: () => (reads++, { messages: [], more: false }) });
    const view = mount(AgentTeamMessages, props);
    button(await view.settle(), 'Show messages').props.onClick();
    const text = words(await view.settle());
    assert.equal(reads, 0);
    assert.doesNotMatch(text, /No messages yet|Reading the messages/);
    view.unmount();
  });

  it('shows who sent what to whom, and whether it was read', async () => {
    const read = { ...message, id: 'm2', text: 'Done.', read_at: '2027-01-01T10:05:00Z' };
    const view = await picked({ [LOG]: () => ({ messages: [message, read], more: true }) });
    const text = words(await view.settle());
    assert.match(text, /lead to peer · sent .* · not read yet/);
    assert.match(text, /Tests pass\./);
    assert.match(text, /· read /);
    assert.match(text, /Only the newest 100 are shown\./);
    view.unmount();
  });

  it('says reading, none and failed as three different things', async () => {
    let give;
    const slow = new Promise((resolve) => (give = resolve));
    const view = await picked({ [LOG]: (n) => (n === 0 ? slow : { messages: [], more: false }) });
    let text = words(await view.settle());
    assert.match(text, /Reading the messages/);
    assert.doesNotMatch(text, /No messages yet|could not be read/);
    give(answer(500, { error: 'no' }));
    let tree = await view.settle();
    text = words(tree);
    assert.match(text, /The messages could not be read\./);
    assert.doesNotMatch(text, /No messages yet|Reading the messages/);
    button(tree, 'Try again').props.onClick();
    tree = await view.settle();
    assert.match(words(tree), /No messages yet\./);
    assert.doesNotMatch(words(tree), /could not be read/);
    view.unmount();
  });

  it('is on the page where agent tokens are made, with the chats read there', async () => {
    gateway({
      'GET /api/principals?with_counts=true': () => ({ principals: [], ended_not_shown: 0 }),
      'GET /api/worktrees/agents': () => ({ worktrees: [], device_claims: [] }),
      'GET /api/sessions': () => props.sessions,
    });
    const view = mount(AgentWorktreesPanel);
    const section = elements(await view.settle()).find((e) => e.type === AgentTeamMessages);
    assert.deepEqual(section?.props.sessions, props.sessions);
    assert.equal(section.props.chats, 'ready');
    view.unmount();
  });
});
