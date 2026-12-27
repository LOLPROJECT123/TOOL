//! Reminders for what TOOL itself has just done (#140): a task waiting for an
//! event gets the same kind of reminder a time gives. As in `due`, this has a
//! database connection and the time, so it cannot start an agent, a model or a
//! command, and it sends nothing anywhere.
//!
//! Only two of the events a task can name have a place where they happen: an
//! approval being decided and a chat reply being saved. Nothing in TOOL is one
//! "the workspace changed", so such a task does not remind.
//!
//! A chat reply is one in the owner's saved chats, also one that ended at its
//! length limit. Stopped and failed replies do not count, nor do turns of bots,
//! of delegated work and of channels, temporary chats, or expired approvals.
//!
//! An event is noted where it happens, after the act is saved, and one thread
//! writes what was noted. The act does not wait for that write. The thread
//! shares the gateway's one database connection, so a later request can wait
//! while it runs its own few statements. It never holds the connection waiting
//! for another program's lock: it leaves, and tries again later. What happened
//! while TOOL was off is not made up afterwards.

use super::{RunStatus, MAX_HISTORY_LIMIT, REMINDER, REMINDER_EVENT};
use crate::context_view::store::clean_name;
use crate::db::{begin_step, ApprovalOutcome, Database};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long after a locked database the next try is made: at first, and at most.
const FIRST_RETRY: Duration = Duration::from_millis(50);
const LONGEST_RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Event {
    ChatReply,
    ApprovalDecided,
}

impl Event {
    /// The name a task waits for.
    fn name(self) -> &'static str {
        match self {
            Event::ChatReply => "on_session_complete",
            Event::ApprovalDecided => "on_approval_resolved",
        }
    }

    /// What the reminder says. Never anything from the chat or the approval.
    fn words(self) -> &'static str {
        match self {
            Event::ChatReply => "a chat reply finished",
            Event::ApprovalDecided => "an approval was decided",
        }
    }
}

/// Events not written yet: one entry for each database and event, however many
/// times it happened.
struct Pending {
    db: Database,
    event: Event,
    times: i64,
    /// When the first and the last of them happened.
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    retry: Duration,
    not_before: Instant,
}

impl Pending {
    fn one(db: &Database, event: Event, at: DateTime<Utc>) -> Self {
        Self {
            db: db.clone(),
            event,
            times: 1,
            first: at,
            last: at,
            retry: Duration::ZERO,
            not_before: Instant::now(),
        }
    }
}

struct Queue {
    pending: Vec<Pending>,
    /// Whether the writing thread has been started.
    writing: bool,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { pending: Vec::new(), writing: false });
static MORE: Condvar = Condvar::new();

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Says that `event` has just happened. Returns at once, and nothing that goes
/// wrong here reaches the caller.
pub(crate) fn happened(db: &Database, event: Event) {
    let new = Pending::one(db, event, Utc::now());
    let mut queue = queue();
    gather(&mut queue.pending, new);
    if !queue.writing {
        match std::thread::Builder::new().name("reminder-events".into()).spawn(write_all) {
            Ok(_) => queue.writing = true,
            Err(e) => tracing::warn!(error = %e, "reminders: could not write an event reminder"),
        }
    }
    MORE.notify_one();
}

/// `happened`, when a code did decide an approval.
pub(crate) fn approval_decided(db: &Database, outcome: &ApprovalOutcome) {
    if matches!(outcome, ApprovalOutcome::Decided(_)) {
        happened(db, Event::ApprovalDecided);
    }
}

fn gather(pending: &mut Vec<Pending>, new: Pending) {
    match pending.iter_mut().find(|p| p.event == new.event && p.db.same_connection(&new.db)) {
        Some(p) => {
            p.times = p.times.saturating_add(new.times);
            p.first = p.first.min(new.first);
            p.last = p.last.max(new.last);
            // What has to wait keeps waiting.
            p.retry = p.retry.max(new.retry);
            p.not_before = p.not_before.max(new.not_before);
        }
        None => pending.push(new),
    }
}

