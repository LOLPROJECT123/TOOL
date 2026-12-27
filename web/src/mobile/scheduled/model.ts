// Pure types, labels, formatting, and validation for Scheduled tasks (#140).
// No React imports so this module is directly testable with `node --test`.

export type ScheduleKind = 'one_time' | 'recurring' | 'event';
export type RecurringInterval = 'hourly' | 'daily' | 'weekly';
export type TaskStatus = 'active' | 'paused';
export type NotifyChannel = 'inbox' | 'local_toast' | 'phone_push' | 'none';
export type RunStatus = 'succeeded' | 'failed' | 'skipped' | 'running';
export type EventTrigger = 'on_session_complete' | 'on_approval_resolved' | 'on_workspace_change';

export interface ScheduledTask {
  id: string;
  title: string;
  prompt: string;
  schedule_kind: ScheduleKind;
  run_at: string | null;
  interval: RecurringInterval | null;
  cron_expr: string | null;
  event_trigger: EventTrigger | null;
  notify_channel: NotifyChannel;
  status: TaskStatus;
  last_run_at: string | null;
  next_run_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface ScheduledRunRecord {
  id: string;
  task_id: string;
  status: RunStatus;
  started_at: string;
  finished_at: string | null;
  summary: string;
}

export interface TaskDraft {
  title: string;
  prompt: string;
  schedule_kind: ScheduleKind;
  /** Value from `<input type="datetime-local">`, e.g. `2026-06-20T09:00`. */
  run_at_local: string;
  interval: RecurringInterval | 'custom';
  cron_expr: string;
  event_trigger: EventTrigger;
  notify_channel: NotifyChannel;
}

export interface TaskPayload {
  title: string;
  prompt: string;
  schedule_kind: ScheduleKind;
  run_at?: string;
  interval?: RecurringInterval;
  cron_expr?: string;
  event_trigger?: EventTrigger;
  notify_channel: NotifyChannel;
}

export const HONEST_NOTE =
  'TOOL reminds you of these tasks. It never runs them. Reminders show here and in Needs you; no alert is sent. They show while TOOL is running, and late ones after it starts again.';

export const UNREAD_REMINDERS = 'Could not read the reminders, so some may be due.';

/** Alerts an earlier version let a task choose. Neither is sent. */
export const ALERT_WORDS: Partial<Record<NotifyChannel, string>> = {
  local_toast: 'Desktop alert: not available',
  phone_push: 'Phone alert: not available',
};

/** How the gateway begins the history row of a reminder: of a time, of an event. */
const REMINDERS = ['Reminder: this was due ', 'Reminder: “'];
/** What the "Run now" button of an earlier version saved, although nothing ran. */
const OLD_MANUAL_RUN = 'Manually triggered (intent recorded; scheduled tasks do not run shell commands directly).';

/** One history row as it is shown. */
export function historyWords(run: ScheduledRunRecord): { label: string; text: string; finished: string | null } {
  if (run.summary === OLD_MANUAL_RUN) {
    return { label: 'Not run', text: '“Run now” was pressed in an earlier version. Nothing was run.', finished: null };
  }
  const reminded = run.status === 'skipped' && REMINDERS.some((start) => run.summary.startsWith(start));
  return {
    label: reminded ? 'Reminded' : RUN_STATUS_LABELS[run.status],
    text: run.summary || 'No summary recorded.',
    finished: run.finished_at,
  };
}

export const SCHEDULE_KIND_LABELS: Record<ScheduleKind, string> = {
  one_time: 'One-time',
  recurring: 'Recurring',
  event: 'Event',
};

export const INTERVAL_LABELS: Record<RecurringInterval, string> = {
  hourly: 'Hourly',
  daily: 'Daily',
  weekly: 'Weekly',
};

export const EVENT_TRIGGER_LABELS: Record<EventTrigger, string> = {
  on_session_complete: 'Chat reply finished',
  on_approval_resolved: 'Approval decided',
  on_workspace_change: 'Workspace changed',
};

/** The events a new task can wait for. A task saved with another keeps it. */
export const EVENT_TRIGGERS: readonly EventTrigger[] = ['on_session_complete', 'on_approval_resolved'];

const EVENT_WHEN: Partial<Record<string, string>> = {
  on_session_complete:
    'Reminds you when a reply in one of your chats has finished. Not for stopped or failed replies, bots or temporary chats.',
  on_approval_resolved: 'Reminds you when an approval is approved or rejected, not when one expires.',
};

/** When a task waiting for this event reminds. */
export const eventWhen = (trigger: string): string =>
  EVENT_WHEN[trigger] ?? "TOOL can't notice this event yet, so it won't remind you.";

/** An event's name; one this page does not know is shown as it is. */
export const eventName = (trigger: string | null): string =>
  trigger ? (EVENT_TRIGGER_LABELS[trigger as EventTrigger] ?? trigger) : 'Event';

/** The event a reminder is for and how often it happened; `times` is `null` when not known. */
export interface Happened {
  name: string;
  times: number | null;
}

/**
 * Takes the event fields off the reminders of a notices answer, by notice key.
 * They are read here, so that an odd one neither makes the whole answer
 * unreadable nor lets the reminder read as a timed one.
 */
export function splitEvents(answer: unknown): { rest: unknown; events: Record<string, Happened> } {
  const events: Record<string, Happened> = {};
  const report = answer as { notices?: unknown } | null;
  if (!Array.isArray(report?.notices)) return { rest: answer, events };
  const notices = report.notices.map((notice: unknown) => {
    const { happened, times, ...plain } = (notice ?? {}) as Record<string, unknown>;
    if (plain.kind !== 'reminder' || happened === undefined) return notice;
    events[String(plain.key)] = {
      name: typeof happened === 'string' && happened ? happened : 'an event',
      times: Number.isInteger(times) && (times as number) >= 1 ? (times as number) : null,
    };
    return plain;
  });
  return { rest: { ...report, notices }, events };
}

const HAPPENED_WORDS: Partial<Record<string, string>> = {
  on_session_complete: 'a chat reply finished',
  on_approval_resolved: 'an approval was decided',
};

/** A due reminder of an event: `due` is when the first of them happened. */
export function eventReminderWords(
  r: { title: string; due: string; earlier: number; at_least: boolean },
  { name, times }: Happened,
): string {
  const what = Object.hasOwn(HAPPENED_WORDS, name) ? HAPPENED_WORDS[name] : name;
  const at = formatTimestamp(r.due);
  const often =
    times === null
      ? `, first at ${at}. How often is not known.`
      : times === 1
        ? ` at ${at}.`
        : `, ${times.toLocaleString('en-US')} times since ${at}.`;
  const some = r.at_least ? 'At least ' : '';
  const before =
    r.earlier > 0 ? ` ${some}${r.earlier} earlier reminder${r.earlier === 1 ? '' : 's'} of it came before.` : '';
  return `Reminder: “${r.title}”: ${what}${often}${before}`;
}

export const STATUS_LABELS: Record<TaskStatus, string> = {
  active: 'Saved',
  paused: 'Paused',
};

export const RUN_STATUS_LABELS: Record<RunStatus, string> = {
  succeeded: 'Succeeded',
  failed: 'Failed',
  skipped: 'Skipped',
  running: 'Running',
};

export function emptyDraft(nowMs = Date.now()): TaskDraft {
  const soon = new Date(nowMs + 60 * 60 * 1000);
  soon.setSeconds(0, 0);
  return {
    title: '',
    prompt: '',
    schedule_kind: 'recurring',
    run_at_local: toLocalDateTimeInput(soon.toISOString()),
    interval: 'daily',
    cron_expr: '0 9 * * *',
    event_trigger: 'on_session_complete',
    notify_channel: 'inbox',
  };
}

export function draftFromTask(task: ScheduledTask): TaskDraft {
  const isPreset = task.interval === 'hourly' || task.interval === 'daily' || task.interval === 'weekly';
  return {
    title: task.title,
    prompt: task.prompt,
    schedule_kind: task.schedule_kind,
    run_at_local: task.run_at ? toLocalDateTimeInput(task.run_at) : emptyDraft().run_at_local,
    interval: isPreset && task.interval ? task.interval : 'custom',
    cron_expr: task.cron_expr ?? '0 9 * * *',
    event_trigger: task.event_trigger ?? 'on_session_complete',
    notify_channel: task.notify_channel,
  };
}

export function draftsEqual(a: TaskDraft, b: TaskDraft): boolean {
  return (
    a.title === b.title &&
    a.prompt === b.prompt &&
    a.schedule_kind === b.schedule_kind &&
    a.run_at_local === b.run_at_local &&
    a.interval === b.interval &&
    a.cron_expr === b.cron_expr &&
    a.event_trigger === b.event_trigger
  );
}

/** Format an ISO string into `YYYY-MM-DDTHH:mm` for `<input type="datetime-local">`. */
export function toLocalDateTimeInput(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Format an ISO timestamp for compact mobile display, including the year when it differs from `now`. */
export function formatTimestamp(iso: string | null, now = new Date()): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return 'Unknown';
  const opts: Intl.DateTimeFormatOptions = {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  };
  if (d.getFullYear() !== now.getFullYear()) {
    opts.year = 'numeric';
  }
  return d.toLocaleString(undefined, opts);
}

/** Format a UTC hour/minute as `"09:00 UTC (4:00 AM here)"`. */
export function formatUtcAndLocalTime(utcHour: number, utcMinute = 0): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  const utcLabel = `${pad(utcHour)}:${pad(utcMinute)} UTC`;
  const ref = new Date(Date.UTC(2026, 0, 5, utcHour, utcMinute, 0));
  const localLabel = ref.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
  return `${utcLabel} (${localLabel} here)`;
}

