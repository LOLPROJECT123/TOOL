import { useCallback, useEffect, useRef, useState } from 'react';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { Icon } from '../shell/icons';
import {
  buildTaskPayload,
  draftFromTask,
  draftsEqual,
  emptyDraft,
  EVENT_TRIGGER_LABELS,
  EVENT_TRIGGERS,
  formatTimestamp,
  formatUtcAndLocalTime,
  HONEST_NOTE,
  INTERVAL_LABELS,
  RUN_STATUS_LABELS,
  SCHEDULE_KIND_LABELS,
  scheduleSummary,
  STATUS_LABELS,
  type EventTrigger,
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

const cardStyle: React.CSSProperties = {
  background: 'var(--bg-surface-subtle)',
  borderRadius: '1.25rem',
  padding: '0.875rem',
  marginBottom: '0.75rem',
  display: 'flex',
  flexDirection: 'column',
  gap: '0.5rem',
};

const noteBoxStyle: React.CSSProperties = {
  background: 'var(--bg-surface-subtle)',
  border: '1px solid var(--border)',
  borderRadius: '1rem',
  padding: '0.625rem 0.875rem',
  marginBottom: '0.75rem',
  fontSize: '0.875rem',
  color: 'var(--text-secondary)',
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
  minWidth: 0,
  maxWidth: '100%',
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

export default function ScheduledScreen() {
  const [tasks, setTasks] = useState<ScheduledTask[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());

  // Create / Edit Sheet state
  const [editingTask, setEditingTask] = useState<ScheduledTask | 'new' | null>(null);
  const [initialDraft, setInitialDraft] = useState<TaskDraft>(emptyDraft);
  const [draft, setDraft] = useState<TaskDraft>(emptyDraft);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const historySeqRef = useRef(0);
  const formGenRef = useRef(0);
  const deleteGenRef = useRef(0);

  // History Sheet state (with ref guard so stale responses never show under another task)
  const [historyTask, setHistoryTask] = useState<ScheduledTask | null>(null);
  const historyTaskIdRef = useRef<string | null>(null);
  const [historyRuns, setHistoryRuns] = useState<ScheduledRunRecord[]>([]);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [historyError, setHistoryError] = useState<string | null>(null);

  // Delete confirm Sheet state
  const [deleteTarget, setDeleteTarget] = useState<ScheduledTask | null>(null);

  const loadTasks = useCallback(async () => {
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    setLoading(true);
    setError(null);
    try {
      const data = await getJson<{ tasks: ScheduledTask[] }>('/api/scheduled', 'Could not load scheduled tasks');
      if (seq !== loadSeqRef.current || !mountedRef.current) return;
      if (!Array.isArray(data?.tasks)) {
        setError('Could not read scheduled tasks.');
        return;
      }
      setTasks(data.tasks);
    } catch (e) {
      if (seq !== loadSeqRef.current || !mountedRef.current) return;
      setError(messageOf(e, 'Could not load scheduled tasks.'));
    } finally {
      if (seq === loadSeqRef.current && mountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    mountedRef.current = true;
    void Promise.resolve().then(() => {
      if (!cancelled && mountedRef.current) void loadTasks();
    });
    return () => {
      cancelled = true;
      mountedRef.current = false;
      loadSeqRef.current += 1;
      historySeqRef.current += 1;
    };
  }, [loadTasks]);

  const closeHistory = () => {
    historySeqRef.current += 1;
    historyTaskIdRef.current = null;
    setHistoryTask(null);
    setHistoryRuns([]);
    setHistoryError(null);
    setHistoryLoading(false);
  };

  const openHistory = async (task: ScheduledTask) => {
    const seq = historySeqRef.current + 1;
    historySeqRef.current = seq;
    historyTaskIdRef.current = task.id;
    setHistoryTask(task);
    setHistoryRuns([]);
    setHistoryError(null);
    setHistoryLoading(true);
    try {
      const data = await getJson<{ history: ScheduledRunRecord[] }>(
        `/api/scheduled/${encodeURIComponent(task.id)}/history`,
        'Could not load run history',
      );
      if (seq !== historySeqRef.current || historyTaskIdRef.current !== task.id || !mountedRef.current) return;
      if (!Array.isArray(data?.history)) {
        setHistoryError('Could not read run history.');
        return;
      }
      setHistoryRuns(data.history);
    } catch (e) {
      if (seq !== historySeqRef.current || historyTaskIdRef.current !== task.id || !mountedRef.current) return;
      setHistoryError(messageOf(e, 'Could not load run history.'));
    } finally {
      if (seq === historySeqRef.current && historyTaskIdRef.current === task.id && mountedRef.current) {
        setHistoryLoading(false);
      }
    }
  };

  const openNew = () => {
    formGenRef.current += 1;
    const fresh = emptyDraft();
    setSaving(false);
    setFormError(null);
    setConfirmDiscard(false);
    setInitialDraft(fresh);
    setDraft(fresh);
    setEditingTask('new');
  };

  const openEdit = (task: ScheduledTask) => {
    formGenRef.current += 1;
    const fromTask = draftFromTask(task);
    setSaving(false);
    setFormError(null);
    setConfirmDiscard(false);
    setInitialDraft(fromTask);
    setDraft(fromTask);
    setEditingTask(task);
  };

  const closeForm = () => {
    formGenRef.current += 1;
    setSaving(false);
    setFormError(null);
    setConfirmDiscard(false);
    setEditingTask(null);
  };

  const requestCloseForm = () => {
    if (!saving && !draftsEqual(draft, initialDraft)) {
      setConfirmDiscard(true);
      return;
    }
    closeForm();
  };

  const saveTask = async (e: React.FormEvent) => {
    e.preventDefault();
    setFormError(null);
    const built = buildTaskPayload(draft, {
      existingRunAt: editingTask && editingTask !== 'new' ? editingTask.run_at : null,
    });
    if (!built.ok) {
      setFormError(built.error);
      return;
    }
    const gen = formGenRef.current;
    setSaving(true);
    try {
      if (editingTask === 'new') {
        const res = await getJson<{ task: ScheduledTask }>(
          '/api/scheduled',
          'Could not create task',
          postJson(built.payload, 'POST'),
        );
        if (!mountedRef.current) return;
        if (!res?.task || typeof res.task !== 'object' || typeof res.task.id !== 'string') {
          if (formGenRef.current === gen) setFormError('Could not save task.');
          return;
        }
        setTasks((prev) => [res.task, ...prev]);
      } else if (editingTask) {
        const res = await getJson<{ task: ScheduledTask }>(
          `/api/scheduled/${encodeURIComponent(editingTask.id)}`,
          'Could not update task',
          postJson(built.payload, 'PUT'),
        );
        if (!mountedRef.current) return;
        if (!res?.task || typeof res.task !== 'object' || typeof res.task.id !== 'string') {
          if (formGenRef.current === gen) setFormError('Could not save task.');
          return;
        }
        setTasks((prev) => prev.map((t) => (t.id === res.task.id ? res.task : t)));
      }
      if (formGenRef.current === gen) {
        setConfirmDiscard(false);
        setEditingTask(null);
      }
    } catch (err) {
      if (!mountedRef.current) return;
      if (formGenRef.current === gen) {
        setFormError(messageOf(err, 'Could not save task.'));
      }
    } finally {
      if (mountedRef.current && formGenRef.current === gen) {
        setSaving(false);
      }
    }
  };

  const addBusy = (id: string) => {
    setBusyIds((prev) => {
      if (prev.has(id)) return prev;
      const next = new Set(prev);
      next.add(id);
      return next;
    });
  };

  const removeBusy = (id: string) => {
    setBusyIds((prev) => {
      if (!prev.has(id)) return prev;
      const next = new Set(prev);
      next.delete(id);
      return next;
    });
  };

  const togglePause = async (task: ScheduledTask) => {
    addBusy(task.id);
    setActionError(null);
    const action = task.status === 'active' ? 'pause' : 'resume';
    try {
      const res = await getJson<{ task: ScheduledTask }>(
        `/api/scheduled/${encodeURIComponent(task.id)}/${action}`,
        `Could not ${action} "${task.title}"`,
        { method: 'POST' },
      );
      if (!mountedRef.current) return;
      if (!res?.task || typeof res.task !== 'object' || typeof res.task.id !== 'string') {
        setActionError(`Could not ${action} "${task.title}".`);
        return;
      }
      setTasks((prev) => prev.map((t) => (t.id === res.task.id ? res.task : t)));
    } catch (err) {
      if (!mountedRef.current) return;
      setActionError(messageOf(err, `Could not ${action} "${task.title}".`));
    } finally {
      if (mountedRef.current) {
        removeBusy(task.id);
      }
    }
  };

  const openDelete = (task: ScheduledTask) => {
    deleteGenRef.current += 1;
    setDeleteTarget(task);
  };

  const closeDelete = () => {
    deleteGenRef.current += 1;
    setDeleteTarget(null);
  };

  const confirmDelete = async () => {
    if (!deleteTarget) return;
    const id = deleteTarget.id;
    const gen = deleteGenRef.current;
    addBusy(id);
    setActionError(null);
    try {
      await getJson<{ deleted: boolean }>(
        `/api/scheduled/${encodeURIComponent(id)}`,
        'Could not delete task',
        { method: 'DELETE' },
      );
      if (!mountedRef.current) return;
      setTasks((prev) => prev.filter((t) => t.id !== id));
      if (deleteGenRef.current === gen) {
        setDeleteTarget(null);
      }
    } catch (err) {
      if (!mountedRef.current) return;
      setActionError(messageOf(err, 'Could not delete task.'));
      if (deleteGenRef.current === gen) {
        setDeleteTarget(null);
      }
    } finally {
      if (mountedRef.current) {
        removeBusy(id);
      }
    }
  };

  const savedCount = tasks.filter((t) => t.status === 'active').length;

  return (
    <div style={{ paddingBottom: '1rem' }}>
      <p style={noteBoxStyle} role="note">
        {HONEST_NOTE}
      </p>

      <div className="m-strip" style={{ marginBottom: '0.75rem' }}>
        <div>
          <div style={{ fontWeight: 600 }}>
            {loading
              ? 'Loading…'
              : error
                ? 'Could not load tasks'
                : `${tasks.length} ${tasks.length === 1 ? 'task' : 'tasks'}`}
          </div>
          {!loading && !error && (
            <small style={{ color: 'var(--text-muted)' }}>
              {savedCount} saved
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
            Write down one-time, recurring, or event reminders.
          </p>
          <button type="button" className="m-pill m-strong" onClick={openNew}>
            Create first task
          </button>
        </div>
      )}

      {!loading && !error && tasks.length > 0 && (
        <ul className="m-rows">
          {tasks.map((task) => {
            const isBusy = busyIds.has(task.id);
            const pauseLabel = task.status === 'active' ? `Pause ${task.title}` : `Resume ${task.title}`;
            return (
              <li key={task.id} style={cardStyle}>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: '0.5rem', flexWrap: 'wrap' }}>
                  <div style={{ fontWeight: 600, overflowWrap: 'anywhere', minWidth: 0 }}>{task.title}</div>
                  <span style={badgeStyle(task.status)}>{STATUS_LABELS[task.status]}</span>
                </div>

                <div style={pillRowStyle}>
                  <span style={badgeStyle('neutral')}>{SCHEDULE_KIND_LABELS[task.schedule_kind]}</span>
                  <span style={{ fontSize: '0.875rem', color: 'var(--text-secondary)', overflowWrap: 'anywhere' }}>
                    {scheduleSummary(task)}
                  </span>
                </div>

                <div style={{ fontSize: '0.875rem', color: 'var(--text-secondary)', overflowWrap: 'anywhere' }}>
                  {task.prompt}
                </div>

                <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem 1rem', fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
                  <span>Planned for: {task.status === 'paused' ? 'Paused' : formatTimestamp(task.next_run_at)}</span>
                  <span>Last run: {formatTimestamp(task.last_run_at)}</span>
                </div>

                <div style={actionsRowStyle}>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    aria-label={pauseLabel}
                    onClick={() => void togglePause(task)}
                  >
                    <Icon path={task.status === 'active' ? PAUSE_ICON : PLAY_ICON} size={16} />
                    <span>{task.status === 'active' ? 'Pause' : 'Resume'}</span>
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    aria-label={`Edit ${task.title}`}
                    onClick={() => openEdit(task)}
                  >
                    <Icon path={EDIT_ICON} size={16} />
                    <span>Edit</span>
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={isBusy}
                    aria-label={`History for ${task.title}`}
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
                    onClick={() => openDelete(task)}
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
          onClose={requestCloseForm}
        >
          <form className="m-scroll" onSubmit={(e) => void saveTask(e)}>
            <p style={noteBoxStyle} role="note">
              {HONEST_NOTE}
            </p>

            {confirmDiscard && (
              <div style={{ ...noteBoxStyle, borderColor: 'var(--danger-text)' }} role="alert">
                <p style={{ marginTop: 0 }}>Discard your unsaved changes?</p>
                <div style={pillRowStyle}>
                  <button
                    type="button"
                    className="m-pill"
                    onClick={() => setConfirmDiscard(false)}
                  >
                    Keep editing
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    style={{ color: 'var(--danger-text)', borderColor: 'var(--danger-text)', fontWeight: 600 }}
                    onClick={closeForm}
                  >
                    Discard
                  </button>
                </div>
              </div>
            )}

            <div style={fieldStyle}>
              <label htmlFor="sched-title" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                Title
              </label>
              <input
                id="sched-title"
                type="text"
                value={draft.title}
                onChange={(e) => {
                  setConfirmDiscard(false);
                  setDraft({ ...draft, title: e.target.value });
                }}
                placeholder="Morning PR digest"
                maxLength={200}
                style={inputStyle}
                required
              />
            </div>

            <div style={fieldStyle}>
              <span style={{ fontWeight: 600, fontSize: '0.875rem' }}>Type</span>
              <div role="group" aria-label="Task type" style={pillRowStyle}>
                {(['one_time', 'recurring', 'event'] as ScheduleKind[]).map((kind) => (
                  <button
                    key={kind}
                    type="button"
                    className={draft.schedule_kind === kind ? 'm-pill m-strong' : 'm-pill'}
                    aria-pressed={draft.schedule_kind === kind}
                    onClick={() => {
                      setConfirmDiscard(false);
                      setDraft({ ...draft, schedule_kind: kind });
                    }}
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
                  onChange={(e) => {
                    setConfirmDiscard(false);
                    setDraft({ ...draft, run_at_local: e.target.value });
                  }}
                  style={inputStyle}
                />
                <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>
                  Shown in your device&apos;s local time.
                </small>
              </div>
            )}

            {draft.schedule_kind === 'recurring' && (
              <div style={fieldStyle}>
                <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', gap: '0.25rem' }}>
                  <span style={{ fontWeight: 600, fontSize: '0.875rem' }}>Schedule</span>
                  <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>
                    Times are in UTC.
                  </small>
                </div>
                <div style={pillRowStyle}>
                  {(['hourly', 'daily', 'weekly'] as RecurringInterval[]).map((iv) => (
                    <button
                      key={iv}
                      type="button"
                      className={draft.interval === iv ? 'm-pill m-strong' : 'm-pill'}
                      aria-pressed={draft.interval === iv}
                      onClick={() => {
                        setConfirmDiscard(false);
                        setDraft({ ...draft, interval: iv });
                      }}
                    >
                      {INTERVAL_LABELS[iv]}
                    </button>
                  ))}
                  <button
                    type="button"
                    className={draft.interval === 'custom' ? 'm-pill m-strong' : 'm-pill'}
                    aria-pressed={draft.interval === 'custom'}
                    onClick={() => {
                      setConfirmDiscard(false);
                      setDraft({ ...draft, interval: 'custom' });
                    }}
                  >
                    Custom
                  </button>
                </div>
                {draft.interval === 'daily' && (
                  <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>
                    Daily at {formatUtcAndLocalTime(9, 0)}
                  </small>
                )}
                {draft.interval === 'weekly' && (
                  <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>
                    Weekly on Monday at {formatUtcAndLocalTime(9, 0)}
                  </small>
                )}
                {draft.interval === 'hourly' && (
                  <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>
                    Hourly on the hour (UTC)
                  </small>
                )}
                {draft.interval === 'custom' && (
                  <div style={{ marginTop: '0.5rem' }}>
                    <label htmlFor="sched-cron" style={{ fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
                      Cron schedule (times are in UTC: minute, hour, day, month, weekday)
                    </label>
                    <input
                      id="sched-cron"
                      type="text"
                      value={draft.cron_expr}
                      onChange={(e) => {
                        setConfirmDiscard(false);
                        setDraft({ ...draft, cron_expr: e.target.value });
                      }}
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
                  Event
                </label>
                <select
                  id="sched-event"
                  value={draft.event_trigger}
                  onChange={(e) => {
                    setConfirmDiscard(false);
                    setDraft({ ...draft, event_trigger: e.target.value as EventTrigger });
                  }}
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
                onChange={(e) => {
                  setConfirmDiscard(false);
                  setDraft({ ...draft, prompt: e.target.value });
                }}
                placeholder="What should Harness prepare when this runs?"
                style={inputStyle}
                required
              />
            </div>

            {formError && (
              <p className="m-problem" role="alert" style={{ marginBottom: '0.75rem' }}>
                {formError}
              </p>
            )}

            <div className="m-bottom-bar" style={{ justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              <button type="button" className="m-pill" onClick={requestCloseForm} disabled={saving}>
                Cancel
              </button>
              <button type="submit" className="m-pill m-strong" disabled={saving}>
                {saving ? 'Saving…' : editingTask === 'new' ? 'Save task' : 'Save changes'}
              </button>
            </div>
          </form>
        </Sheet>
      )}

      {historyTask && (
        <Sheet title={`History: ${historyTask.title}`} onClose={closeHistory}>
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
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: '0.5rem', flexWrap: 'wrap' }}>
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
        <Sheet
          title="Delete task?"
          onClose={closeDelete}
        >
          <div className="m-scroll">
            <p style={{ overflowWrap: 'anywhere' }}>
              Remove <strong>{deleteTarget.title}</strong> and its run history? This cannot be undone.
            </p>
            <div className="m-bottom-bar" style={{ justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              <button
                type="button"
                className="m-pill"
                onClick={closeDelete}
              >
                Cancel
              </button>
              <button
                type="button"
                className="m-pill"
                style={{ color: 'var(--danger-text)', borderColor: 'var(--danger-text)', fontWeight: 600 }}
                disabled={busyIds.has(deleteTarget.id)}
                onClick={() => void confirmDelete()}
              >
                {busyIds.has(deleteTarget.id) ? 'Deleting…' : 'Delete'}
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
