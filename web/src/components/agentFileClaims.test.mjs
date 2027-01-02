// The files agents have claimed, with a stand-in gateway. The claims here are
// made up.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { AgentFileClaims } = await import('./AgentFileClaims.tsx');
const { AgentWorktreesPanel } = await import('./AgentWorktreesPanel.tsx');

const ALL = 'GET /api/agents/claims/all';
const FREE = 'POST /api/agents/claims/free';
const claim = { id: 'c1', path: 'src/app.rs', agent: 'coder', session_id: 'chat-1', chat: 'First', until: '2027-01-02T10:10:00Z' };

async function opened(routes) {
  gateway(routes);
  const view = mount(AgentFileClaims);
  button(await view.settle(), 'Show claimed files').props.onClick();
  return view;
}

describe('files agents have claimed', () => {
  it('reads nothing before it is opened', async () => {
    let reads = 0;
    gateway({ [ALL]: () => (reads++, { claims: [] }) });
    const view = mount(AgentFileClaims);
    await view.settle();
    assert.equal(reads, 0);
    view.unmount();
  });

  it('says reading, none and failed as three different things', async () => {
    let give;
    const slow = new Promise((resolve) => (give = resolve));
    const view = await opened({ [ALL]: (n) => (n === 0 ? slow : { claims: [] }) });
    let text = words(await view.settle());
    assert.match(text, /Reading the claimed files/);
    assert.doesNotMatch(text, /No files are claimed|could not be read/);
    give(answer(500, { error: 'no' }));
    const tree = await view.settle();
    text = words(tree);
    assert.match(text, /The claimed files could not be read\./);
    assert.doesNotMatch(text, /No files are claimed|Reading the claimed files/);
    button(tree, 'Try again').props.onClick();
    assert.match(words(await view.settle()), /No files are claimed\./);
    view.unmount();
  });

  it('shows file, agent, chat and until, and releases one', async () => {
    let left = [claim];
    let freed = 0;
    const view = await opened({
      [ALL]: () => ({ claims: left }),
      [FREE]: () => {
        freed++;
        left = [];
        return { released: true };
      },
    });
    const tree = await view.settle();
    assert.match(words(tree), /src\/app\.rs · coder · First · until /);
    button(tree, 'Release').props.onClick();
    const after = words(await view.settle());
    assert.equal(freed, 1);
    assert.match(after, /No files are claimed\./);
    assert.doesNotMatch(after, /Could not|was not released/);
    view.unmount();
  });

  it('does not claim a release whose answer was lost, nor a refused one', async () => {
    const lost = () => {
      throw new Error('gone');
    };
    for (const [free, said] of [
      [lost, /Could not confirm that src\/app\.rs was released\./],
      [() => answer(502, null), /Could not confirm that src\/app\.rs was released\./],
      [() => answer(403, { error: 'Only you can.' }), /src\/app\.rs was not released\. Only you can\./],
    ]) {
      const view = await opened({ [ALL]: () => ({ claims: [claim] }), [FREE]: free });
      button(await view.settle(), 'Release').props.onClick();
      const text = words(await view.settle());
      assert.match(text, said);
      assert.match(text, /src\/app\.rs · coder/);
      view.unmount();
    }
  });

  it('is on the page where agent tokens are made', async () => {
    gateway({
      'GET /api/principals?with_counts=true': () => ({ principals: [], ended_not_shown: 0 }),
      'GET /api/worktrees/agents': () => ({ worktrees: [], device_claims: [] }),
      'GET /api/sessions': () => [],
    });
    const view = mount(AgentWorktreesPanel);
    assert.ok(elements(await view.settle()).some((e) => e.type === AgentFileClaims));
    view.unmount();
  });
});
