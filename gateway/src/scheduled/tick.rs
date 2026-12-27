//! The loop that reminds (#140): once when TOOL starts, then every 30 seconds.
//! It has the database and the time, and nothing else.
//!
//! It is a thread of its own that sleeps between looks. So there is one look at
//! a time, a computer that slept gives one look on waking, and it ends with the
//! process without being waited for. A look is one transaction.

use crate::db::Database;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(30);

pub(crate) fn start(db: Database) {
    let started = std::thread::Builder::new().name("reminders".into()).spawn(move || {
        run(&db, Utc::now, || {
            std::thread::sleep(EVERY);
            true
        })
    });
    if let Err(e) = started {
        tracing::warn!(error = %e, "reminders: the loop could not be started");
    }
}

/// Look, wait, and again, until `wait` says to stop.
fn run(db: &Database, mut clock: impl FnMut() -> DateTime<Utc>, mut wait: impl FnMut() -> bool) {
    loop {
        look(db, |c| super::due::fire_due(c, clock()));
        if !wait() {
            break;
        }
    }
}

/// One look. A failure is logged and goes no further: also a panic, which is
/// caught while the database is held, so that the step is undone and the
/// database stays usable.
fn look(db: &Database, what: impl FnOnce(&Connection) -> rusqlite::Result<usize>) {
    let done = db.with_conn(|c| match catch_unwind(AssertUnwindSafe(|| what(c))) {
        Ok(found) => Ok(found?),
        Err(_) => Err(anyhow::anyhow!("the look stopped unexpectedly")),
    });
    // A database error names tables and columns, never what a task says.
    if let Err(e) = done {
        tracing::warn!(error = %e, "reminders: could not look for due tasks");
    }
}

#[cfg(test)]
mod tests {
    use super::super::{create_task, list_history, NotifyChannel, ScheduleKind, TaskInput};
    use super::*;
    use chrono::{DateTime, Duration, SecondsFormat};
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    fn temp_db() -> (TempDir, Database) {
        let dir = TempDir::new().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        (dir, db)
    }

    fn noon_in(days: i64) -> DateTime<Utc> {
        (Utc::now() + Duration::days(days)).date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc()
    }

    /// A task for `at`, or an hourly one.
    fn task(db: &Database, at: Option<DateTime<Utc>>) -> String {
        let input = TaskInput {
            title: "TITLE-TEXT".into(),
            prompt: "PROMPT-TEXT".into(),
            schedule_kind: if at.is_some() { ScheduleKind::OneTime } else { ScheduleKind::Recurring },
            run_at: at.map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
            interval: at.is_none().then(|| "hourly".into()),
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        };
        create_task(db, input).unwrap().id
    }

    fn rows(db: &Database, id: &str) -> usize {
        list_history(db, id).unwrap().len()
    }

    #[test]
    fn it_looks_at_once_and_then_after_each_wait() {
        let (_dir, db) = temp_db();
        let at = noon_in(2);
        let id = task(&db, Some(at));
        let mut times = [at - Duration::seconds(1), at, at + Duration::seconds(30)].into_iter();
        let mut seen = Vec::new();
        run(&db, || times.next().unwrap(), || {
            seen.push(rows(&db, &id));
            seen.len() < 3
        });
        assert_eq!(seen, [0, 1, 1]);
    }

    #[test]
    fn a_computer_that_slept_gets_one_look_and_one_reminder() {
        let (_dir, db) = temp_db();
        let id = task(&db, None);
        let start = Utc::now() + Duration::hours(2);
        let mut times = [start, start + Duration::days(1)].into_iter();
        let mut seen = Vec::new();
        run(&db, || times.next().unwrap(), || {
            seen.push(rows(&db, &id));
            seen.len() < 2
        });
        assert_eq!(seen, [1, 2]);
    }

    #[test]
    fn a_look_that_panics_is_undone_and_the_database_stays_usable() {
        let (_dir, db) = temp_db();
        task(&db, None);
        look(&db, |c| {
            let step = crate::db::begin_step(c)?;
            step.execute("DELETE FROM scheduled_tasks", [])?;
            panic!("boom");
        });
        let count = "SELECT COUNT(*) FROM scheduled_tasks";
        let kept: i64 = db.with_conn(|c| Ok(c.query_row(count, [], |r| r.get(0))?)).unwrap();
        assert_eq!(kept, 1);
    }

    #[test]
    fn the_loop_goes_on_after_a_look_that_panics() {
        let (_dir, db) = temp_db();
        let at = noon_in(2);
        let id = task(&db, Some(at));
        let mut looks = 0;
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).finish();
        tracing::subscriber::with_default(subscriber, || {
            let clock = || {
                looks += 1;
                assert!(looks > 1, "the first look fails");
                at
            };
            let mut waits = 0;
            run(&db, clock, || {
                waits += 1;
                waits < 2
            })
        });
        assert_eq!(rows(&db, &id), 1);
        let said = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(said.contains("could not look for due tasks"), "{said}");
        assert!(!said.contains("TITLE-TEXT"), "{said}");
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_error_is_logged_without_the_task_and_the_loop_goes_on() {
        let (_dir, db) = temp_db();
        let at = noon_in(2);
        let id = task(&db, Some(at));
        let sql = |statement: &str| db.with_conn(|c| Ok(c.execute_batch(statement)?)).unwrap();
        sql("CREATE TRIGGER stuck BEFORE UPDATE OF next_due_at ON scheduled_tasks BEGIN SELECT RAISE(ABORT, 'no'); END");
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).finish();
        let mut waits = 0;
        tracing::subscriber::with_default(subscriber, || {
            run(&db, || at, || {
                waits += 1;
                if waits == 1 {
                    assert_eq!(rows(&db, &id), 0);
                    sql("DROP TRIGGER stuck");
                }
                waits < 2
            })
        });
        assert_eq!(rows(&db, &id), 1);
        let said = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(said.contains("could not look for due tasks"), "{said}");
        assert!(!said.contains("TITLE-TEXT") && !said.contains("PROMPT-TEXT"), "{said}");
    }
}
