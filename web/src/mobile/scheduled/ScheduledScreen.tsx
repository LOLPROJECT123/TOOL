import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { answerLost, changeBoard, failuresFor, GatewayProblem, getJson, listCheck, messageOf, postJson, shortName, statusText, stillRunning } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { onShownAgain } from '../../components/shownAgain';
import { noticeWords, parseReport, type Notice } from '../../components/notices/logic';
import { Icon } from '../shell/icons';
import {
  ALERT_WORDS,
  buildTaskPayload,
  draftFromTask,
  draftsEqual,
  emptyDraft,
  eventName,
  eventReminderWords,
  eventWhen,
  splitEvents,
  type Happened,
  EVENT_TRIGGERS,
  formatTimestamp,
  formatUtcAndLocalTime,
  historyWords,
  HONEST_NOTE,
  INTERVAL_LABELS,
  SCHEDULE_KIND_LABELS,
  scheduleSummary,
  STATUS_LABELS,
  taskContent,
  UNREAD_REMINDERS,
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

type Reminder = Extract<Notice, { kind: 'reminder' }>;

const PUT_AWAY_MS = 60_000;
const readWords = (at: Date) => `Read at ${at.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })}.`;

// Changes in flight and failed, by task ('new' is the task being created).
// It lives as long as the page, not the screen.
const board = changeBoard<TaskDraft>();

export default function ScheduledScreen() {
  const [tasks, setTasks] = useState<ScheduledTask[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const changes = useSyncExternalStore(board.subscribe, board.get);

  // Create / Edit Sheet state
  const [editingTask, setEditingTask] = useState<ScheduledTask | 'new' | null>(null);
  const [initialDraft, setInitialDraft] = useState<TaskDraft>(emptyDraft);
  const [draft, setDraft] = useState<TaskDraft>(emptyDraft);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const formKey = editingTask && editingTask !== 'new' ? editingTask.id : 'new';
  const formChange = editingTask ? changes.running[formKey] : undefined;
  // This form's own save is running (not one left behind by a closed form).
  const saving = formChange !== undefined && !formChange.left;

  // The reminders that are due. `null`: not read, or the read failed.
  const [reminders, setReminders] = useState<Reminder[] | null>(null);
  const [remindersFailed, setRemindersFailed] = useState(false);
  const [away, setAway] = useState('');
  // The key of the reminder being put away.
  const [putting, setPutting] = useState('');
  const [readAt, setReadAt] = useState<Date | null>(null);
  const puttingRef = useRef(false);
  const remindersSeqRef = useRef(0);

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

  // What the due event reminders are for, by their notice.
  const [events, setEvents] = useState<Record<string, Happened>>({});

  // Delete confirm Sheet state
  const [deleteTarget, setDeleteTarget] = useState<ScheduledTask | null>(null);
  // The open form was filled with words kept from a failed save.
  const usedKeptRef = useRef(false);

  // The list has been read: later reads replace it without hiding it, so it
  // and the focus stay while they run, and when they fail.
  const listedRef = useRef(false);

  // They are the notices of "Needs you", so what is put away here is put away there.
  const loadReminders = useCallback(async () => {
    const seq = ++remindersSeqRef.current;
    let found: Reminder[] | null = null;
    try {
      const { rest, events: happened } = splitEvents(await getJson<unknown>('/api/notices', UNREAD_REMINDERS));
      const report = parseReport(rest);
      if (report && !report.unread.includes('reminders')) {
        found = report.notices.filter((n): n is Reminder => n.kind === 'reminder');
        if (seq === remindersSeqRef.current && mountedRef.current) setEvents(happened);
      }
    } catch {
      /* said on the screen */
    }
    if (seq !== remindersSeqRef.current || !mountedRef.current) return;
    setReminders(found);
    setRemindersFailed(found === null);
    if (found) setReadAt(new Date());
  }, []);

  const putAway = async (reminder: Reminder) => {
    if (puttingRef.current) return;
    puttingRef.current = true;
    setPutting(reminder.key);
    setAway('');
    try {
      const done = await getJson<{ ok?: unknown }>(
        `/api/notices/${encodeURIComponent(reminder.key)}/put-away`,
        'The request was refused',
        // A change has no time limit of its own.
        { ...postJson({ event: reminder.event }), signal: AbortSignal.timeout(PUT_AWAY_MS) },
      );
      if (done?.ok !== true) throw new Error('unreadable');
      setAway('The reminder was put away.');
    } catch (e) {
      const refused = messageOf(e, '');
      setAway(
        refused && !answerLost(e instanceof GatewayProblem ? e.status : null)
          ? `Could not put the reminder away. ${refused}`
          : 'Could not confirm that the reminder was put away.',
      );
    }
    puttingRef.current = false;
    setPutting('');
    await loadReminders();
  };

  const loadTasks = useCallback(async () => {
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    const quiet = listedRef.current;
    void loadReminders();
    if (!quiet) {
      setLoading(true);
      setError(null);
    }
    try {
      const data = await getJson<{ tasks: ScheduledTask[] }>('/api/scheduled', 'Could not load scheduled tasks');
      if (seq !== loadSeqRef.current || !mountedRef.current) return;
      if (!Array.isArray(data?.tasks)) {
        if (!quiet) setError('Could not read scheduled tasks.');
        return;
      }
      setTasks(data.tasks);
      listedRef.current = true;
    } catch (e) {
      if (seq !== loadSeqRef.current || !mountedRef.current) return;
      if (!quiet) setError(messageOf(e, 'Could not load scheduled tasks.'));
    } finally {
      if (seq === loadSeqRef.current && mountedRef.current) {
        setLoading(false);
      }
    }
  }, [loadReminders]);

  const reminderText = (r: Reminder) =>
    events[r.key] ? eventReminderWords(r, events[r.key]) : noticeWords(r);

  // A task saved with an event no longer offered keeps it on offer while edited.
  const savedEvent = editingTask !== null && editingTask !== 'new' ? editingTask.event_trigger : null;
  const offeredEvents: string[] = [...EVENT_TRIGGERS];
  if (savedEvent && !offeredEvents.includes(savedEvent)) offeredEvents.push(savedEvent);

  // Times move on while the page is out of sight.
  useEffect(() => onShownAgain(() => void loadTasks()), [loadTasks]);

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
        'Could not load the history',
      );
      if (seq !== historySeqRef.current || historyTaskIdRef.current !== task.id || !mountedRef.current) return;
      if (!Array.isArray(data?.history)) {
        setHistoryError('Could not read the history.');
        return;
      }
      setHistoryRuns(data.history);
    } catch (e) {
      if (seq !== historySeqRef.current || historyTaskIdRef.current !== task.id || !mountedRef.current) return;
      setHistoryError(messageOf(e, 'Could not load the history.'));
    } finally {
      if (seq === historySeqRef.current && historyTaskIdRef.current === task.id && mountedRef.current) {
        setHistoryLoading(false);
      }
    }
  };

  useEffect(() => {
    const unwatch = board.watch(() => void loadTasks());
    return () => {
      unwatch();
      board.leaveScreen();
    };
  }, [loadTasks]);

  const openNew = () => {
    formGenRef.current += 1;
    const fresh = emptyDraft();
    const kept = board.draft('new');
    usedKeptRef.current = kept !== undefined;
    setFormError(null);
    setConfirmDiscard(false);
    setInitialDraft(fresh);
    setDraft(kept ?? fresh);
    setEditingTask('new');
  };

  const openEdit = (task: ScheduledTask) => {
    formGenRef.current += 1;
    const fromTask = draftFromTask(task);
    const kept = board.draft(task.id);
    usedKeptRef.current = kept !== undefined;
    setFormError(null);
    setConfirmDiscard(false);
    setInitialDraft(fromTask);
    setDraft(kept ?? fromTask);
    setEditingTask(task);
  };

  const closeForm = () => {
    formGenRef.current += 1;
    board.leave(formKey);
    setFormError(null);
    setConfirmDiscard(false);
    setEditingTask(null);
  };

  const discardForm = () => {
    if (usedKeptRef.current) board.forget(formKey);
    closeForm();
  };

  const requestCloseForm = () => {
    if (!saving && !draftsEqual(draft, initialDraft)) {
      setConfirmDiscard(true);
      return;
    }
    // Kept words the owner emptied again do not come back.
    if (!saving && usedKeptRef.current) board.forget(formKey);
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
    const target = editingTask;
    if (!target) return;
    const creating = target === 'new';
    const name = shortName(creating ? draft.title : target.title);
    const failed = `Could not ${creating ? 'create' : 'save'} "${name}"`;
    setConfirmDiscard(false);
    await board.run(
      formKey,
      {
        running: stillRunning('saving', name),
        failed,
        action: 'save',
        same: creating ? draft.title.trim() : undefined,
        check: creating
          ? listCheck(name, 'the list', taskContent(built.payload), async (readMs) => {
              const data = await getJson<{ tasks: ScheduledTask[] }>('/api/scheduled', 'Could not load scheduled tasks', undefined, readMs);
              if (!Array.isArray(data?.tasks)) throw new Error('unreadable tasks');
              return data.tasks.map((t) => ({ id: t.id, content: taskContent(t) }));
            })
          : undefined,
        lost: () => {
          if (formGenRef.current === gen) setEditingTask(null);
        },
      },
      async () => {
        const res = await getJson<{ task: ScheduledTask }>(
          creating ? '/api/scheduled' : `/api/scheduled/${encodeURIComponent(target.id)}`,
          failed,
          postJson(built.payload, creating ? 'POST' : 'PUT'),
        );
        if (typeof res?.task?.id !== 'string') throw new Error('unreadable task');
        setTasks((prev) =>
          creating ? [res.task, ...prev] : prev.map((t) => (t.id === res.task.id ? res.task : t)),
        );
        // Read again: a list asked for earlier and answered later would drop it.
        void loadTasks();
        if (formGenRef.current === gen) {
          setConfirmDiscard(false);
          setEditingTask(null);
        }
      },
      () => (formGenRef.current === gen ? setFormError : null),
      draft,
    );
  };

  const togglePause = async (task: ScheduledTask) => {
    const action = task.status === 'active' ? 'pause' : 'resume';
    const name = shortName(task.title);
    const failed = `Could not ${action} "${name}"`;
    await board.run(
      task.id,
      { running: stillRunning(action === 'pause' ? 'pausing' : 'resuming', name), failed, action },
      async () => {
        const res = await getJson<{ task: ScheduledTask }>(
          `/api/scheduled/${encodeURIComponent(task.id)}/${action}`,
          failed,
          { method: 'POST' },
        );
        if (typeof res?.task?.id !== 'string') throw new Error('unreadable task');
        setTasks((prev) => prev.map((t) => (t.id === res.task.id ? res.task : t)));
        // A list asked for earlier and answered later would undo it.
        void loadTasks();
      },
    );
  };

  const openDelete = (task: ScheduledTask) => {
    deleteGenRef.current += 1;
    board.seen(task.id);
    setDeleteTarget(task);
  };

  const closeDelete = () => {
    deleteGenRef.current += 1;
    if (deleteTarget) board.leave(deleteTarget.id);
    setDeleteTarget(null);
  };

  const confirmDelete = async () => {
    if (!deleteTarget) return;
    const id = deleteTarget.id;
    const gen = deleteGenRef.current;
    const name = shortName(deleteTarget.title);
    const failed = `Could not delete "${name}"`;
    await board.run(id, { running: stillRunning('deleting', name), failed, action: 'delete' }, async () => {
      await getJson<{ deleted: boolean }>(`/api/scheduled/${encodeURIComponent(id)}`, failed, {
        method: 'DELETE',
      });
      setTasks((prev) => prev.filter((t) => t.id !== id));
      // Its reminder goes with it, and a list asked for earlier would bring it back.
      void loadTasks();
    });
    // The page shows how it went, so the question closes either way.
    if (deleteGenRef.current === gen) setDeleteTarget(null);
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

      {/* Always here, so that a screen reader hears its words change. */}
      <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
        {statusText(changes)}
      </p>
      {Object.entries(changes.failed).map(([key, text]) => (
        <div key={key} className="m-strip" style={{ marginBottom: '0.5rem' }}>
          <span className="m-problem" role={board.role(key)}>{text}</span>
          <button type="button" className="m-pill" aria-label={`Dismiss: ${text}`} onClick={() => board.dismiss(key)}>
            Dismiss
          </button>
        </div>
      ))}

      <section aria-label="Due reminders" style={{ marginBottom: '0.75rem' }}>
        <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
          {away}
        </p>
        {remindersFailed && (
          <div className="m-strip">
            <span className="m-problem" role="alert">{UNREAD_REMINDERS}</span>
            <button type="button" className="m-pill" onClick={() => void loadReminders()}>
              Check again
            </button>
          </div>
        )}
        {reminders && (
          <div className="m-strip">
            <span className="m-note">
              {reminders.length === 0 ? 'Nothing due. ' : ''}
              {readAt ? readWords(readAt) : ''}
            </span>
            <button type="button" className="m-pill" onClick={() => void loadReminders()}>
              Check again
            </button>
          </div>
        )}
        {!!reminders?.length && (
          <ul className="m-rows">
            {reminders.map((r) => (
              <li key={r.key} style={cardStyle}>
                <div style={{ overflowWrap: 'anywhere' }}>{reminderText(r)}</div>
                <div style={actionsRowStyle}>
                  <button
                    type="button"
                    className="m-pill"
                    aria-disabled={putting !== ''}
                    aria-label={`${putting === r.key ? 'Putting away' : 'Put away'}: ${r.title}`}
                    onClick={() => void putAway(r)}
                  >
                    {putting === r.key ? 'Putting away…' : 'Put away'}
                  </button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>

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
            Write down a one-time or recurring reminder.
          </p>
          <button type="button" className="m-pill m-strong" onClick={openNew}>
            Create first task
          </button>
        </div>
      )}

      {!loading && !error && tasks.length > 0 && (
        <ul className="m-rows">
          {tasks.map((task) => {
            const isBusy = task.id in changes.running;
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
                  {task.schedule_kind !== 'event' && (
                    <span>
                      Next reminder:{' '}
                      {task.status === 'paused'
                        ? 'Paused'
                        : task.schedule_kind === 'one_time' && !task.next_run_at
                          ? 'none'
                          : formatTimestamp(task.next_run_at)}
                    </span>
                  )}
                  {ALERT_WORDS[task.notify_channel] && <span>{ALERT_WORDS[task.notify_channel]}</span>}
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
                    onClick={discardForm}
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
                placeholder="Water the plants"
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
                  {offeredEvents.map((trigger) => (
                    <option key={trigger} value={trigger}>
                      {eventName(trigger)}
                    </option>
                  ))}
                </select>
                <small style={{ color: 'var(--text-muted)', fontSize: '0.8125rem' }}>{eventWhen(draft.event_trigger)}</small>
              </div>
            )}

            <div style={fieldStyle}>
              <label htmlFor="sched-prompt" style={{ fontWeight: 600, fontSize: '0.875rem' }}>
                Note to yourself
              </label>
              <textarea
                id="sched-prompt"
                rows={4}
                value={draft.prompt}
                onChange={(e) => {
                  setConfirmDiscard(false);
                  setDraft({ ...draft, prompt: e.target.value });
                }}
                placeholder="What do you want to remember?"
                style={inputStyle}
                required
              />
            </div>

            {formError && (
              <p className="m-problem" role="alert" style={{ marginBottom: '0.75rem' }}>
                {formError}
              </p>
            )}
            {failuresFor(changes, formKey).map(([key, text]) => (
              <p key={key} className="m-problem" role={board.role(key)}>{text}</p>
            ))}
            <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
              {formChange?.left ? formChange.text : ''}
            </p>

            <div className="m-bottom-bar" style={{ justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              <button type="button" className="m-pill" onClick={requestCloseForm}>
                {saving ? 'Close' : 'Cancel'}
              </button>
              <button type="submit" className="m-pill m-strong" disabled={formChange !== undefined}>
                {saving ? 'Saving…' : editingTask === 'new' ? 'Save task' : 'Save changes'}
              </button>
            </div>
          </form>
        </Sheet>
      )}

      {historyTask && (
        <Sheet title={`History: ${historyTask.title}`} onClose={closeHistory}>
          <div className="m-scroll">
            {historyLoading && <p className="m-note">Loading the history…</p>}
            {!historyLoading && historyError && (
              <p className="m-problem" role="alert">{historyError}</p>
            )}
            {!historyLoading && !historyError && historyRuns.length === 0 && (
              <p className="m-note">No reminders yet.</p>
            )}
            {!historyLoading && !historyError && historyRuns.length > 0 && (
              <ul className="m-rows">
                {historyRuns.map((run) => ({ run, shown: historyWords(run) })).map(({ run, shown }) => (
                  <li key={run.id} style={cardStyle}>
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: '0.5rem', flexWrap: 'wrap' }}>
                      <span style={badgeStyle(run.status === 'succeeded' ? 'active' : 'neutral')}>
                        {shown.label}
                      </span>
                      <small style={{ color: 'var(--text-muted)' }}>
                        {formatTimestamp(run.started_at)}
                      </small>
                    </div>
                    <div style={{ fontSize: '0.875rem', overflowWrap: 'anywhere' }}>
                      {shown.text}
                    </div>
                    {shown.finished && (
                      <small style={{ color: 'var(--text-muted)' }}>
                        Finished {formatTimestamp(shown.finished)}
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
              Remove <strong>{deleteTarget.title}</strong> and its history? This cannot be undone.
            </p>
            {failuresFor(changes, deleteTarget.id).map(([key, text]) => (
              <p key={key} className="m-problem" role={board.role(key)}>{text}</p>
            ))}
            <div className="m-bottom-bar" style={{ justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              <button
                type="button"
                className="m-pill"
                onClick={closeDelete}
              >
                {deleteTarget.id in changes.running ? 'Close' : 'Cancel'}
              </button>
              <button
                type="button"
                className="m-pill"
                style={{ color: 'var(--danger-text)', borderColor: 'var(--danger-text)', fontWeight: 600 }}
                disabled={deleteTarget.id in changes.running}
                onClick={() => void confirmDelete()}
              >
                {deleteTarget.id in changes.running ? 'Deleting…' : 'Delete'}
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
