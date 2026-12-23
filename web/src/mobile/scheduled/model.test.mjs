import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildTaskPayload,
  draftFromTask,
  emptyDraft,
  formatTimestamp,
  scheduleSummary,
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
  it('validates required title and instructions', () => {
    const d = emptyDraft();
    assert.deepEqual(buildTaskPayload(d), { ok: false, error: 'Title is required.' });
    d.title = 'Daily summary';
    assert.deepEqual(buildTaskPayload(d), { ok: false, error: 'Instructions are required.' });
  });

  it('builds recurring interval payload', () => {
    const res = buildTaskPayload({
      ...emptyDraft(),
      title: 'Daily check',
      prompt: 'Check CI status',
      schedule_kind: 'recurring',
      interval: 'weekly',
      notify_channel: 'local_toast',
    });
    assert.equal(res.ok, true);
    if (res.ok) {
      assert.equal(res.payload.interval, 'weekly');
      assert.equal(res.payload.cron_expr, undefined);
      assert.equal(res.payload.notify_channel, 'local_toast');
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

  it('builds one-time payload with ISO timestamp', () => {
    const res = buildTaskPayload({
      ...emptyDraft(),
      title: 'Once',
      prompt: 'Remind me',
      schedule_kind: 'one_time',
      run_at_local: '2027-01-15T10:30',
      notify_channel: 'phone_push',
    });
    assert.equal(res.ok, true);
    if (res.ok) {
      assert.equal(res.payload.schedule_kind, 'one_time');
      assert.ok(res.payload.run_at?.endsWith('Z'));
      assert.equal(res.payload.notify_channel, 'phone_push');
    }
  });

  it('builds event payload', () => {
    const res = buildTaskPayload({
      ...emptyDraft(),
      title: 'After approval',
      prompt: 'Draft changelog',
      schedule_kind: 'event',
      event_trigger: 'on_approval_resolved',
      notify_channel: 'none',
    });
    assert.equal(res.ok, true);
    if (res.ok) {
      assert.equal(res.payload.schedule_kind, 'event');
      assert.equal(res.payload.event_trigger, 'on_approval_resolved');
      assert.equal(res.payload.notify_channel, 'none');
    }
  });

  it('round-trips task into draft', () => {
    const draft = draftFromTask(baseTask);
    assert.equal(draft.title, 'Morning check');
    assert.equal(draft.interval, 'daily');
    assert.equal(draft.notify_channel, 'inbox');

    const customDraft = draftFromTask({ ...baseTask, interval: null, cron_expr: '*/10 * * * *' });
    assert.equal(customDraft.interval, 'custom');
    assert.equal(customDraft.cron_expr, '*/10 * * * *');
  });

  it('formats timestamps and summaries safely', () => {
    assert.equal(formatTimestamp(null), '—');
    assert.equal(formatTimestamp('not-a-date'), 'Unknown');
    assert.equal(scheduleSummary(baseTask), 'Daily');
    assert.equal(
      scheduleSummary({ ...baseTask, schedule_kind: 'event', event_trigger: 'on_workspace_change' }),
      'Workspace changed',
    );
    assert.equal(
      scheduleSummary({ ...baseTask, interval: null, cron_expr: '0 8 * * 1-5' }),
      'Cron: 0 8 * * 1-5',
    );
  });
});
