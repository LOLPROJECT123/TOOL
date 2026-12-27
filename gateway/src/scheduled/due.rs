//! When a task is due (#140). A reminder reminds only: everything here gets a
//! database connection and the time, so it cannot start an agent, a model or a
//! command, and it sends nothing anywhere.
//!
//! `next_due_at` of a task is the time to remind at, empty when there is no
//! more to come, and NULL until it has been worked out.

use super::{compute_next_run, RunStatus, ScheduleKind, TaskStatus, MAX_HISTORY_LIMIT};
use crate::db::begin_step;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use uuid::Uuid;

/// A reminder written this long after it was due says that it is late.
const LATE_AFTER_SECS: i64 = 300;
/// How every reminder in the history begins, and what a late one also says.
pub(crate) const REMINDER: &str = "Reminder: this was due ";
pub(crate) const REMINDER_LATE: &str = "It is shown late.";
/// How the history summary of a reminder for an event starts, before the title.
pub(crate) const REMINDER_EVENT: &str = "Reminder: “";
/// Most times looked at to get past those already reminded of.
const MAX_STEPS: usize = 1000;
fn has_column(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('scheduled_tasks') WHERE name = 'next_due_at')",
        [],
        |r| r.get(0),
    )
}

/// Bring tables of an earlier version up to date, once.
pub(super) fn upgrade(conn: &Connection) -> rusqlite::Result<()> {
    if has_column(conn)? {
        return Ok(());
    }
    let step = begin_step(conn)?;
    // Asked again with the write lock: another TOOL may have just done it.
    if !has_column(&step)? {
        step.execute_batch("ALTER TABLE scheduled_tasks ADD COLUMN next_due_at TEXT")?;
        work_out(&step, Utc::now())?;
    }
    step.commit()
}

/// Give every active task that has no time worked out its next one. A
/// recurring task starts from `now`; a one-time task keeps its date, also a
/// past one, unless it has been used.
pub(super) fn work_out(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT id, schedule_kind, run_at, cron_expr, interval, last_run_at
         FROM scheduled_tasks WHERE status = 'active' AND next_due_at IS NULL",
    )?;
    let rows = stmt
        .query_map([], |r| {
            let text = |i: usize| r.get::<_, Option<String>>(i);
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, text(2)?, text(3)?, text(4)?, text(5)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, kind, run_at, cron, interval, last_run) in rows {
        let Ok(kind) = ScheduleKind::from_db(&kind) else { continue };
        let due = compute_next_run(
            kind,
            TaskStatus::Active,
            run_at.as_deref(),
            cron.as_deref(),
            interval.as_deref(),
            last_run.as_deref(),
            now,
        );
        conn.execute(
            "UPDATE scheduled_tasks SET next_due_at = ?2 WHERE id = ?1",
            params![id, due.unwrap_or_default()],
        )?;
    }
    Ok(())
}

fn time(stored: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(stored).ok().map(|t| t.with_timezone(&Utc))
}

/// A task that `fire_due` has something to do for.
struct Pending {
    id: String,
    recurring: bool,
    /// Not worked out yet, so there is no time to look at.
    due: Option<DateTime<Utc>>,
    /// The next time from `now`; empty when there is none.
    following: String,
}