/** Short human-readable description of a task's schedule, noting UTC + local time. */
export function scheduleSummary(task: ScheduledTask): string {
  if (task.schedule_kind === 'one_time') {
    return task.run_at ? `Planned for ${formatTimestamp(task.run_at)}` : 'One-time';
  }
  if (task.schedule_kind === 'event') {
    return `${eventName(task.event_trigger)} · ${eventWhen(task.event_trigger ?? '')}`;
  }
  if (task.interval === 'hourly') {
    return 'Hourly on the hour (UTC)';
  }
  if (task.interval === 'daily') {
    return `Daily at ${formatUtcAndLocalTime(9, 0)}`;
  }
  if (task.interval === 'weekly') {
    return `Weekly on Monday at ${formatUtcAndLocalTime(9, 0)}`;
  }
  return task.cron_expr ? `Cron: ${task.cron_expr} (UTC)` : 'Recurring (UTC)';
}

export interface BuildPayloadOptions {
  /** Existing stored ISO `run_at` when editing an existing task. */
  existingRunAt?: string | null;
  /** Override current time for deterministic tests. */
  nowMs?: number;
}

/**
 * A task's content and schedule, comparable between what was sent and what is
 * listed. The gateway writes a time in another form, and fills in the cron
 * line of an hourly, daily or weekly task.
 */
