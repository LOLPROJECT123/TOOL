import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  describeStopBgOutcome,
  filterLifecycles,
  filterOwnerTasks,
  formatCommand,
  formatConfinedLabel,
  formatExitCode,
  formatNetworkLabel,
  formatRecents,
  formatSandboxTierName,
  hasStoppingBgJob,
  isBgJobStoppable,
  isVisibleAgent,
  makePollGate,
  stopFailureText,
  settleStopFailures,
  awaitsList,
  afterFailedBgRead,
  withFailure,
  withoutFailure,
  normalizeAdapters,
  normalizeBgJobs,
  normalizeInboxSummary,
  normalizeLifecycles,
  normalizeOverview,
  normalizeOwnerTasks,
  normalizeStopBgResult,
  parseRecentItemId,
  statusBadgeForBgState,
  statusBadgeForLifecycle,
  statusBadgeForOwnerTask,
} from './logic.ts';

describe('normalizeOwnerTasks', () => {
  it('normalizes valid owner tasks', () => {
    const out = normalizeOwnerTasks({
      owner_tasks: [
        {
          id: 't1',
          title: 'Review PR',
          reason: 'Check security boundaries',
          status: 'waiting_for_owner',
          created_at: '2026-12-23T09:00:00Z',
        },
      ],
    });
    assert.deepEqual(out, [
      {
        id: 't1',
        title: 'Review PR',
        reason: 'Check security boundaries',
        status: 'waiting_for_owner',
        createdAt: '2026-12-23T09:00:00Z',
      },
    ]);
  });

  it('throws on malformed payloads instead of returning empty list', () => {
    assert.throws(() => normalizeOwnerTasks(null));
    assert.throws(() => normalizeOwnerTasks({}));
    assert.throws(() => normalizeOwnerTasks({ owner_tasks: 'bad' }));
    assert.throws(() => normalizeOwnerTasks({ owner_tasks: [{ id: 1 }] }));
  });
});

describe('normalizeLifecycles', () => {
  it('normalizes valid lifecycle records', () => {
    const out = normalizeLifecycles({
      blocked_count: 1,
      done_count: 2,
      agents: [
        {
          agent_id: 'a1',
          label: 'Builder',
          state: 'blocked',
          detail: 'Waiting for approval',
          worktree: '/tmp/wt',
          unseen_done: false,
          updated_at: '2026-12-23T09:10:00Z',
        },
      ],
    });
    assert.equal(out.blockedCount, 1);
    assert.equal(out.doneCount, 2);
    assert.equal(out.agents.length, 1);
    assert.equal(out.agents[0].agentId, 'a1');
    assert.equal(out.agents[0].label, 'Builder');
  });

  it('leaves unreadable counts as null rather than faking 0', () => {
    const out = normalizeLifecycles({ agents: [] });
    assert.equal(out.blockedCount, null);
    assert.equal(out.doneCount, null);
  });

  it('throws when agents array is missing or malformed', () => {
    assert.throws(() => normalizeLifecycles({}));
    assert.throws(() => normalizeLifecycles({ agents: null }));
    assert.throws(() => normalizeLifecycles({ agents: [{}] }));
  });
});

describe('isVisibleAgent', () => {
  it('hides Grok Fast Verifier and Muse Coordinator while idle', () => {
    assert.equal(
      isVisibleAgent({ agentId: 'g', label: 'Grok Fast Verifier', state: 'idle', detail: '', worktree: null, unseenDone: false, updatedAt: '' }),
      false,
    );
    assert.equal(
      isVisibleAgent({ agentId: 'm', label: 'Muse Coordinator', state: 'idle', detail: '', worktree: null, unseenDone: false, updatedAt: '' }),
      false,
    );
  });

  it('shows them once they are not idle', () => {
    assert.equal(
      isVisibleAgent({ agentId: 'g', label: 'Grok Fast Verifier', state: 'working', detail: '', worktree: null, unseenDone: false, updatedAt: '' }),
      true,
    );
    assert.equal(
      isVisibleAgent({ agentId: 'm', label: 'Muse Coordinator', state: 'done', detail: '', worktree: null, unseenDone: false, updatedAt: '' }),
      true,
    );
  });
});

