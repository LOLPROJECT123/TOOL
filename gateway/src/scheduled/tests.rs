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
    assert!(CronExpr::parse("0 9 * * 0-7").is_ok());
    assert!(CronExpr::parse("0 9 * * 1-7").is_ok());
    assert!(CronExpr::parse("0 9 * * 5-7").is_ok());

    let every_day = CronExpr::parse("0 9 * * 0-7").unwrap();
    assert!(every_day.dows.iter().all(|b| *b));

    let mon_to_sun = CronExpr::parse("0 9 * * 1-7").unwrap();
    assert!(mon_to_sun.dows.iter().all(|b| *b));

    let fri_to_sun = CronExpr::parse("0 9 * * 5-7").unwrap();
    assert_eq!(fri_to_sun.dows, vec![true, false, false, false, false, true, true]);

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

#[test]
fn rescheduling_or_converting_to_one_time_clears_last_run_at() {
    let (_dir, db) = temp_db();

    // 1. One-time task that already ran -> reschedule to a new run_at.
    let one_time = create_task(
        &db,
        TaskInput {
            title: "One shot".into(),
            prompt: "Run once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2027-02-01T12:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    record_run(
        &db,
        &one_time.id,
        RunStatus::Succeeded,
        "2027-02-01T12:00:01Z",
        Some("2027-02-01T12:00:02Z"),
        "Initial run",
    )
    .unwrap();
    assert!(get_task(&db, &one_time.id).unwrap().next_run_at.is_none());

    // Editing only title with the SAME run_at preserves last_run_at.
    let same_time = update_task(
        &db,
        &one_time.id,
        TaskInput {
            title: "One shot renamed".into(),
            prompt: "Run once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2027-02-01T12:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert!(same_time.last_run_at.is_some());
    assert!(same_time.next_run_at.is_none());

    // Editing run_at to a new timestamp clears last_run_at and sets next_run_at.
    let rescheduled = update_task(
        &db,
        &one_time.id,
        TaskInput {
            title: "One shot rescheduled".into(),
            prompt: "Run again".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2027-03-01T12:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert!(rescheduled.last_run_at.is_none());
    assert_eq!(rescheduled.next_run_at.as_deref(), Some("2027-03-01T12:00:00+00:00"));

    // 2. Recurring task that already ran -> convert to OneTime.
    let recurring = create_task(
        &db,
        TaskInput {
            title: "Daily".into(),
            prompt: "Check".into(),
            schedule_kind: ScheduleKind::Recurring,
            run_at: None,
            interval: Some("daily".into()),
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    record_run(
        &db,
        &recurring.id,
        RunStatus::Succeeded,
        "2026-06-15T09:00:00Z",
        Some("2026-06-15T09:00:05Z"),
        "Daily run",
    )
    .unwrap();
    assert!(get_task(&db, &recurring.id).unwrap().last_run_at.is_some());

    let converted = update_task(
        &db,
        &recurring.id,
        TaskInput {
            title: "Now one-time".into(),
            prompt: "Check once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2027-04-01T10:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert!(converted.last_run_at.is_none());
    assert_eq!(converted.next_run_at.as_deref(), Some("2027-04-01T10:00:00+00:00"));
}

#[tokio::test]
async fn http_routes_require_owner_auth() {
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::{Arc, RwLock};
    use tower::ServiceExt;

    const OWNER_TOKEN: &str = "owner-test-token-0123456789abcdef01234567";
    let dir = TempDir::new().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("test.db");
    cfg.auth_token = OWNER_TOKEN.into();

    let db = Database::open(&cfg.db_path).unwrap();
    let session = db
        .create_session("sched", "local_only", "qwen3", "ollama", "Auto", "Simple", "native")
        .unwrap();
    let (_, agent_tok) = crate::principal::issue_agent(
        &db,
        &crate::principal::IssueAgent {
            agent_id: "sched-agent".into(),
            session_id: session.id,
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, device_tok) = crate::principal::issue_device(
        &db,
        &crate::principal::IssueDevice {
            name: "Test Phone".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();

    let state = crate::api::AppState {
        db,
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, OWNER_TOKEN).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    let app = crate::api::build_router(state);

    // Unauthenticated -> 401
    let r = Request::builder()
        .method("GET")
        .uri("/api/scheduled")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(r).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Device token -> 403
    let r = Request::builder()
        .method("GET")
        .uri("/api/scheduled")
        .header("authorization", format!("Bearer {device_tok}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(r).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Agent token -> 403
    let r = Request::builder()
        .method("GET")
        .uri("/api/scheduled")
        .header("authorization", format!("Bearer {agent_tok}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(r).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Owner token -> 200
    let r = Request::builder()
        .method("GET")
        .uri("/api/scheduled")
        .header("authorization", format!("Bearer {OWNER_TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(r).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}
