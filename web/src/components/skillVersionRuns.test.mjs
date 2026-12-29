// The benchmark runs under a skill version: what is said when there are some,
// none, or they could not be read.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { SkillPacksPanel, SkillVersionRuns } = await import('./SkillPacksPanel.tsx');

const URL_ = 'GET /api/skill-packs/versions/v1/benchmark-runs';
const none = /No benchmark run has used this version/;

const run = (more = {}) => ({
  id: 'eval_1',
  created_at: '2026-12-20T10:00:00Z',
  status: 'done',
  provider: 'ollama',
  trials: 3,
  tasks: 25,
  listed: true,
  changed: 'skill',
  arms: [
    { arm: 'A', model_id: 'qwen3', this_version: false, solved: 30, graded: 60 },
    { arm: 'B', model_id: 'qwen3', this_version: true, solved: 45, graded: 60 },
  ],
  comparison: 'No clear difference between A and B (25 tasks, up to 3 trials each).',
  ...more,
});
const list = (runs, more = {}) => ({ runs, unreadable: 0, more: false, ...more });

async function shown(reply) {
  gateway({ [URL_]: reply });
  const screen = mount(SkillVersionRuns, { versionId: 'v1' });
  const tree = await screen.settle();
  screen.unmount();
  return words(tree);
}

describe('benchmark runs of a skill version', () => {
  it('states what a finished run measured', async () => {
    const text = await shown(() => list([run()]));
    assert.match(text, /ollama: qwen3 · 25 cases, 3 trials each/);
    assert.match(text, /A, without it: solved \/ graded 30 \/ 60 \(50%\)/);
    assert.match(text, /B, with this version: solved \/ graded 45 \/ 60 \(75%\)/);
    assert.match(text, /No clear difference between A and B/);
    assert.match(text, /Eval arena.*Earlier runs/);
    assert.doesNotMatch(text, none);
    assert.doesNotMatch(text, /good|good enough|Too old/i);
  });

  it('names each model when the arms differ, and says when nothing was graded', async () => {
    const arms = [
      { arm: 'A', model_id: 'base', this_version: true, solved: 0, graded: 0 },
      { arm: 'B', model_id: 'tuned', this_version: true, solved: 1, graded: 1 },
    ];
    const text = await shown(() => list([run({ arms, unreadable_trials: 1 })]));
    assert.match(text, /ollama: base, tuned/);
    assert.match(text, /A, with this version \(base\): solved \/ graded 0 \/ 0 \(none graded\)/);
    assert.match(text, /1 trial could not be read/);
  });

  it('gives no result for a run that did not finish', async () => {
    for (const [status, said] of [
      ['stopped_token_limit', /Stopped at the token limit\. No result\./],
      ['stopped_budget', /Stopped: the budget was reached\. No result\./],
      ['failed', /Failed\. No result\./],
      ['running', /Running\. No result yet\./],
      ['interrupted', /Interrupted\. No result\./],
    ]) {
      const arms = [{ arm: 'B', model_id: 'qwen3', this_version: true, solved: 9, graded: 9 }];
      const text = await shown(() => list([run({ status, arms, comparison: 'B solved more than A' })]));
      assert.match(text, said);
      assert.doesNotMatch(text, /solved/i);
    }
  });

  it('says none only when the list was read whole and is empty', async () => {
    assert.match(await shown(() => list([])), none);
    const some = await shown(() => list([], { unreadable: 2 }));
    assert.doesNotMatch(some, none);
    assert.match(some, /2 run records naming this version could not be read/);
  });

  it('says it could not be read, never none', async () => {
    const lost = () => Promise.reject(new TypeError('lost'));
    for (const reply of [lost, () => answer(500, {}), () => ({ runs: [] }), () => ({ something: 'else' })]) {
      const text = await shown(reply);
      assert.match(text, /The benchmark runs of this version could not be read/);
      assert.doesNotMatch(text, none);
    }
    const waiting = await shown(() => new Promise(() => {}));
    assert.match(waiting, /Reading benchmark runs/);
    assert.doesNotMatch(waiting, none);
  });

  it('drops what was read before when a later read fails', async () => {
    gateway({ [URL_]: (n) => (n === 0 ? list([run()]) : answer(500, {})) });
    const screen = mount(SkillVersionRuns, { versionId: 'v1' });
    button(await screen.settle(), 'Read again').props.onClick();
    const text = words(await screen.settle());
    screen.unmount();
    assert.match(text, /could not be read/);
    assert.doesNotMatch(text, /solved \/ graded/);
    assert.doesNotMatch(text, none);
  });

  it('says what B changes, also when the run did not keep it', async () => {
    const both = [
      { arm: 'A', model_id: 'qwen3', this_version: true, solved: 30, graded: 60 },
      { arm: 'B', model_id: 'qwen3', this_version: true, solved: 45, graded: 60 },
    ];
    assert.match(await shown(() => list([run({ arms: both, changed: 'temperature' })])), /B changes: temperature\./);
    assert.match(await shown(() => list([run({ status: 'failed', changed: 'max_tokens' })])), /B changes: max_tokens\./);
    for (const changed of [null, undefined]) {
      const text = await shown(() => list([run({ changed })]));
      assert.match(text, /What B changes was not recorded\./);
      assert.doesNotMatch(text, /B changes:/);
    }
  });

  it('points to Earlier runs only when one of the runs is there', async () => {
    const way = /find it under Earlier runs/;
    assert.doesNotMatch(await shown(() => list([run({ listed: false })])), way);
    assert.match(await shown(() => list([run(), run({ id: 'eval_2', listed: false })])), way);
  });

  it('marks a run that the Eval arena list no longer holds, and a cut list', async () => {
    const text = await shown(() => list([run({ listed: false })], { more: true }));
    assert.match(text, /Too old for the Earlier runs list/);
    assert.match(text, /Only the newest 1 are shown/);
  });

  it('stands under the opened version', async () => {
    const version = { id: 'v1', version_no: 1, state: 'approved', blocked: false, commit: 'abc', license: 'MIT', block_count: 0, warn_count: 0 };
    const detail = {
      ...version,
      name: 'tidy',
      findings: [],
      files: [],
      changes: { against_version_id: null, added: [], removed: [], changed: [] },
    };
    gateway({
      'GET /api/skill-packs': () => ({ skills: [{ name: 'tidy', approx_tokens: 1, active_version_id: null, versions: [version] }] }),
      'GET /api/skill-packs/versions/v1': () => detail,
    });
    const screen = mount(SkillPacksPanel, { activeSessionId: null });
    button(await screen.settle(), 'Version 1').props.onClick();
    const tree = await screen.settle();
    screen.unmount();
    const [runs] = elements(tree).filter((e) => e.type === SkillVersionRuns);
    assert.equal(runs?.props.versionId, 'v1');
  });
});
