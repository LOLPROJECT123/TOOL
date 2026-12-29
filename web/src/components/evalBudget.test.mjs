// The budget of a whole Eval arena run: asked for only when money would be
// spent, never filled in, and a missing figure is not shown as 0.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { button, elements, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import { budgetLine, budgetProblem, money, startLabel } from './evalBudget.ts';

const { EvalArenaPanel } = await import('./EvalArenaPanel.tsx');

const LABEL = 'Budget for the whole run (US dollars)';

const estimate = (more) => ({
  tasks: 25, trials: 3, max_calls: 150, max_tokens: 1000, token_cap: 250000, may_stop_early: false,
  paid: true, max_usd: 1.5, endpoint_kind: 'third_party', ...more,
});

/** The panel after "Check cost first", with the bodies sent to start a run. */
async function checked(more) {
  const started = [];
  gateway({
    'GET /api/discovery': () => ({}),
    'GET /api/skill-packs': () => ({ skills: [] }),
    'GET /api/lora-adapters': () => ({ adapters: [] }),
    'GET /api/benchmark/runs': () => [],
    'GET /api/settings/local-only': () => ({ enabled: false, airplane: false }),
    'POST /api/benchmark/estimate': () => estimate(more),
    'POST /api/benchmark/run': () => ({ run_id: 'r1' }),
    'GET /api/benchmark/runs/r1': () => ({ id: 'r1', measured: true, status: 'done', created_at: '2026-12-28T00:00:00Z' }),
  });
  const send = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (url === '/api/benchmark/run') started.push(JSON.parse(init.body));
    return send(url, init);
  };
  const screen = mount(EvalArenaPanel);
  let tree = await screen.settle();
  find(tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
  tree = await screen.settle();
  return { screen, tree, started };
}

const budgetInput = (tree) => {
  const label = find(tree, (e) => e.type === 'label' && words(e).startsWith(LABEL));
  return find(label, (e) => e.type === 'input');
};

describe('the budget field', () => {
  it('is empty, says why a run cannot start, and is sent with the run', async () => {
    let { screen, tree, started } = await checked();
    assert.equal(budgetInput(tree).props.value, '');
    assert.match(words(tree), /Highest estimate: \$1\.5000/);
    assert.equal(button(tree, 'Enter a budget to start').props.disabled, true);
    budgetInput(tree).props.onChange({ target: { value: '0' } });
    tree = await screen.settle();
    assert.equal(button(tree, 'The budget must be more than $0').props.disabled, true);
    budgetInput(tree).props.onChange({ target: { value: '2,50' } });
    tree = await screen.settle();
    const unread = "This isn't an amount TOOL can read. Use a form like 2.50.";
    assert.equal(button(tree, unread).props.disabled, true);
    // A number field would hand over nothing for that, as if nothing was typed.
    assert.equal(budgetInput(tree).props.type, 'text');
    // Typing there is not read out as news.
    for (const area of elements(tree).filter((e) => e.props.role === 'status')) {
      assert.equal(elements(area).some((e) => e.type === 'input'), false);
    }
    budgetInput(tree).props.onChange({ target: { value: '0.75' } });
    tree = await screen.settle();
    assert.match(words(tree), /may stop before it finishes/);
    const go = button(tree, 'Start run with at most $0.75');
    assert.equal(go.props.disabled, false);
    go.props.onClick();
    await screen.settle();
    assert.deepEqual(started.map((b) => b.budget_usd), [0.75]);
    screen.unmount();
  });

  it('says the highest estimate is not known when there is no price', async () => {
    const { screen, tree } = await checked({ max_usd: null });
    assert.match(words(tree), /Highest estimate: not known/);
    screen.unmount();
  });

  it('is not there for a run that costs nothing, which sends none', async () => {
    const { screen, tree, started } = await checked({ paid: false, max_usd: 0 });
    assert.doesNotMatch(words(tree), /Budget for the whole run/);
    assert.match(words(tree), /No budget is needed\. TOOL can't see if a server of yours passes requests on to a paid service\./);
    button(tree, 'Start run').props.onClick();
    await screen.settle();
    assert.equal(started.length, 1);
    assert.equal('budget_usd' in started[0], false);
    screen.unmount();
  });
});

describe('what the page says about a budget', () => {
  it('refuses what the gateway would refuse', () => {
    for (const typed of ['', '  ', '0', '-1', '100.01']) assert.ok(budgetProblem(typed), typed);
    for (const typed of ['abc', 'Infinity', '1e3', '$5', '2,50']) assert.match(budgetProblem(typed), /can read/, typed);
    for (const typed of ['0.01', '5', '100', ' 2.50 ', '.5']) assert.equal(budgetProblem(typed), null, typed);
  });

  it('puts the amount as understood on the button', () => {
    for (const [typed, said] of [['10', '10.00'], ['.5', '0.50'], ['0.1125', '0.1125'], ['007', '7.00'], ['0.000001', '0.000001']]) {
      assert.equal(startLabel(typed), `Start run with at most $${said}`);
    }
  });

  it('refuses more decimals than the button shows', () => {
    for (const typed of ['0.0000001', '1.1234567', '0.00000000001']) {
      assert.equal(budgetProblem(typed), 'Use at most 6 decimals, like 0.000001.', typed);
    }
    assert.equal(budgetProblem('1.1234560000'), null);
  });

  it('rounds a ceiling up, never to the nearest, and never shows a tiny one as 0', () => {
    for (const [usd, said] of [
      [1.50001, '$1.5001'], [1.5, '$1.5000'], [0.29, '$0.2900'], [0.1 + 0.2, '$0.3000'],
      [0.0000012, '$0.000002'], [0.0000001, '$0.000001'], [1e-20, '$0.000001'], [0, '$0.0000'],
    ]) {
      assert.equal(money(usd), said, String(usd));
    }
  });

  it('says not known for a damaged record, not that there was no budget', () => {
    assert.equal(budgetLine({ budget_usd: null, budget_unknown: true }), 'Budget: not known.');
  });

  it('shows spent of budget, and never 0 for what is not known', () => {
    assert.equal(budgetLine({ budget_usd: 2, spent_usd: 0.5 }), 'Spent or reserved: $0.5000 of the $2.0000 budget.');
    assert.equal(budgetLine({ budget_usd: 2, spent_usd: null }), 'Spent or reserved: not known of the $2.0000 budget.');
    for (const old of [{}, { budget_usd: null, spent_usd: null }]) assert.equal(budgetLine(old), 'No budget was set.');
  });
});