/// The writing thread.
fn write_all() {
    loop {
        let mut next = take();
        if !write(&next.db, next.event, next.first, next.last, next.times) {
            next.retry = (next.retry * 2).clamp(FIRST_RETRY, LONGEST_RETRY);
            next.not_before = Instant::now() + next.retry;
            gather(&mut queue().pending, next);
        }
    }
}

/// The next entry that is due, waiting for one.
fn take() -> Pending {
    let mut queue = queue();
    loop {
        let now = Instant::now();
        if let Some(due) = queue.pending.iter().position(|p| p.not_before <= now) {
            return queue.pending.remove(due);
        }
        queue = match queue.pending.iter().map(|p| p.not_before - now).min() {
            Some(wait) => MORE.wait_timeout(queue, wait).unwrap_or_else(PoisonError::into_inner).0,
            None => MORE.wait(queue).unwrap_or_else(PoisonError::into_inner),
        };
    }
}

/// `record`, without waiting for a lock. `false`: the database was locked, try
/// again. Any other failure is logged and goes no further. A panic is caught
/// while the database is held, so that the step is undone and the database
/// stays usable, and also around taking the database, so that one that an
/// earlier panic left unusable does not end the writing thread.
fn write(db: &Database, event: Event, first: DateTime<Utc>, last: DateTime<Utc>, times: i64) -> bool {
    let done = catch_unwind(AssertUnwindSafe(|| {
        db.with_conn(|c| {
            let step = || without_waiting(c, || record(c, event, first, last, times));
            Ok(catch_unwind(AssertUnwindSafe(step)))
        })
    }));
    // A database error names tables and columns, never what a task says.
    let problem = match done {
        Ok(Ok(Ok(Ok(_)))) => return true,
        Ok(Ok(Ok(Err(rusqlite::Error::SqliteFailure(e, _)))))
            if matches!(e.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) =>
        {
            return false
        }
        Ok(Ok(Ok(Err(e)))) => e.to_string(),
        Ok(Err(e)) => e.to_string(),
        Ok(Ok(Err(_))) | Err(_) => "it stopped unexpectedly".into(),
    };
    tracing::warn!(error = %problem, "reminders: could not write an event reminder");
    true
}

/// Run `f` with no wait for a lock, then give the connection its wait back.
fn without_waiting<T>(conn: &Connection, f: impl FnOnce() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    struct Restore<'c>(&'c Connection, Duration);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            if let Err(e) = self.0.busy_timeout(self.1) {
                tracing::warn!(error = %e, "reminders: could not restore the database wait");
            }
        }
    }
    let usual: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
    let _restore = Restore(conn, Duration::from_millis(usual.max(0).unsigned_abs()));
    conn.busy_timeout(Duration::ZERO)?;
    f()
}

/// The tasks waiting for `event` that were already as they are at `last`, each
/// with its title and whether that was so at `first` too: one made, changed or
/// resumed after an event is not reminded of it.
fn waiting(
    conn: &Connection,
    event: Event,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
) -> rusqlite::Result<Vec<(String, String, bool)>> {
    conn.prepare(
        "SELECT id, title, created_at <= ?3 AND updated_at <= ?3 FROM scheduled_tasks
         WHERE schedule_kind = 'event' AND status = 'active' AND event_trigger = ?1
             AND created_at <= ?2 AND updated_at <= ?2",
    )?
    .query_map(params![event.name(), last.to_rfc3339(), first.to_rfc3339()], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?
    .collect()
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![name],
        |r| r.get(0),
    )
}

