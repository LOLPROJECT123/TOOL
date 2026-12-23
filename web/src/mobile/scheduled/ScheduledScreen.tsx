import { useCallback, useEffect, useState } from 'react';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { Icon } from '../shell/icons';
import {
  buildTaskPayload,
  draftFromTask,
  emptyDraft,
  EVENT_TRIGGER_LABELS,
  EVENT_TRIGGERS,
  formatTimestamp,
  INTERVAL_LABELS,
  NOTIFY_CHANNEL_LABELS,
  NOTIFY_CHANNELS,
  RUN_STATUS_LABELS,
  SCHEDULE_KIND_LABELS,
  scheduleSummary,
  STATUS_LABELS,
  type EventTrigger,
  type NotifyChannel,
  type RecurringInterval,
  type ScheduledRunRecord,
  type ScheduledTask,
  type ScheduleKind,
  type TaskDraft,
} from './model';

const PLUS_ICON = 'M12 5v14M5 12h14';
const PAUSE_ICON = 'M9 6v12M15 6v12';
const PLAY_ICON = 'M7 5l12 7-12 7V5z';
const CLOCK_ICON = 'M12 8v4l3 2M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z';
const EDIT_ICON = 'M4 20h4l10.5-10.5a2 2 0 0 0-2.8-2.8L5.2 17.2 4 20z';
const TRASH_ICON = 'M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3';

interface ScreenProps {
  itemId: string | null;
}

const cardStyle: React.CSSProperties = {
  background: 'var(--bg-surface-subtle)',
  borderRadius: '1.25rem',
  padding: '0.875rem',
  marginBottom: '0.75rem',
  display: 'flex',
  flexDirection: 'column',
  gap: '0.5rem',
};

const pillRowStyle: React.CSSProperties = {
  display: 'flex',
  flexWrap: 'wrap',
  gap: '0.375rem',
  alignItems: 'center',
};

const badgeStyle = (tone: 'active' | 'paused' | 'neutral'): React.CSSProperties => ({
  display: 'inline-flex',
  alignItems: 'center',
  padding: '0.2rem 0.625rem',
  borderRadius: '999px',
  fontSize: '0.8125rem',
  fontWeight: tone === 'active' ? 600 : 500,
  background: tone === 'active' ? 'var(--accent)' : 'var(--bg-surface)',
  color: tone === 'active' ? 'var(--m-on-accent)' : 'var(--text-secondary)',
  border: tone === 'active' ? '1px solid var(--accent)' : '1px solid var(--border)',
});

const fieldStyle: React.CSSProperties = {
  display: 'flex',
  flexDirection: 'column',
  gap: '0.25rem',
  marginBottom: '0.75rem',
};

const inputStyle: React.CSSProperties = {
  width: '100%',
  boxSizing: 'border-box',
  border: '1px solid var(--border)',
  borderRadius: '0.75rem',
  background: 'var(--bg-surface-subtle)',
  color: 'var(--text-primary)',
  padding: '0.625rem 0.75rem',
};

const actionsRowStyle: React.CSSProperties = {
  display: 'flex',
  flexWrap: 'wrap',
  gap: '0.375rem',
  paddingTop: '0.25rem',
};