export const taskContent = (t: TaskPayload | ScheduledTask) =>
  JSON.stringify([
    t.title,
    t.prompt,
    t.schedule_kind,
    t.interval ?? null,
    t.interval ? null : (t.cron_expr ?? null),
    t.event_trigger ?? null,
    t.notify_channel,
    t.run_at ? Date.parse(t.run_at) : null,
  ]);

/** Validate a draft and build the API request payload, or return an error string. */
export function buildTaskPayload(
  draft: TaskDraft,
  options: BuildPayloadOptions = {},
): { ok: true; payload: TaskPayload } | { ok: false; error: string } {
  const nowMs = options.nowMs ?? Date.now();
  const title = draft.title.trim();
  if (!title) return { ok: false, error: 'Title is required.' };
  if (title.length > 200) return { ok: false, error: 'Title must be at most 200 characters.' };

  const prompt = draft.prompt.trim();
  if (!prompt) return { ok: false, error: 'Write a note to yourself.' };
  if (prompt.length > 16000) return { ok: false, error: 'The note must be at most 16,000 characters.' };

  if (draft.schedule_kind === 'one_time') {
    if (!draft.run_at_local.trim()) return { ok: false, error: 'Pick a date and time.' };
    const parsed = new Date(draft.run_at_local);
    if (Number.isNaN(parsed.getTime())) return { ok: false, error: 'Date and time is not valid.' };
    const existingMs = options.existingRunAt ? new Date(options.existingRunAt).getTime() : NaN;
    const unchanged =
      !Number.isNaN(existingMs) && Math.floor(existingMs / 60000) === Math.floor(parsed.getTime() / 60000);
    if (!unchanged && parsed.getTime() <= nowMs) {
      return { ok: false, error: 'Pick a date and time in the future.' };
    }
    return {
      ok: true,
      payload: {
        title,
        prompt,
        schedule_kind: 'one_time',
        run_at: parsed.toISOString(),
        notify_channel: draft.notify_channel,
      },
    };
  }

  if (draft.schedule_kind === 'recurring') {
    if (draft.interval === 'custom') {
      const cron = draft.cron_expr.trim();
      if (!cron) return { ok: false, error: 'Enter a cron schedule.' };
      if (cron.split(/\s+/).length !== 5) {
        return { ok: false, error: 'Cron schedule must have 5 parts: minute, hour, day, month, weekday.' };
      }
      return {
        ok: true,
        payload: {
          title,
          prompt,
          schedule_kind: 'recurring',
          cron_expr: cron,
          notify_channel: draft.notify_channel,
        },
      };
    }
    return {
      ok: true,
      payload: {
        title,
        prompt,
        schedule_kind: 'recurring',
        interval: draft.interval,
        notify_channel: draft.notify_channel,
      },
    };
  }

  return {
    ok: true,
    payload: {
      title,
      prompt,
      schedule_kind: 'event',
      event_trigger: draft.event_trigger,
      notify_channel: draft.notify_channel,
    },
  };
}