describe('normalizeBgJobs and stop handling', () => {
  it('normalizes background commands and note', () => {
    const out = normalizeBgJobs({
      note: 'No network access.',
      commands: [
        {
          id: 'bg-1',
          session_id: 's-1',
          argv: ['node', 'test.mjs'],
          state: 'running',
          exit_code: null,
          stdout: 'ok',
          stderr: '',
          started_at: '2026-12-23T09:00:00Z',
          finished_at: null,
          timeout_secs: 60,
          sandbox_mode: 'ReadOnly',
          actor: 'owner',
          outcome_recorded: null,
          reason: '',
          network: 'none',
          stopped_by: null,
        },
      ],
    });
    assert.equal(out.note, 'No network access.');
    assert.equal(out.commands.length, 1);
    assert.equal(formatCommand(out.commands[0].argv), 'node test.mjs');
    assert.equal(isBgJobStoppable(out.commands[0].state), true);
  });

  it('only allows stopping when state is running', () => {
    assert.equal(isBgJobStoppable('running'), true);
    assert.equal(isBgJobStoppable('starting'), false);
    assert.equal(isBgJobStoppable('stopping'), false);
    assert.equal(isBgJobStoppable('exited'), false);
    assert.equal(isBgJobStoppable('stopped'), false);
  });

  it('normalizes stop response and describes already-finished state honestly', () => {
    const res = normalizeStopBgResult({
      command: { id: 'bg-1', argv: ['node', 'a.js'], state: 'exited', exit_code: 0 },
      note: 'Already finished',
    });
    assert.equal(res.command.state, 'exited');
    assert.equal(describeStopBgOutcome(res.command), 'The command already finished (exit code 0).');

    const stopping = normalizeStopBgResult({
      command: { id: 'bg-2', argv: ['node', 'b.js'], state: 'stopping' },
    });
    assert.equal(describeStopBgOutcome(stopping.command), 'Stop requested. Waiting for the command to end…');
    assert.equal(hasStoppingBgJob([stopping.command]), true);
    assert.equal(hasStoppingBgJob([res.command]), false);
  });

  it('throws on malformed stop or list payloads', () => {
    assert.throws(() => normalizeBgJobs(null));
    assert.throws(() => normalizeBgJobs({ commands: 'nope' }));
    assert.throws(() => normalizeBgJobs({ commands: [{ id: 'bg-1' }] }));
    assert.throws(() => normalizeStopBgResult({}));
  });

  it('handles unknown exit code honestly', () => {
    assert.equal(formatExitCode('exited', 0), 'Exit 0');
    assert.equal(formatExitCode('exited', null), 'Exit code unknown');
    assert.equal(formatExitCode('failed', null), 'Exit code unknown');
    assert.equal(formatExitCode('running', null), null);
  });

  it('skips a poll while the previous read is still waiting', async () => {
    let started = 0;
    const releases = [];
    const gate = makePollGate();
    const load = () => {
      started += 1;
      return new Promise((resolve) => releases.push(resolve));
    };
    const first = gate.poll(load);
    const skipped = gate.poll(load);
    assert.equal(started, 1);
    releases.shift()();
    await Promise.all([first, skipped]);
    const second = gate.poll(load);
    assert.equal(started, 2);
    releases.shift()();
    await second;
  });

  it('still reads on request, and polls again after a failed read', async () => {
    let started = 0;
    let fail = true;
    const gate = makePollGate();
    const load = async () => {
      started += 1;
      if (fail) throw new Error('no');
    };
    await assert.rejects(gate.run(load));
    fail = false;
    await gate.poll(load);
    assert.equal(started, 2);
  });

  const lost = { argv: ['npm', 'run', 'dev'], message: 'Nope.', stillRunning: false };

  it('keeps one failure from replacing another', () => {
    const two = withFailure(withFailure({}, 'a', lost), 'b', lost);
    assert.deepEqual(Object.keys(two), ['a', 'b']);
    assert.deepEqual(Object.keys(withoutFailure(two, 'b')), ['a']);
  });

  it('claims no more than is known about a failed stop', () => {
    assert.equal(stopFailureText(lost), 'Could not confirm that npm run dev stopped: Nope.');
    assert.equal(stopFailureText({ ...lost, stillRunning: true }), 'Could not stop npm run dev: Nope.');
  });

  it('settles a failed stop from the list read afterwards', () => {
    const failures = { a: lost, b: lost };
    const job = (id, state) => ({ id, state, argv: [] });
    for (const state of ['stopped', 'exited', 'timed_out', 'failed']) {
      const out = settleStopFailures(failures, [job('a', state)]);
      assert.deepEqual(Object.keys(out.failures), ['b']);
      assert.deepEqual(out.ended.map((j) => j.id), ['a']);
    }
    assert.equal(settleStopFailures(failures, [job('a', 'running')]).failures.a.stillRunning, true);
    for (const state of ['stopping', 'starting']) {
      const out = settleStopFailures(failures, [job('a', state), job('b', state)]);
      assert.equal(out.failures, failures);
      assert.equal(awaitsList(out.failures.a), true);
    }
  });

  it('goes on from "cannot tell" when a later list knows the state', () => {
    const list = (state) => [{ id: 'a', state, argv: [] }];
    const { failures: unsure } = settleStopFailures({ a: lost }, list('paused'));
    assert.equal(awaitsList(unsure.a), false);
    const running = settleStopFailures(unsure, list('running')).failures.a;
    assert.equal(running.cannotTell, false);
    assert.equal(running.stillRunning, true);
    const stopping = settleStopFailures(unsure, list('stopping')).failures.a;
    assert.equal(stopping.cannotTell, false);
    assert.equal(awaitsList(stopping), true);
    for (const state of ['stopped', 'exited']) {
      const after = settleStopFailures(unsure, list(state));
      assert.deepEqual(after.failures, {});
      assert.deepEqual(after.ended.map((j) => j.state), [state]);
    }
  });

  it('keeps the words but stops asking when a list can no longer tell', () => {
    for (const commands of [[], ...['unknown', 'paused'].map((state) => [{ id: 'a', state, argv: [] }])]) {
      const { failures } = settleStopFailures({ a: lost }, commands);
      assert.equal(stopFailureText(failures.a), stopFailureText(lost));
      assert.equal(awaitsList(failures.a), false);
    }
    assert.equal(awaitsList({ ...lost, stillRunning: true }), false);
    assert.equal(awaitsList(lost), true);
  });

  it('keeps the last list, marked old, when a read fails', () => {
    const data = { commands: [], note: null };
    const old = afterFailedBgRead({ kind: 'ready', data }, 'Gone.');
    assert.deepEqual(old, { kind: 'ready', data, oldBecause: 'Gone.' });
    assert.deepEqual(afterFailedBgRead({ kind: 'loading' }, 'Gone.'), { kind: 'error', message: 'Gone.' });
  });
});

