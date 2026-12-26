// No paid model and no "API allowed" is set before the owner chooses it.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import { describe, it } from 'node:test';
import { button, elements, find, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { TeamsAndRouterView } = await import('./Phase2Views.tsx');
const { RouteCard } = await import('./RouteCard.tsx');

describe('the first state of the full layout', () => {
  const app = fs.readFileSync(new URL('../App.tsx', import.meta.url), 'utf8');

  it('is the built-in model of this computer', () => {
    assert.match(app, /useState<Selected>\(\{ provider: 'local_builtin', model_id: 'qwen3-4b-local' \}\)/);
  });

  it('is Local Only', () => {
    assert.match(app, /\[privacyClass, setPrivacyClass\] = useState<Level>\('local_only'\)/);
  });
});

const levels = (view) =>
  elements(view.tree)
    .filter((e) => e.type === 'select' && ['local_only', 'api_ok'].includes(e.props.value))
    .map((e) => e.props.value);
const rows = (view) => elements(view.tree).filter((e) => e.type === 'tr' && elements(e).some((c) => c.type === 'td'));
const toggle = (row) => find(row, (e) => e.type === 'button');
const runButton = (view) => button(view.tree, 'Run Team Project');
const NOBODY = 'No one is on the team. Add a local helper, or unmute a participant, to run it.';

describe('the router and team forms', () => {
  it('start Local Only', () => {
    assert.deepEqual(levels(mount(TeamsAndRouterView)), ['local_only']);
    // The card above the team is its own part; it reads the chats when shown.
    globalThis.fetch = async () => new Response('[]');
    assert.deepEqual(levels(mount(RouteCard)), ['local_only']);
  });

  it('start with only the built-in diagnostic on the team', () => {
    const view = mount(TeamsAndRouterView);
    const on = rows(view).filter((r) => words(toggle(r)) === 'Active (Mute)');
    assert.equal(on.length, 1);
    assert.match(words(on[0]), /local_builtin:/);
    assert.equal(runButton(view).props.disabled, false);
    assert.doesNotMatch(words(view.tree), /No one is on the team/);
  });

  it('say so when a paid participant is on a team that is Local Only', async () => {
    const view = mount(TeamsAndRouterView);
    const HINT = /A paid participant is on the team while the level is Local Only/;
    assert.doesNotMatch(words(view.tree), HINT);
    toggle(rows(view).find((r) => words(r).includes('claude:'))).props.onClick();
    await view.settle();
    assert.match(words(view.tree), HINT);
    // My own computers allows no outside provider either.
    elements(view.tree).filter((e) => e.type === 'select' && e.props.value === 'local_only')[0].props.onChange({ target: { value: 'self_hosted' } });
    await view.settle();
    assert.match(words(view.tree), /while the level is My own computers, so the team cannot run/);
  });

  it('keep the paid participants for the owner to add by hand', async () => {
    const view = mount(TeamsAndRouterView);
    const claude = () => rows(view).find((r) => words(r).includes('claude:'));
    assert.equal(words(toggle(claude())), 'Muted (Unmute)');
    toggle(claude()).props.onClick();
    await view.settle();
    assert.equal(words(toggle(claude())), 'Active (Mute)');
  });

  it('keep Run off with no one on the team, and say what to add', async () => {
    const view = mount(TeamsAndRouterView);
    toggle(rows(view)[0]).props.onClick();
    await view.settle();
    assert.equal(runButton(view).props.disabled, true);
    assert.ok(words(view.tree).includes(NOBODY));
    assert.equal(runButton(view).props['aria-describedby'], 'team-nobody');
    assert.equal(find(view.tree, (e) => e.props.id === 'team-nobody').type, 'p');
    button(view.tree, '+ Add Local Helper').props.onClick();
    await view.settle();
    assert.equal(runButton(view).props.disabled, false);
    assert.ok(!words(view.tree).includes(NOBODY));
  });
});