export default function ScheduledScreen({ itemId }: ScreenProps) {
  const [tasks, setTasks] = useState<ScheduledTask[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  // Create / Edit Sheet state
  const [editingTask, setEditingTask] = useState<ScheduledTask | 'new' | null>(null);
  const [draft, setDraft] = useState<TaskDraft>(emptyDraft);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // History Sheet state
  const [historyTask, setHistoryTask] = useState<ScheduledTask | null>(null);
  const [historyRuns, setHistoryRuns] = useState<ScheduledRunRecord[]>([]);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [historyError, setHistoryError] = useState<string | null>(null);

  // Delete confirm Sheet state
  const [deleteTarget, setDeleteTarget] = useState<ScheduledTask | null>(null);

  const loadTasks = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await getJson<{ tasks: ScheduledTask[] }>('/api/scheduled', 'Could not load scheduled tasks');
      setTasks(Array.isArray(data.tasks) ? data.tasks : []);
    } catch (e) {
      setError(messageOf(e, 'Could not load scheduled tasks.'));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    let stale = false;
    void getJson<{ tasks: ScheduledTask[] }>('/api/scheduled', 'Could not load scheduled tasks')
      .then((data) => {
        if (!stale) setTasks(Array.isArray(data.tasks) ? data.tasks : []);
      })
      .catch((e) => {
        if (!stale) setError(messageOf(e, 'Could not load scheduled tasks.'));
      })
      .finally(() => {
        if (!stale) setLoading(false);
      });
    return () => {
      stale = true;
    };
  }, []);

  const openHistory = useCallback(async (task: ScheduledTask) => {
    setHistoryTask(task);
    setHistoryRuns([]);
    setHistoryError(null);
    setHistoryLoading(true);
    try {
      const data = await getJson<{ history: ScheduledRunRecord[] }>(
        `/api/scheduled/${encodeURIComponent(task.id)}/history`,
        'Could not load run history',
      );
      setHistoryRuns(Array.isArray(data.history) ? data.history : []);
    } catch (e) {
      setHistoryError(messageOf(e, 'Could not load run history.'));
    } finally {
      setHistoryLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!itemId || tasks.length === 0) return;
    const match = tasks.find((t) => t.id === itemId);
    if (!match) return;
    let stale = false;
    void getJson<{ history: ScheduledRunRecord[] }>(
      `/api/scheduled/${encodeURIComponent(match.id)}/history`,
      'Could not load run history',
    )
      .then((data) => {
        if (!stale) {
          setHistoryTask(match);
          setHistoryError(null);
          setHistoryRuns(Array.isArray(data.history) ? data.history : []);
        }
      })
      .catch((e) => {
        if (!stale) {
          setHistoryTask(match);
          setHistoryError(messageOf(e, 'Could not load run history.'));
        }
      })
      .finally(() => {
        if (!stale) setHistoryLoading(false);
      });
    return () => {
      stale = true;
    };
  }, [itemId, tasks]);

  const openNew = () => {
    setFormError(null);
    setDraft(emptyDraft());
    setEditingTask('new');
  };

  const openEdit = (task: ScheduledTask) => {
    setFormError(null);
    setDraft(draftFromTask(task));
    setEditingTask(task);
  };

  const saveTask = async (e: React.FormEvent) => {
    e.preventDefault();
    setFormError(null);
    const built = buildTaskPayload(draft);
    if (!built.ok) {
      setFormError(built.error);
      return;
    }
    setSaving(true);
    try {
      if (editingTask === 'new') {
        const res = await getJson<{ task: ScheduledTask }>(
          '/api/scheduled',
          'Could not create task',
          postJson(built.payload, 'POST'),
        );
        setTasks((prev) => [res.task, ...prev]);
      } else if (editingTask) {
        const res = await getJson<{ task: ScheduledTask }>(
          `/api/scheduled/${encodeURIComponent(editingTask.id)}`,
          'Could not update task',
          postJson(built.payload, 'PUT'),
        );
        setTasks((prev) => prev.map((t) => (t.id === res.task.id ? res.task : t)));
      }
      setEditingTask(null);
    } catch (err) {
      setFormError(messageOf(err, 'Could not save task.'));
    } finally {
      setSaving(false);
    }
  };

  const togglePause = async (task: ScheduledTask) => {
    setBusyId(task.id);
    setActionError(null);
    const action = task.status === 'active' ? 'pause' : 'resume';
    try {
      const res = await getJson<{ task: ScheduledTask }>(
        `/api/scheduled/${encodeURIComponent(task.id)}/${action}`,
        `Could not ${action} task`,
        { method: 'POST' },
      );
      setTasks((prev) => prev.map((t) => (t.id === res.task.id ? res.task : t)));
    } catch (err) {
      setActionError(messageOf(err, `Could not ${action} task.`));
    } finally {
      setBusyId(null);
    }
  };

  const confirmDelete = async () => {
    if (!deleteTarget) return;
    const id = deleteTarget.id;
    setBusyId(id);
    setActionError(null);
    try {
      await getJson<{ deleted: boolean }>(
        `/api/scheduled/${encodeURIComponent(id)}`,
        'Could not delete task',
        { method: 'DELETE' },
      );
      setTasks((prev) => prev.filter((t) => t.id !== id));
      setDeleteTarget(null);
    } catch (err) {
      setActionError(messageOf(err, 'Could not delete task.'));
      setDeleteTarget(null);
    } finally {
      setBusyId(null);
    }
  };

  const activeCount = tasks.filter((t) => t.status === 'active').length;

  return (
    <div style={{ paddingBottom: '1rem' }}>
      <div
        className="m-strip"
        style={{ marginBottom: '0.75rem' }}
      >
        <div>
          <div style={{ fontWeight: 600 }}>
            {loading ? 'Loading…' : `${tasks.length} ${tasks.length === 1 ? 'task' : 'tasks'}`}
          </div>
          {!loading && !error && (
            <small style={{ color: 'var(--text-muted)' }}>
              {activeCount} active · Local Only safe
            </small>
          )}
        </div>
        <button type="button" className="m-pill m-strong" onClick={openNew}>
          <Icon path={PLUS_ICON} size={18} />
          <span>New task</span>
        </button>
      </div>

      {actionError && (
        <p className="m-problem" role="alert" style={{ marginBottom: '0.5rem' }}>
          {actionError}
        </p>
      )}

      {loading && <p className="m-note">Loading scheduled tasks…</p>}

      {!loading && error && (
        <div className="m-center" style={{ padding: '1.5rem 0.5rem', gap: '0.75rem' }}>
          <p className="m-problem" role="alert">{error}</p>
          <button type="button" className="m-pill" onClick={() => void loadTasks()}>
            Try again
          </button>
        </div>
      )}

      {!loading && !error && tasks.length === 0 && (
        <div className="m-center" style={{ padding: '2rem 0.75rem', gap: '0.75rem' }}>
          <Icon path={CLOCK_ICON} size={32} />
          <p>No scheduled tasks yet.</p>
          <p style={{ fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Set up one-time, recurring, or event-triggered reminders.
          </p>
          <button type="button" className="m-pill m-strong" onClick={openNew}>
            Create first task
          </button>
        </div>
      )}

      {!loading && !error && tasks.length > 0 && (
        <ul className="m-rows">
          {tasks.map((task) => {
            const isBusy = busyId === task.id;
            return (
              <li key={task.id} style={cardStyle}>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: '0.5rem' }}>
                  <div style={{ fontWeight: 600, overflowWrap: 'anywhere' }}>{task.title}</div>
                  <span style={badgeStyle(task.status)}>{STATUS_LABELS[task.status]}</span>
                </div>

                <div style={pillRowStyle}>
                  <span style={badgeStyle('neutral')}>{SCHEDULE_KIND_LABELS[task.schedule_kind]}</span>
                  <span style={{ fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
                    {scheduleSummary(task)}
                  </span>
                </div>

                <div style={{ fontSize: '0.875rem', color: 'var(--text-secondary)', overflowWrap: 'anywhere' }}>
                  {task.prompt}
                </div>

                <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem 1rem', fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
                  <span>Next run: {task.status === 'paused' ? 'Paused' : formatTimestamp(task.next_run_at)}</span>
                  <span>Last run: {formatTimestamp(task.last_run_at)}</span>
                </div>

                <div style={pillRowStyle}>
                  <span style={badgeStyle('neutral')}>
                    Notify: {NOTIFY_CHANNEL_LABELS[task.notify_channel]}
                  </span>
                </div>

                <div style={actionsRowStyle}>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    onClick={() => void togglePause(task)}
                  >
                    <Icon path={task.status === 'active' ? PAUSE_ICON : PLAY_ICON} size={16} />
                    <span>{task.status === 'active' ? 'Pause' : 'Resume'}</span>
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    onClick={() => openEdit(task)}
                  >
                    <Icon path={EDIT_ICON} size={16} />
                    <span>Edit</span>
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    onClick={() => void openHistory(task)}
                  >
                    <Icon path={CLOCK_ICON} size={16} />
                    <span>History</span>
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    aria-label={`Delete ${task.title}`}
                    style={{ color: 'var(--danger-text)' }}
                    onClick={() => setDeleteTarget(task)}
                  >
                    <Icon path={TRASH_ICON} size={16} />
                    <span>Delete</span>
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      )}

      {editingTask !== null && (
        <Sheet
          title={editingTask === 'new' ? 'New scheduled task' : 'Edit scheduled task'}
          onClose={() => setEditingTask(null)}
        >
          <form className="m-scroll" onSubmit={(e) => void saveTask(e)}>
            <div style={fieldStyle}>
              <label htmlFor="sched-title" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                Title
              </label>
              <input
                id="sched-title"
                type="text"
                value={draft.title}
                onChange={(e) => setDraft({ ...draft, title: e.target.value })}
                placeholder="Morning PR digest"
                maxLength={200}
                style={inputStyle}
                required
              />
            </div>

            <div style={fieldStyle}>
              <span style={{ fontWeight: 600, fontSize: '0.875rem' }}>Schedule</span>
              <div className="m-switch" role="group" aria-label="Schedule kind" style={{ width: '100%' }}>
                {(['one_time', 'recurring', 'event'] as ScheduleKind[]).map((kind) => (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={draft.schedule_kind === kind}
                    onClick={() => setDraft({ ...draft, schedule_kind: kind })}
                    style={{ flex: 1 }}
                  >
                    {SCHEDULE_KIND_LABELS[kind]}
                  </button>
                ))}
              </div>
            </div>

            {draft.schedule_kind === 'one_time' && (
              <div style={fieldStyle}>
                <label htmlFor="sched-run-at" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                  Date and time
                </label>
                <input
                  id="sched-run-at"
                  type="datetime-local"
                  value={draft.run_at_local}
                  onChange={(e) => setDraft({ ...draft, run_at_local: e.target.value })}
                  style={inputStyle}
                />
              </div>
            )}

            {draft.schedule_kind === 'recurring' && (
              <div style={fieldStyle}>
                <span style={{ fontWeight: 600, fontSize: '0.875rem' }}>Cadence</span>
                <div style={pillRowStyle}>
                  {(['hourly', 'daily', 'weekly'] as RecurringInterval[]).map((iv) => (
                    <button
                      key={iv}
                      type="button"
                      className={draft.interval === iv ? 'm-pill m-strong' : 'm-pill'}
                      aria-pressed={draft.interval === iv}
                      onClick={() => setDraft({ ...draft, interval: iv })}
                    >
                      {INTERVAL_LABELS[iv]}
                    </button>
                  ))}
                  <button
                    type="button"
                    className={draft.interval === 'custom' ? 'm-pill m-strong' : 'm-pill'}
                    aria-pressed={draft.interval === 'custom'}
                    onClick={() => setDraft({ ...draft, interval: 'custom' })}
                  >
                    Custom cron
                  </button>
                </div>
                {draft.interval === 'custom' && (
                  <div style={{ marginTop: '0.5rem' }}>
                    <label htmlFor="sched-cron" style={{ fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
                      5-field cron (min hour day month weekday)
                    </label>
                    <input
                      id="sched-cron"
                      type="text"
                      value={draft.cron_expr}
                      onChange={(e) => setDraft({ ...draft, cron_expr: e.target.value })}
                      placeholder="0 9 * * 1-5"
                      style={{ ...inputStyle, fontFamily: 'var(--font-mono)', marginTop: '0.25rem' }}
                    />
                  </div>
                )}
              </div>
            )}

            {draft.schedule_kind === 'event' && (
              <div style={fieldStyle}>
                <label htmlFor="sched-event" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                  Trigger event
                </label>
                <select
                  id="sched-event"
                  value={draft.event_trigger}
                  onChange={(e) => setDraft({ ...draft, event_trigger: e.target.value as EventTrigger })}
                  style={inputStyle}
                >
                  {EVENT_TRIGGERS.map((trigger) => (
                    <option key={trigger} value={trigger}>
                      {EVENT_TRIGGER_LABELS[trigger]}
                    </option>
                  ))}
                </select>
              </div>
            )}

            <div style={fieldStyle}>
              <label htmlFor="sched-prompt" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                Instructions
              </label>
              <textarea
                id="sched-prompt"
                rows={4}
                value={draft.prompt}
                onChange={(e) => setDraft({ ...draft, prompt: e.target.value })}
                placeholder="What should Harness prepare when this runs?"
                style={inputStyle}
                required
              />
            </div>

            <div style={fieldStyle}>
              <label htmlFor="sched-notify" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                Notify channel
              </label>
              <select
                id="sched-notify"
                value={draft.notify_channel}
                onChange={(e) => setDraft({ ...draft, notify_channel: e.target.value as NotifyChannel })}
                style={inputStyle}
              >
                {NOTIFY_CHANNELS.map((ch) => (
                  <option key={ch} value={ch}>
                    {NOTIFY_CHANNEL_LABELS[ch]}
                  </option>
                ))}
              </select>
              <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>
                Preferences stay on this computer unless you opt in to push.
              </small>
            </div>

            {formError && (
              <p className="m-problem" role="alert" style={{ marginBottom: '0.75rem' }}>
                {formError}
              </p>
            )}

            <div className="m-bottom-bar" style={{ justifyContent: 'flex-end' }}>
              <button type="button" className="m-pill" onClick={() => setEditingTask(null)} disabled={saving}>
                Cancel
              </button>
              <button type="submit" className="m-pill m-strong" disabled={saving}>
                {saving ? 'Saving…' : editingTask === 'new' ? 'Create task' : 'Save changes'}
              </button>
            </div>
          </form>
        </Sheet>
      )}

      {historyTask && (
        <Sheet title={`History: ${historyTask.title}`} onClose={() => setHistoryTask(null)}>
          <div className="m-scroll">
            {historyLoading && <p className="m-note">Loading run history…</p>}
            {!historyLoading && historyError && (
              <p className="m-problem" role="alert">{historyError}</p>
            )}
            {!historyLoading && !historyError && historyRuns.length === 0 && (
              <p className="m-note">This task has not run yet.</p>
            )}
            {!historyLoading && !historyError && historyRuns.length > 0 && (
              <ul className="m-rows">
                {historyRuns.map((run) => (
                  <li key={run.id} style={cardStyle}>
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: '0.5rem' }}>
                      <span style={badgeStyle(run.status === 'succeeded' ? 'active' : 'neutral')}>
                        {RUN_STATUS_LABELS[run.status]}
                      </span>
                      <small style={{ color: 'var(--text-muted)' }}>
                        {formatTimestamp(run.started_at)}
                      </small>
                    </div>
                    <div style={{ fontSize: '0.875rem', overflowWrap: 'anywhere' }}>
                      {run.summary || 'No summary recorded.'}
                    </div>
                    {run.finished_at && (
                      <small style={{ color: 'var(--text-muted)' }}>
                        Finished {formatTimestamp(run.finished_at)}
                      </small>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </div>
        </Sheet>
      )}

      {deleteTarget && (
        <Sheet title="Delete task?" onClose={() => setDeleteTarget(null)}>
          <div className="m-scroll">
            <p>
              Remove <strong>{deleteTarget.title}</strong> and its run history? This cannot be undone.
            </p>
            <div className="m-bottom-bar" style={{ justifyContent: 'flex-end' }}>
              <button type="button" className="m-pill" onClick={() => setDeleteTarget(null)}>
                Cancel
              </button>
              <button
                type="button"
                className="m-pill"
                style={{ color: 'var(--danger-text)', borderColor: 'var(--danger-text)', fontWeight: 600 }}
                disabled={busyId === deleteTarget.id}
                onClick={() => void confirmDelete()}
              >
                {busyId === deleteTarget.id ? 'Deleting…' : 'Delete'}
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
