import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildTaskPayload,
  draftFromTask,
  draftsEqual,
  emptyDraft,
  formatTimestamp,
  formatUtcAndLocalTime,
  manualRunPath,
  parseManualRunResponse,
  scheduleSummary,
  STATUS_LABELS,
  taskContent,
} from './model.ts';

const baseTask = {
  id: 'task-1',
  title: 'Morning check',
  prompt: 'Summarize open PRs',
  schedule_kind: 'recurring',
  run_at: null,
  interval: 'daily',
  cron_expr: '0 9 * * *',
  event_trigger: null,
  notify_channel: 'inbox',
  status: 'active',
  last_run_at: null,
  next_run_at: '2026-06-16T09:00:00Z',
  created_at: '2026-06-15T08:00:00Z',
  updated_at: '2026-06-15T08:00:00Z',
};

describe('scheduled model', () => {
  it('knows a saved task by its content and schedule, as the gateway writes them', () => {
    const sent = { title: 'T', prompt: 'P', notify_channel: 'inbox' };
    const listed = { ...sent, run_at: null, interval: null, cron_expr: null, event_trigger: null };
    for (const [payload, saved, others] of [
      [
        { schedule_kind: 'one_time', run_at: '2030-01-02T03:04:00.000Z' },
        { run_at: '2030-01-02T03:04:00+00:00' },
        [{ run_at: '2030-01-02T03:05:00+00:00' }, { notify_channel: 'app' }, { title: 'U' }, { prompt: 'Q' }],
      ],
      [
        { schedule_kind: 'recurring', interval: 'daily' },
        { interval: 'daily', cron_expr: '0 9 * * *' },
        [{ interval: 'weekly' }, { interval: null }],
      ],
      [{ schedule_kind: 'recurring', cron_expr: '5 4 * * *' }, { cron_expr: '5 4 * * *' }, [{ cron_expr: '6 4 * * *' }]],
      [
        { schedule_kind: 'event', event_trigger: 'on_session_complete' },
        { event_trigger: 'on_session_complete' },
        [{ event_trigger: 'on_approval_needed' }, { schedule_kind: 'recurring' }],
      ],
    ]) {
      const want = taskContent({ ...sent, ...payload });
      const task = { ...listed, schedule_kind: payload.schedule_kind, ...saved };
      assert.equal(taskContent(task), want, JSON.stringify(payload));
      for (const other of others) assert.notEqual(taskContent({ ...task, ...other }), want, JSON.stringify(other));
    }
  });

  it('validates required title and instructions', () => {
    const d = emptyDraft();
    assert.deepEqual(buildTaskPayload(d), { ok: false, error: 'Title is required.' });
    d.title = 'Daily summary';
    assert.deepEqual(buildTaskPayload(d), { ok: false, error: 'Instructions are required.' });
  });

  it('uses Saved label instead of Active', () => {
    assert.equal(STATUS_LABELS.active, 'Saved');
    assert.equal(STATUS_LABELS.paused, 'Paused');
  });

  it('builds recurring interval payload', () => {
    const res = buildTaskPayload({
      ...emptyDraft(),
      title: 'Daily check',
      prompt: 'Check CI status',
      schedule_kind: 'recurring',
      interval: 'weekly',
    });
    assert.equal(res.ok, true);
    if (res.ok) {
      assert.equal(res.payload.interval, 'weekly');
      assert.equal(res.payload.cron_expr, undefined);
    }
  });

  it('validates custom cron field count', () => {
    const bad = buildTaskPayload({
      ...emptyDraft(),
      title: 'Custom',
      prompt: 'Run',
      schedule_kind: 'recurring',
      interval: 'custom',
      cron_expr: '0 9 * *',
    });
    assert.equal(bad.ok, false);

    const good = buildTaskPayload({
      ...emptyDraft(),
      title: 'Custom',
      prompt: 'Run',
      schedule_kind: 'recurring',
      interval: 'custom',
      cron_expr: '*/15 * * * *',
    });
    assert.equal(good.ok, true);
    if (good.ok) {
      assert.equal(good.payload.cron_expr, '*/15 * * * *');
      assert.equal(good.payload.interval, undefined);
    }
  });

  it('refuses past one-time dates on create and changed edit, allows unchanged edit', () => {
    const nowMs = Date.parse('2026-06-15T12:00:00Z');
    const pastDraft = {
      ...emptyDraft(nowMs),
      title: 'Once',
      prompt: 'Remind me',
      schedule_kind: 'one_time',
      run_at_local: '2026-01-15T10:30',
    };
    const rejected = buildTaskPayload(pastDraft, { nowMs });
    assert.equal(rejected.ok, false);

    const unchanged = buildTaskPayload(pastDraft, {
      nowMs,
      existingRunAt: new Date('2026-01-15T10:30').toISOString(),
    });
    assert.equal(unchanged.ok, true);

    const futureDraft = { ...pastDraft, run_at_local: '2027-01-15T10:30' };
    const accepted = buildTaskPayload(futureDraft, { nowMs });
    assert.equal(accepted.ok, true);
    if (accepted.ok) {
      assert.equal(accepted.payload.schedule_kind, 'one_time');
      assert.ok(accepted.payload.run_at?.endsWith('Z'));
    }
  });

  it('builds event payload', () => {
    const res = buildTaskPayload({
      ...emptyDraft(),
      title: 'After approval',
      prompt: 'Draft changelog',
      schedule_kind: 'event',
      event_trigger: 'on_approval_resolved',
    });
    assert.equal(res.ok, true);
    if (res.ok) {
      assert.equal(res.payload.schedule_kind, 'event');
      assert.equal(res.payload.event_trigger, 'on_approval_resolved');
    }
  });

  it('round-trips task into draft and detects unsaved changes', () => {
    const draft = draftFromTask(baseTask);
    assert.equal(draft.title, 'Morning check');
    assert.equal(draft.interval, 'daily');
    assert.equal(draftsEqual(draft, { ...draft }), true);
    assert.equal(draftsEqual(draft, { ...draft, title: 'Changed' }), false);

    const customDraft = draftFromTask({ ...baseTask, interval: null, cron_expr: '*/10 * * * *' });
    assert.equal(customDraft.interval, 'custom');
    assert.equal(customDraft.cron_expr, '*/10 * * * *');
  });

  it('formats timestamps with year when different from current year', () => {
    const now = new Date('2026-06-15T12:00:00Z');
    assert.equal(formatTimestamp(null, now), '—');
    assert.equal(formatTimestamp('not-a-date', now), 'Unknown');
    assert.ok(!formatTimestamp('2026-08-01T12:00:00Z', now).includes('2026'));
    assert.ok(formatTimestamp('2028-08-01T12:00:00Z', now).includes('2028'));
  });

  it('shows UTC and local time in recurring summaries', () => {
    assert.ok(formatUtcAndLocalTime(9, 0).includes('09:00 UTC'));
    assert.ok(formatUtcAndLocalTime(9, 0).includes('here'));
    assert.ok(scheduleSummary(baseTask).startsWith('Daily at 09:00 UTC'));
    assert.ok(
      scheduleSummary({ ...baseTask, interval: 'weekly' }).startsWith('Weekly on Monday at 09:00 UTC'),
    );
    assert.equal(
      scheduleSummary({ ...baseTask, interval: 'hourly' }),
      'Hourly on the hour (UTC)',
    );
    assert.equal(
      scheduleSummary({ ...baseTask, schedule_kind: 'event', event_trigger: 'on_workspace_change' }),
      'Workspace changed',
    );
    assert.equal(
      scheduleSummary({ ...baseTask, interval: null, cron_expr: '0 8 * * 1-5' }),
      'Cron: 0 8 * * 1-5 (UTC)',
    );
  });

  it('builds manual run URL and validates manual run responses', () => {
    assert.equal(manualRunPath('task/1 2'), '/api/scheduled/task%2F1%202/run');

    const run = {
      id: 'run-1',
      task_id: baseTask.id,
      status: 'succeeded',
      started_at: '2026-06-15T12:00:00Z',
      finished_at: '2026-06-15T12:00:00Z',
      summary: 'Manually triggered (intent recorded; scheduled tasks do not run shell commands directly).',
    };
    assert.deepEqual(parseManualRunResponse({ task: baseTask, run }), { task: baseTask, run });
    assert.equal(parseManualRunResponse(null), null);
    assert.equal(parseManualRunResponse({ task: baseTask }), null);
    assert.equal(parseManualRunResponse({ run }), null);
    assert.equal(parseManualRunResponse({ task: {}, run }), null);
    assert.equal(parseManualRunResponse({ task: baseTask, run: { id: 'run-1' } }), null);
  });
});