/// The active tasks that are due, not worked out yet, or waiting for a time
/// further off than the schedule allows. Reads the tasks only.
fn pending(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<Vec<Pending>> {
    let mut stmt = conn.prepare(
        "SELECT id, schedule_kind, cron_expr, interval, next_due_at
         FROM scheduled_tasks WHERE status = 'active' AND next_due_at IS NOT ''",
    )?;
    let rows = stmt
        .query_map([], |r| {
            let text = |i: usize| r.get::<_, Option<String>>(i);
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, text(2)?, text(3)?, text(4)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut found = Vec::new();
    for (id, kind, cron, interval, stored) in rows {
        let recurring = kind == ScheduleKind::Recurring.as_str();
        let following = recurring
            .then(|| {
                let (cron, interval) = (cron.as_deref(), interval.as_deref());
                compute_next_run(ScheduleKind::Recurring, TaskStatus::Active, None, cron, interval, None, now)
            })
            .flatten()
            .unwrap_or_default();
        let due = match stored.as_deref() {
            None => None,
            Some(stored) => {
                let Some(due) = time(stored) else { continue };
                // Later than the schedule allows: the clock was ahead when it
                // was worked out.
                if due > now && !time(&following).is_some_and(|sooner| sooner < due) {
                    continue;
                }
                Some(due)
            }
        };
        found.push(Pending { id, recurring, due, following });
    }
    Ok(found)
}

/// The first time from `due` on that has no reminder yet, or that is after
/// `now`. `None` when there is none within `MAX_STEPS`.
fn first_new(conn: &Connection, id: &str, mut due: DateTime<Utc>, now: DateTime<Utc>) -> rusqlite::Result<Option<DateTime<Utc>>> {
    let (cron, interval): (Option<String>, Option<String>) = conn.query_row(
        "SELECT cron_expr, interval FROM scheduled_tasks WHERE id = ?1",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut said = conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM scheduled_task_runs
         WHERE task_id = ?1 AND started_at = ?2 AND instr(summary, ?3) = 1)",
    )?;
    for _ in 0..MAX_STEPS {
        if !said.query_row(params![id, due.to_rfc3339(), REMINDER], |r| r.get::<_, bool>(0))? {
            return Ok(Some(due));
        }
        let (cron, interval) = (cron.as_deref(), interval.as_deref());
        let next = compute_next_run(ScheduleKind::Recurring, TaskStatus::Active, None, cron, interval, None, due);
        let Some(next) = next.as_deref().and_then(time) else { break };
        if next > now {
            return Ok(Some(next));
        }
        due = next;
    }
    Ok(None)
}

/// Write one reminder into the history of each active task that is due, and
/// move its time on. Times missed meanwhile become that one reminder, and a
/// recurring task's time that has one gets no second one, however the clock was
/// set. All of it happens in one step, so two TOOLs on one database remind
/// once. Returns how many were written.
pub(crate) fn fire_due(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    super::migrate(conn)?;
    // Looked at first without the write lock: mostly there is nothing to do.
    if pending(conn, now)?.is_empty() {
        return Ok(0);
    }
    let step = begin_step(conn)?;
    work_out(&step, now)?;
    let mut written = 0;
    // Looked at again: another TOOL may have just done it.
    for Pending { id, recurring, due, following } in pending(&step, now)? {
        let Some(due) = due else { continue };
        let move_on = |to: &str| {
            step.execute("UPDATE scheduled_tasks SET next_due_at = ?2 WHERE id = ?1", params![id, to])
        };
        if due > now {
            move_on(&following)?;
            continue;
        }
        // The clock was set back over a time already reminded of: go on from
        // that time, to one that is new or still to come.
        let mut due = due;
        if recurring {
            match first_new(&step, &id, due, now)? {
                Some(next) if next <= now => due = next,
                Some(next) if next != due => {
                    move_on(&next.to_rfc3339())?;
                    continue;
                }
                Some(_) => {}
                None => {
                    move_on(&following)?;
                    continue;
                }
            }
        }
        let late = if (now - due).num_seconds() >= LATE_AFTER_SECS { format!(" {REMINDER_LATE}") } else { String::new() };
        let summary = format!("{REMINDER}{} UTC.{late} Nothing was run.", due.format("%Y-%m-%d %H:%M"));
        step.execute(
            "INSERT INTO scheduled_task_runs (id, task_id, status, started_at, finished_at, summary)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![Uuid::new_v4().to_string(), id, RunStatus::Skipped.as_str(), due.to_rfc3339(), summary],
        )?;
        move_on(&following)?;
        // An hourly task would otherwise grow without end. Only reminders go.
        step.execute(
            "DELETE FROM scheduled_task_runs WHERE task_id = ?1 AND instr(summary, ?3) = 1 AND id NOT IN (
                 SELECT id FROM scheduled_task_runs WHERE task_id = ?1 AND instr(summary, ?3) = 1
                 ORDER BY rowid DESC LIMIT ?2)",
            params![id, MAX_HISTORY_LIMIT, REMINDER],
        )?;
        written += 1;
    }
    step.commit()?;
    Ok(written)
}
