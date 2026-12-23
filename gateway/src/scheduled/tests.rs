use super::*;
use crate::db::Database;
use chrono::{TimeZone, Utc};
use tempfile::TempDir;

fn temp_db() -> (TempDir, Database) {
    let dir = TempDir::new().unwrap();
    let db = Database::open(&dir.path().join("test.db")).unwrap();
    (dir, db)
}

#[test]
fn cron_validation_accepts_valid_and_rejects_bad() {
    assert!(CronExpr::parse("0 9 * * 1-5").is_ok());
    assert!(CronExpr::parse("*/15 * * * *").is_ok());
    assert!(CronExpr::parse("0,30 8-18 1,15 * 0").is_ok());
    assert!(CronExpr::parse("0 0 * * 7").is_ok()); // 7 treated as Sunday (0)

    assert!(CronExpr::parse("").is_err());
    assert!(CronExpr::parse("0 9 * *").is_err()); // 4 fields
    assert!(CronExpr::parse("0 9 * * * *").is_err()); // 6 fields
    assert!(CronExpr::parse("60 9 * * *").is_err()); // minute out of range
    assert!(CronExpr::parse("0 24 * * *").is_err()); // hour out of range
    assert!(CronExpr::parse("0 9 32 * *").is_err()); // dom out of range
    assert!(CronExpr::parse("0 9 * 13 *").is_err()); // month out of range
    assert!(CronExpr::parse("0 9 * * 8").is_err()); // dow out of range
    assert!(CronExpr::parse("*/0 * * * *").is_err()); // zero step
    assert!(CronExpr::parse("0 17-9 * * *").is_err()); // reversed range
    assert!(CronExpr::parse(&"1".repeat(MAX_CRON_LEN + 1)).is_err());
}

#[test]
fn cron_next_after_computes_expected_times() {
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 8, 30, 0).unwrap(); // Monday
    let daily = CronExpr::parse("0 9 * * *").unwrap();
    assert_eq!(
        daily.next_after(now).unwrap(),
        Utc.with_ymd_and_hms(2026, 6, 15, 9, 0, 0).unwrap()
    );

    let after_nine = Utc.with_ymd_and_hms(2026, 6, 15, 9, 0, 0).unwrap();
    assert_eq!(
        daily.next_after(after_nine).unwrap(),
        Utc.with_ymd_and_hms(2026, 6, 16, 9, 0, 0).unwrap()
    );

    let step = CronExpr::parse("*/15 * * * *").unwrap();
    assert_eq!(
        step.next_after(now).unwrap(),
        Utc.with_ymd_and_hms(2026, 6, 15, 8, 45, 0).unwrap()
    );

    // Impossible date terminates quickly with None.
    let impossible = CronExpr::parse("0 9 31 2 *").unwrap();
    assert!(impossible.next_after(now).is_none());
}

