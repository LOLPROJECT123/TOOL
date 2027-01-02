// The Eval arena's claim check (when it gives a verdict, and what it says when
// it cannot) and its table over stored runs (what it groups, and the words it
// uses for what is not known, not solved, bounded or partial).

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

globalThis.window.setInterval = () => 0;
globalThis.window.clearInterval = () => {};

const { EvalArenaPanel } = await import('./EvalArenaPanel.tsx');

const totals = { matched_tasks: 2, solved: 2, solve_rate: 1, total_tokens: 100, total_cost_usd: 0, cost_per_success_usd: 0 };
const figures = {
  matched_tasks: 2,
  arm_a: totals,
  arm_b: { ...totals, total_tokens: 50 },
  overall_token_savings_pct: 50,
  token_savings_pct_ci_95: [40, 60],
  solve_diff_ci_95: [0, 0],
  eval_digest: 'abc',
  paid: false,
  upper_bound: false,
  left_out_tasks: 0,
};
const promptOnOff = [{ setting: 'tool_prompt', a: 'off', b: 'on' }];

/** Opens the one stored run, types a claimed saving and checks it. */
async function checked(report) {
  const going = { id: 'r1', measured: true, status: 'done', created_at: '2026-01-02T03:04:05Z', provider: 'llamacpp', model_id: 'm' };
  // The run's own table is not what is tested here; it only needs both arms.
  const full = { arm: 'A', trials: 1, solved: 0, graded: 0, not_graded: 0, errors: 0, stopped: 0, malformed: 0, solve_rate: null, total_tokens: 0, tokens_per_task: null, usage_not_reported: 0, upper_bound: false, cost_upper_bound: false, median_ms: null, total_cost_usd: 0, cost_per_solved_usd: null, cache_hit_rate: null };
  gateway({
    'GET /api/discovery': () => ({}),
    'GET /api/skill-packs': () => ({ skills: [] }),
    'GET /api/lora-adapters': () => ({ adapters: [] }),
    'GET /api/benchmark/table': () => ({ runs: [], more: false }),
    'GET /api/benchmark/runs': () => [going],
    'GET /api/benchmark/runs/r1': () => ({
      ...going,
      results: { arms: [full, { ...full, arm: 'B' }], comparison: { sentence: 'Done.', tasks: 0 }, per_task: [], unreadable: 0 },
    }),
    'GET /api/benchmark/runs/r1/ab-efficiency?claimed_savings_pct=40&max_drop_pp=5': () => report,
  });
  const screen = mount(EvalArenaPanel);
  let tree = await screen.settle();
  button(tree, 'Show').props.onClick();
  tree = await screen.settle();
  assert.equal(button(tree, 'Check claim').props.disabled, true);
  const claimed = elements(tree).find((e) => e.type === 'input' && e.props.step === 'any');
  assert.equal(claimed.props.value, '');
  claimed.props.onChange({ target: { value: '40' } });
  tree = await screen.settle();
  button(tree, 'Check claim').props.onClick();
  tree = await screen.settle();
  const said = words(find(tree, (e) => e.type === 'div' && e.props.role === 'status' && /Verdict:/.test(words(e))));
  screen.unmount();
  return said;
}