describe('normalizeAdapters and sandbox tier formatting', () => {
  it('normalizes adapter list and sandbox tier', () => {
    const out = normalizeAdapters({
      adapters: [
        {
          adapter: {
            id: 'pi',
            display_name: 'Pi coding agent',
            npm_package: '@earendil-works/pi-coding-agent',
            binary: 'pi',
          },
          availability: {
            runnable: false,
            reasons: ['No network in sandbox.'],
            probe: null,
          },
        },
      ],
      sandbox_tier: {
        tier: 'linux_bubblewrap',
        platform: 'linux',
        filesystem_confined: true,
        network_isolated: true,
        verified_on_platform: false,
        notes: 'Not tested on this host.',
      },
    });
    assert.equal(out.adapters.length, 1);
    assert.equal(out.adapters[0].runnable, false);
    assert.equal(formatSandboxTierName(out.sandboxTier?.tier ?? ''), 'Linux bubblewrap');
    assert.equal(out.sandboxTier?.verifiedOnPlatform, false);
    assert.equal(out.sandboxTier?.filesystemConfined, true);
  });

  it('only reports confined when gateway explicitly says true', () => {
    const out = normalizeAdapters({
      adapters: [],
      sandbox_tier: { tier: 'custom_tier', platform: 'linux' },
    });
    assert.equal(out.sandboxTier?.filesystemConfined, null);
    assert.equal(out.sandboxTier?.networkIsolated, null);
    assert.equal(formatConfinedLabel(true), 'Confined');
    assert.equal(formatConfinedLabel(false), 'Not confined');
    assert.equal(formatConfinedLabel(null), 'Not reported');
    assert.equal(formatNetworkLabel(true), 'Blocked');
    assert.equal(formatNetworkLabel(false), 'Not blocked');
    assert.equal(formatNetworkLabel(null), 'Not reported');
    assert.equal(formatSandboxTierName('custom_tier'), 'Custom tier');
  });

  it('throws on malformed payloads', () => {
    assert.throws(() => normalizeAdapters({}));
    assert.throws(() => normalizeAdapters({ adapters: [{}] }));
  });
});

describe('normalizeInboxSummary', () => {
  it('reads counts and open cards', () => {
    const out = normalizeInboxSummary({
      counts: { needs_you: 2, working: 1, unread: 0 },
      needs_you: [{ id: 'c1', title: 'Approve command', summary: 'Run tests', kind: 'approval', status: 'open', expires_at: '' }],
    });
    assert.equal(out.needsYou, 2);
    assert.equal(out.working, 1);
    assert.equal(out.unread, 0);
    assert.equal(out.openCards[0].title, 'Approve command');
  });

  it('throws when counts are missing or non-numeric (never fakes 0)', () => {
    assert.throws(() => normalizeInboxSummary(null));
    assert.throws(() => normalizeInboxSummary({ counts: {} }));
    assert.throws(() => normalizeInboxSummary({ counts: { needs_you: '2', working: 0, unread: 0 } }));
    assert.throws(() => normalizeInboxSummary({ counts: { needs_you: Number.NaN, working: 0, unread: 0 } }));
  });
});