#[test]
fn lifecycle_crud_pause_resume_and_delete() {
    let (_dir, db) = temp_db();

    // Create one-time task
    let created = create_task(
        &db,
        TaskInput {
            title: "Morning digest".into(),
            prompt: "Summarize open PRs".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2027-01-01T09:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::LocalToast,
        },
    )
    .unwrap();
    assert_eq!(created.status, TaskStatus::Active);
    assert_eq!(created.notify_channel, NotifyChannel::LocalToast);
    assert!(created.next_run_at.is_some());

    // Edit to recurring
    let updated = update_task(
        &db,
        &created.id,
        TaskInput {
            title: "Daily digest".into(),
            prompt: "Summarize open PRs and CI".into(),
            schedule_kind: ScheduleKind::Recurring,
            run_at: None,
            interval: Some("daily".into()),
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert_eq!(updated.title, "Daily digest");
    assert_eq!(updated.schedule_kind, ScheduleKind::Recurring);
    assert_eq!(updated.cron_expr.as_deref(), Some("0 9 * * *"));
    assert!(updated.next_run_at.is_some());

    // Pause removes next_run_at
    let paused = set_status(&db, &created.id, TaskStatus::Paused).unwrap();
    assert_eq!(paused.status, TaskStatus::Paused);
    assert!(paused.next_run_at.is_none());

    // Resume restores next_run_at
    let resumed = set_status(&db, &created.id, TaskStatus::Active).unwrap();
    assert_eq!(resumed.status, TaskStatus::Active);
    assert!(resumed.next_run_at.is_some());

    // List contains task
    let all = list_tasks(&db).unwrap();
    assert_eq!(all.len(), 1);

    // Delete removes task
    delete_task(&db, &created.id).unwrap();
    assert!(list_tasks(&db).unwrap().is_empty());
    assert!(matches!(get_task(&db, &created.id), Err(Refusal::NotFound(_))));
}

#[test]
fn event_task_validates_trigger_and_has_no_next_run() {
    let (_dir, db) = temp_db();

    let bad = create_task(
        &db,
        TaskInput {
            title: "Bad trigger".into(),
            prompt: "Do something".into(),
            schedule_kind: ScheduleKind::Event,
            run_at: None,
            interval: None,
            cron_expr: None,
            event_trigger: Some("on_invalid_event".into()),
            notify_channel: NotifyChannel::None,
        },
    );
    assert!(matches!(bad, Err(Refusal::Bad(_))));

    let ok = create_task(
        &db,
        TaskInput {
            title: "Post-approval summary".into(),
            prompt: "Summarize the approved action".into(),
            schedule_kind: ScheduleKind::Event,
            run_at: None,
            interval: None,
            cron_expr: None,
            event_trigger: Some("on_approval_resolved".into()),
            notify_channel: NotifyChannel::PhonePush,
        },
    )
    .unwrap();
    assert_eq!(ok.event_trigger.as_deref(), Some("on_approval_resolved"));
    assert_eq!(ok.notify_channel, NotifyChannel::PhonePush);
    assert!(ok.next_run_at.is_none());
}

#[test]
fn history_records_and_redacts_secrets() {
    let (_dir, db) = temp_db();
    let secret = "sk-test-scheduled-secret-1234567890abcdef";
    crate::sandbox::register_secret_value(secret);

    let task = create_task(
        &db,
        TaskInput {
            title: format!("Check token {secret}"),
            prompt: format!("Inspect config with {secret}"),
            schedule_kind: ScheduleKind::Recurring,
            run_at: None,
            interval: Some("hourly".into()),
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert!(!task.title.contains(secret));
    assert!(!task.prompt.contains(secret));

    let run = record_run(
        &db,
        &task.id,
        RunStatus::Succeeded,
        "2026-06-15T10:00:00Z",
        Some("2026-06-15T10:00:05Z"),
        &format!("Finished with key {secret}"),
    )
    .unwrap();
    assert!(!run.summary.contains(secret));

    let reloaded = get_task(&db, &task.id).unwrap();
    assert_eq!(reloaded.last_run_at.as_deref(), Some("2026-06-15T10:00:00Z"));

    let hist = list_history(&db, &task.id).unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].status, RunStatus::Succeeded);
    assert!(!hist[0].summary.contains(secret));

    // Delete cascades history
    delete_task(&db, &task.id).unwrap();
    assert!(matches!(list_history(&db, &task.id), Err(Refusal::NotFound(_))));
}

#[test]
fn one_time_task_clears_next_run_after_running() {
    let (_dir, db) = temp_db();
    let task = create_task(
        &db,
        TaskInput {
            title: "One shot".into(),
            prompt: "Run once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2027-02-01T12:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::None,
        },
    )
    .unwrap();
    assert!(task.next_run_at.is_some());

    record_run(
        &db,
        &task.id,
        RunStatus::Succeeded,
        "2027-02-01T12:00:01Z",
        Some("2027-02-01T12:00:03Z"),
        "Done",
    )
    .unwrap();

    let after = get_task(&db, &task.id).unwrap();
    assert!(after.next_run_at.is_none());
}

#[test]
fn no_artificial_task_count_cap() {
    let (_dir, db) = temp_db();
    for i in 0..30 {
        create_task(
            &db,
            TaskInput {
                title: format!("Task {i}"),
                prompt: format!("Do work {i}"),
                schedule_kind: ScheduleKind::Recurring,
                run_at: None,
                interval: Some("daily".into()),
                cron_expr: None,
                event_trigger: None,
                notify_channel: NotifyChannel::Inbox,
            },
        )
        .unwrap();
    }
    assert_eq!(list_tasks(&db).unwrap().len(), 30);
}