describe('the claim check', () => {
  it('names what differs when the two arms are not a comparable pair', async () => {
    const said = await checked({
      verdict: 'cant_compare',
      reason: 'No comparable pair.',
      differs: [{ setting: 'strategy', a: 'solo', b: 'vote' }],
    });
    assert.match(said, /Can't compareNo comparable pair\./);
    assert.match(said, /A \(baseline\): Strategy: One answer\. B: Strategy: Three answers, majority wins\./);
    assert.doesNotMatch(said, /Tokens|matched/);
  });

  it('says $0 API cost for a local run and how many tasks were left out', async () => {
    const said = await checked({ ...figures, verdict: 'insufficient_tasks', differs: promptOnOff, left_out_tasks: 3 });
    assert.match(said, /A \(baseline\): TOOL's own instructions: off\. B: TOOL's own instructions: on\./);
    assert.match(said, /Tasks left out of both arms: 3\./);
    assert.match(said, /Token savings of B against A: 50\.0%/);
    assert.match(said, /A \$0 API cost · B \$0 API cost/);
  });

  it('says upper bounds and shows no saving worked out from them', async () => {
    const said = await checked({
      ...figures,
      verdict: 'no_verdict',
      differs: promptOnOff,
      upper_bound: true,
      paid: true,
      overall_token_savings_pct: null,
      token_savings_pct_ci_95: null,
    });
    assert.match(said, /No verdict/);
    assert.match(said, /A 100 · B 50 \(upper bounds/);
    assert.match(said, /\(upper bound\)/);
    assert.doesNotMatch(said, /Token savings/);
  });
});

describe("TOOL's own instructions", () => {
  it('are off in A and on in B when that comparison is chosen, and nothing starts', async () => {
    const sent = [];
    globalThis.fetch = async (url, init) => {
      if (init?.method === 'POST') sent.push([url, JSON.parse(init.body)]);
      const estimate = { max_calls: 50, max_tokens: 1000, token_cap: 2000, paid: false };
      return new Response(JSON.stringify(url === '/api/benchmark/runs' ? [] : url === '/api/benchmark/estimate' ? estimate : {}));
    };
    const screen = mount(EvalArenaPanel);
    let tree = await screen.settle();
    const change = elements(tree).find((e) => e.type === 'select' && e.props.value === 'strategy');
    change.props.onChange({ target: { value: 'tool_prompt' } });
    tree = await screen.settle();
    elements(tree).find((e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
    await screen.settle();
    assert.deepEqual(sent.map(([url]) => url), ['/api/benchmark/estimate']);
    const [[, asked]] = sent;
    assert.deepEqual([asked.a.tool_prompt, asked.b.tool_prompt], ['off', 'on']);
    assert.deepEqual({ ...asked.a, tool_prompt: 'on' }, asked.b);
    screen.unmount();
  });

  it('read as on in both for a run from before the setting', async () => {
    const line = async (arms) => {
      const going = { id: 'r1', measured: true, status: 'done', created_at: '2026-01-02T03:04:05Z', provider: 'llamacpp', model_id: 'm' };
      const full = { arm: 'A', trials: 1, solved: 0, graded: 0, not_graded: 0, errors: 0, stopped: 0, malformed: 0, solve_rate: null, total_tokens: 0, tokens_per_task: null, usage_not_reported: 0, upper_bound: false, cost_upper_bound: false, median_ms: null, total_cost_usd: 0, cost_per_solved_usd: null, cache_hit_rate: null };
      gateway({
        'GET /api/discovery': () => ({}),
        'GET /api/skill-packs': () => ({ skills: [] }),
        'GET /api/lora-adapters': () => ({ adapters: [] }),
        'GET /api/benchmark/table': () => ({ runs: [], more: false }),
        'GET /api/benchmark/runs': () => [going],
        'GET /api/benchmark/runs/r1': () => ({
          ...going,
          provenance: { arms },
          results: { arms: [full, { ...full, arm: 'B' }], comparison: { sentence: 'Done.', tasks: 0 }, per_task: [], unreadable: 0 },
        }),
      });
      const screen = mount(EvalArenaPanel);
      let tree = await screen.settle();
      button(tree, 'Show').props.onClick();
      tree = await screen.settle();
      const said = elements(tree).filter((e) => e.type === 'p').map(words).find((t) => t.startsWith("TOOL's own instructions"));
      screen.unmount();
      return said;
    };
    assert.match(await line([{ settings: {} }, { settings: {} }]), /on in both arms\. This run is from before/);
    assert.match(await line([{ settings: { tool_prompt: 'off' } }, { settings: { tool_prompt: 'on' } }]), /off in A, on in B\./);
    assert.equal(await line(undefined), undefined);
  });
});

const arm = (name, over) => ({
  arm: name,
  setting_recorded: true,
  setting: 'solo',
  solved: 1,
  graded: 2,
  cost_per_solved_usd: 0.5,
  cost_upper_bound: false,
  usage_not_reported: 0,
  median_ms: 20,
  ...over,
});

const run = (id, over) => ({
  id,
  created_at: '2026-01-02T03:04:05Z',
  status: 'done',
  provider: 'openai',
  model_id: `model-${id}`,
  changed: 'strategy',
  suite: 'core',
  suite_version: 1,
  suite_hash: 'abcdef0123456789',
  grader_version: 2,
  paid: true,
  unreadable: 0,
  arms: [arm('A'), arm('B', { setting: 'vote' })],
  ...over,
});

async function screenWith(table) {
  gateway({
    'GET /api/discovery': () => ({}),
    'GET /api/skill-packs': () => ({ skills: [] }),
    'GET /api/lora-adapters': () => ({ adapters: [] }),
    'GET /api/benchmark/runs': () => [],
    'GET /api/benchmark/table': table,
  });
  const screen = mount(EvalArenaPanel);
  return { screen, tree: await screen.settle() };
}

/** The words of each table row that has cells. */
const rows = (tree) =>
  elements(tree)
    .filter((e) => e.type === 'tr' && elements(e).some((c) => c.type === 'td'))
    .map(words);
const headings = (tree) => elements(tree).filter((e) => e.type === 'h4').map(words);

describe('stored runs side by side', () => {
  it('are grouped by task set and grader version, and a run that records neither stands alone', async () => {
    const { screen, tree } = await screenWith(() => ({
      more: false,
      runs: [
        run('1'),
        run('2', { grader_version: 3 }),
        run('3'),
        run('4', { suite_hash: null }),
        run('5', { suite_hash: null }),
      ],
    }));
    assert.deepEqual(headings(tree), [
      'Task set core, version 1 (abcdef01), grader version 2',
      'Task set core, version 1 (abcdef01), grader version 3',
      'Task set or grader version not recorded: not comparable with any other run',
      'Task set or grader version not recorded: not comparable with any other run',
    ]);
    assert.match(words(tree), /No winner is named across runs\./);
    assert.doesNotMatch(words(tree), /There are more/);
    screen.unmount();
  });

  it('say the setting, the cost, partial results and that there are more', async () => {
    const { screen, tree } = await screenWith(() => ({
      more: true,
      runs: [
        run('paid', { arms: [arm('A'), arm('B', { setting: 'vote', cost_upper_bound: true, usage_not_reported: 3 })] }),
        run('local', {
          paid: false,
          status: 'cancelled',
          unreadable: 2,
          changed: 'skill',
          arms: [arm('A', { setting: null }), arm('B', { setting: 'units', cost_per_solved_usd: null, median_ms: null })],
        }),
        run('bare', { paid: null, changed: null, status: 'interrupted', arms: [arm('A', { setting_recorded: false })] }),
      ],
    }));
    const [paidA, paidB, localA, localB, bare] = rows(tree);
    assert.match(paidA, /Finished.*A · Strategy: One answer1 \/ 2\$0\.500020 ms/);
    assert.doesNotMatch(paidA, /Partial/);
    assert.match(paidB, /Three answers, majority wins.*\$0\.5000 \(upper bound: 3 trials did not report usage\)/);
    assert.match(localA, /Cancelled · Partial results · 2 trials could not be read.*Skill: off.*\$0 API cost/);
    assert.match(localB, /Skill: units.*None solvednone/);
    assert.match(bare, /Interrupted · Partial results.*setting not recorded.*not recorded20 ms/);
    assert.match(words(tree), /Only the newest 3 runs are shown\. There are more\./);
    screen.unmount();
  });

  it('that were not read are not none, and can be read again', async () => {
    const { screen, tree } = await screenWith((n) => (n === 0 ? answer(500, {}) : { runs: [], more: false }));
    assert.match(words(tree), /This table was not read\./);
    assert.doesNotMatch(words(tree), /No finished runs yet/);
    button(tree, 'Read again').props.onClick();
    const after = await screen.settle();
    assert.match(words(after), /No finished runs yet\./);
    assert.doesNotMatch(words(after), /was not read/);
    screen.unmount();
  });
});