describe('normalizeOverview', () => {
  it('normalizes roster and inbox counts', () => {
    assert.deepEqual(normalizeOverview({ roster: [1, 2], inbox: [3] }), {
      rosterCount: 2,
      inboxCount: 1,
    });
  });

  it('throws on malformed overview', () => {
    assert.throws(() => normalizeOverview({}));
  });
});

describe('status badges', () => {
  it('maps lifecycle states', () => {
    assert.deepEqual(statusBadgeForLifecycle('working'), { label: 'Working', tone: 'active' });
    assert.deepEqual(statusBadgeForLifecycle('blocked'), { label: 'Blocked', tone: 'warn' });
    assert.deepEqual(statusBadgeForLifecycle('done'), { label: 'Done', tone: 'ok' });
    assert.deepEqual(statusBadgeForLifecycle('mystery'), { label: 'Unknown', tone: 'neutral' });
  });

  it('maps owner task statuses', () => {
    assert.deepEqual(statusBadgeForOwnerTask('waiting_for_owner'), { label: 'Waiting for you', tone: 'warn' });
    assert.deepEqual(statusBadgeForOwnerTask('resolved'), { label: 'Resolved', tone: 'ok' });
  });

  it('maps background states', () => {
    assert.deepEqual(statusBadgeForBgState('running'), { label: 'Running', tone: 'active' });
    assert.deepEqual(statusBadgeForBgState('timed_out'), { label: 'Timed out', tone: 'danger' });
    assert.deepEqual(statusBadgeForBgState('failed'), { label: 'Failed', tone: 'danger' });
  });
});

describe('filters', () => {
  const tasks = [
    { id: '1', title: 'A', reason: '', status: 'waiting_for_owner', createdAt: '' },
    { id: '2', title: 'B', reason: '', status: 'resolved', createdAt: '' },
  ];
  const agents = [
    { agentId: 'a1', label: 'A1', state: 'working', detail: '', worktree: null, unseenDone: false, updatedAt: '' },
    { agentId: 'a2', label: 'A2', state: 'blocked', detail: '', worktree: null, unseenDone: false, updatedAt: '' },
    { agentId: 'a3', label: 'A3', state: 'done', detail: '', worktree: null, unseenDone: false, updatedAt: '' },
    { agentId: 'a4', label: 'Grok Fast Verifier', state: 'idle', detail: '', worktree: null, unseenDone: false, updatedAt: '' },
  ];

  it('filters owner tasks', () => {
    assert.equal(filterOwnerTasks(tasks, 'all').length, 2);
    assert.deepEqual(filterOwnerTasks(tasks, 'active').map((t) => t.id), ['1']);
    assert.deepEqual(filterOwnerTasks(tasks, 'blocked').map((t) => t.id), ['1']);
    assert.deepEqual(filterOwnerTasks(tasks, 'done').map((t) => t.id), ['2']);
  });

  it('filters agent runs and hides idle placeholder agents', () => {
    assert.equal(filterLifecycles(agents, 'all').length, 3);
    assert.deepEqual(filterLifecycles(agents, 'active').map((a) => a.agentId), ['a1']);
    assert.deepEqual(filterLifecycles(agents, 'blocked').map((a) => a.agentId), ['a2']);
    assert.deepEqual(filterLifecycles(agents, 'done').map((a) => a.agentId), ['a3']);
  });
});

describe('recents and itemId parsing', () => {
  it('merges and sorts tasks and visible agents newest first', () => {
    const out = formatRecents(
      [{ id: 't1', title: 'Older step', reason: '', status: 'waiting_for_owner', createdAt: '2026-12-23T08:00:00Z' }],
      [
        { agentId: 'a1', label: 'Newer agent', state: 'working', detail: '', worktree: null, unseenDone: false, updatedAt: '2026-12-23T09:00:00Z' },
        { agentId: 'g1', label: 'Grok Fast Verifier', state: 'idle', detail: '', worktree: null, unseenDone: false, updatedAt: '2026-12-23T10:00:00Z' },
      ],
    );
    assert.deepEqual(out, [
      { id: 'agent:a1', title: 'Newer agent' },
      { id: 'task:t1', title: 'Older step' },
    ]);
  });

  it('parses valid recent itemIds and rejects invalid ones', () => {
    assert.deepEqual(parseRecentItemId('task:t1'), { kind: 'task', id: 't1' });
    assert.deepEqual(parseRecentItemId('agent:a1'), { kind: 'agent', id: 'a1' });
    assert.equal(parseRecentItemId('task:'), null);
    assert.equal(parseRecentItemId('unknown:1'), null);
    assert.equal(parseRecentItemId(null), null);
  });
});