/// Give every task waiting for `event` its reminder of `more` events that
/// happened from `first` to `last`. A task that began to wait in between is
/// told of the last one only: how many came after it began is not known. A task
/// has at most one event reminder that is not put away: further events are
/// counted in it. The row is written anew each time, so putting away
/// what was shown before does not hide what happened since. All of it is one
/// step, so two TOOLs on one database count into one reminder. Returns how many
/// tasks were reminded.
fn record(
    conn: &Connection,
    event: Event,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    more: i64,
) -> rusqlite::Result<usize> {
    // Looked at first without the write lock: mostly there is nothing to do.
    if !has_table(conn, "scheduled_tasks")? {
        return Ok(0);
    }
    super::migrate(conn)?;
    if waiting(conn, event, first, last)?.is_empty() {
        return Ok(0);
    }
    let step = begin_step(conn)?;
    step.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_event_reminders (
            run_id TEXT PRIMARY KEY, event TEXT NOT NULL, times INTEGER NOT NULL)",
    )?;
    let put_away_exists = has_table(&step, "notice_put_away")?;
    let tasks = waiting(&step, event, first, last)?;
    for (id, title, all_of_them) in &tasks {
        // The task's newest reminder, if it is one of this event.
        let newest: Option<(String, String, Option<String>, Option<i64>)> = step
            .query_row(
                "SELECT r.id, r.started_at, e.event, e.times FROM scheduled_task_runs r
                 LEFT JOIN scheduled_event_reminders e ON e.run_id = r.id
                 WHERE r.task_id = ?1 AND (instr(r.summary, ?2) = 1 OR instr(r.summary, ?3) = 1)
                 ORDER BY r.rowid DESC LIMIT 1",
                params![id, REMINDER, REMINDER_EVENT],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (mut since, more) = if *all_of_them { (first, more) } else { (last, 1) };
        let mut times = more;
        if let Some((run, started, Some(of), Some(counted))) = newest {
            // `notices` keeps what was put away under this key.
            let put_away = put_away_exists
                && step.query_row(
                    "SELECT EXISTS (SELECT 1 FROM notice_put_away WHERE notice_key = 'reminder.' || ?1 AND event = ?2)",
                    params![id, run],
                    |r| r.get::<_, bool>(0),
                )?;
            let started = DateTime::parse_from_rfc3339(&started).ok();
            if let Some(started) = started.filter(|_| of == event.name() && !put_away) {
                // Another TOOL may have written a later event first.
                since = since.min(started.with_timezone(&Utc));
                times = counted.saturating_add(more);
                step.execute("DELETE FROM scheduled_task_runs WHERE id = ?1", params![run])?;
                step.execute("DELETE FROM scheduled_event_reminders WHERE run_id = ?1", params![run])?;
            }
        }
        let often = if times > 1 { format!(", {times} times since") } else { " at".to_string() };
        let summary = format!(
            "{REMINDER_EVENT}{}”: {}{often} {} UTC. Nothing was run.",
            clean_name(title),
            event.words(),
            since.format("%Y-%m-%d %H:%M"),
        );
        let run = Uuid::new_v4().to_string();
        step.execute(
            "INSERT INTO scheduled_task_runs (id, task_id, status, started_at, finished_at, summary)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![run, id, RunStatus::Skipped.as_str(), since.to_rfc3339(), summary],
        )?;
        step.execute(
            "INSERT INTO scheduled_event_reminders (run_id, event, times) VALUES (?1, ?2, ?3)",
            params![run, event.name(), times],
        )?;
        // As for times: only so many reminders of a task are kept.
        step.execute(
            "DELETE FROM scheduled_task_runs WHERE task_id = ?1
                 AND (instr(summary, ?3) = 1 OR instr(summary, ?4) = 1) AND id NOT IN (
                 SELECT id FROM scheduled_task_runs WHERE task_id = ?1
                     AND (instr(summary, ?3) = 1 OR instr(summary, ?4) = 1)
                 ORDER BY rowid DESC LIMIT ?2)",
            params![id, MAX_HISTORY_LIMIT, REMINDER, REMINDER_EVENT],
        )?;
    }
    step.execute(
        "DELETE FROM scheduled_event_reminders WHERE run_id NOT IN (SELECT id FROM scheduled_task_runs)",
        [],
    )?;
    step.commit()?;
    Ok(tasks.len())
}

#[cfg(test)]
mod tests;
