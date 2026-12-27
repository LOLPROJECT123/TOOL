use super::*;
use crate::db::Database;
use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
use tempfile::TempDir;

fn temp_db() -> (TempDir, Database) {
    let dir = TempDir::new().unwrap();
    let db = Database::open(&dir.path().join("test.db")).unwrap();
    (dir, db)
}

/// Noon (UTC) in `days` days: one-time dates have to be in the future.
fn noon_in(days: i64) -> DateTime<Utc> {
    (Utc::now() + Duration::days(days)).date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc()
}

/// As the page sends it, such as `2027-02-01T12:00:00Z`.
fn sent(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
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
            run_at: Some(sent(noon_in(10))),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::None,
        },
    )
    .unwrap();
    assert_eq!(created.status, TaskStatus::Active);
    assert_eq!(created.notify_channel, NotifyChannel::None);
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
            notify_channel: NotifyChannel::None,
        },
    )
    .unwrap();
    assert_eq!(ok.event_trigger.as_deref(), Some("on_approval_resolved"));
    assert_eq!(ok.notify_channel, NotifyChannel::None);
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
    let first = noon_in(30);
    let task = create_task(
        &db,
        TaskInput {
            title: "One shot".into(),
            prompt: "Run once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some(sent(first)),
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
        &sent(first + Duration::seconds(1)),
        Some(sent(first + Duration::seconds(3)).as_str()),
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
    let (first, second, third) = (noon_in(30), noon_in(60), noon_in(90));

    // 1. One-time task that already ran -> reschedule to a new run_at.
    let one_time = create_task(
        &db,
        TaskInput {
            title: "One shot".into(),
            prompt: "Run once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some(sent(first)),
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
        &sent(first + Duration::seconds(1)),
        Some(sent(first + Duration::seconds(2)).as_str()),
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
            run_at: Some(sent(first)),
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
            run_at: Some(sent(second)),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert!(rescheduled.last_run_at.is_none());
    assert_eq!(rescheduled.next_run_at, Some(second.to_rfc3339()));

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
            run_at: Some(sent(third)),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert!(converted.last_run_at.is_none());
    assert_eq!(converted.next_run_at, Some(third.to_rfc3339()));
}

#[test]
fn rejects_impossible_cron_date_and_past_one_time_dates() {
    let (_dir, db) = temp_db();

    // Impossible calendar date never matches a future occurrence.
    let bad_cron = create_task(
        &db,
        TaskInput {
            title: "Never".into(),
            prompt: "Won't happen".into(),
            schedule_kind: ScheduleKind::Recurring,
            run_at: None,
            interval: None,
            cron_expr: Some("0 9 31 2 *".into()),
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    );
    assert!(matches!(bad_cron, Err(Refusal::Bad(_))));

    // Past one-time date rejected on create.
    let past_create = create_task(
        &db,
        TaskInput {
            title: "Past".into(),
            prompt: "Too late".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2020-01-01T00:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    );
    assert!(matches!(past_create, Err(Refusal::Bad(_))));

    // Create a valid future one-time task, then reject changing run_at to the past.
    let created = create_task(
        &db,
        TaskInput {
            title: "Future".into(),
            prompt: "Check".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some(sent(noon_in(30))),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();

    let past_edit = update_task(
        &db,
        &created.id,
        TaskInput {
            title: "Future".into(),
            prompt: "Check".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2020-01-01T00:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    );
    assert!(matches!(past_edit, Err(Refusal::Bad(_))));

    // Simulate a task whose stored run_at has already passed; editing title with
    // the SAME run_at is allowed.
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE scheduled_tasks SET run_at = '2020-05-01T09:00:00+00:00' WHERE id = ?1",
            params![created.id],
        )?;
        Ok(())
    })
    .unwrap();

    let unchanged_ok = update_task(
        &db,
        &created.id,
        TaskInput {
            title: "Renamed past task".into(),
            prompt: "Updated notes".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some("2020-05-01T09:00:00Z".into()),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    assert_eq!(unchanged_ok.title, "Renamed past task");
}

#[tokio::test]
async fn http_routes_require_owner_auth() {
    use crate::principal::{AgentPrincipal, Cap, DevicePrincipal, DeviceScope, Principal};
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
            session_id: session.id.clone(),
            caps: vec![Cap::ToolsCall],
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
            scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
            ttl_days: None,
        },
    )
    .unwrap();

    let state = crate::api::AppState {
        db: db.clone(),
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

    let sample_body = json!({
        "title": "Blocked",
        "prompt": "Should not save",
        "schedule_kind": "recurring",
        "interval": "daily",
        "notify_channel": "inbox"
    })
    .to_string();

    let endpoints = [
        ("GET", "/api/scheduled", String::new()),
        ("POST", "/api/scheduled", sample_body.clone()),
        ("PUT", "/api/scheduled/x", sample_body),
        ("POST", "/api/scheduled/x/pause", String::new()),
        ("POST", "/api/scheduled/x/resume", String::new()),
        ("DELETE", "/api/scheduled/x", String::new()),
        ("GET", "/api/scheduled/x/history", String::new()),
    ];

    // 1. With full router + auth middleware
    let app = crate::api::build_router(state.clone());
    for (m, uri, body) in &endpoints {
        // Unauthenticated -> 401
        let r = Request::builder()
            .method(*m)
            .uri(*uri)
            .header("content-type", "application/json")
            .body(Body::from(body.clone()))
            .unwrap();
        assert_eq!(app.clone().oneshot(r).await.unwrap().status(), StatusCode::UNAUTHORIZED, "anon {m} {uri}");

        // Device token -> 403
        let r = Request::builder()
            .method(*m)
            .uri(*uri)
            .header("authorization", format!("Bearer {device_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(body.clone()))
            .unwrap();
        assert_eq!(app.clone().oneshot(r).await.unwrap().status(), StatusCode::FORBIDDEN, "device {m} {uri}");

        // Agent token -> 403
        let r = Request::builder()
            .method(*m)
            .uri(*uri)
            .header("authorization", format!("Bearer {agent_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(body.clone()))
            .unwrap();
        assert_eq!(app.clone().oneshot(r).await.unwrap().status(), StatusCode::FORBIDDEN, "agent {m} {uri}");
    }

    // Owner token -> 200 on list
    let r = Request::builder()
        .method("GET")
        .uri("/api/scheduled")
        .header("authorization", format!("Bearer {OWNER_TOKEN}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.clone().oneshot(r).await.unwrap().status(), StatusCode::OK);

    // 2. Without middleware (defense in depth via OwnerOnly extractor)
    let bare: Router = Router::new().nest("/api", routes()).with_state(state);
    let callers = [
        Principal::Agent(AgentPrincipal {
            id: "a".into(),
            agent_id: "coder".into(),
            session_id: session.id,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
            expires_at: i64::MAX,
            lineage: Default::default(),
        }),
        Principal::Device(DevicePrincipal {
            id: "d".into(),
            name: "phone".into(),
            scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
            expires_at: i64::MAX,
        }),
    ];
    for p in callers {
        for (m, uri, body) in &endpoints {
            let mut r = Request::builder()
                .method(*m)
                .uri(*uri)
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap();
            r.extensions_mut().insert(p.clone());
            assert_eq!(
                bare.clone().oneshot(r).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "bare {p:?} {m} {uri}"
            );
        }
    }

    // Nothing was saved by any refused caller.
    assert!(list_tasks(&db).unwrap().is_empty());
}

#[tokio::test]
async fn run_now_endpoint_does_not_fabricate_a_succeeded_run() {
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::{Arc, RwLock};
    use tower::ServiceExt;

    const OWNER_TOKEN: &str = "owner-test-token-manual-run-0123456789ab";
    let dir = TempDir::new().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("test.db");
    cfg.auth_token = OWNER_TOKEN.into();

    let db = Database::open(&cfg.db_path).unwrap();
    let state = crate::api::AppState {
        db: db.clone(),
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

    let one_time = create_task(
        &db,
        TaskInput {
            title: "One shot".into(),
            prompt: "Run once".into(),
            schedule_kind: ScheduleKind::OneTime,
            run_at: Some(sent(noon_in(20))),
            interval: None,
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::None,
        },
    )
    .unwrap();
    let recurring = create_task(
        &db,
        TaskInput {
            title: "Daily summary".into(),
            prompt: "Summarize PRs".into(),
            schedule_kind: ScheduleKind::Recurring,
            run_at: None,
            interval: Some("daily".into()),
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        },
    )
    .unwrap();
    let original_next_one_time = one_time.next_run_at.clone();

    for task in [&one_time, &recurring] {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/scheduled/{}/run", task.id))
            .header("authorization", format!("Bearer {OWNER_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert!(list_history(&db, &task.id).unwrap().is_empty());
    }

    let tasks = list_tasks(&db).unwrap();
    let after_one = tasks.iter().find(|t| t.id == one_time.id).unwrap();
    let after_rec = tasks.iter().find(|t| t.id == recurring.id).unwrap();
    assert!(after_one.last_run_at.is_none());
    assert_eq!(after_one.next_run_at, original_next_one_time);
    assert!(after_rec.last_run_at.is_none());
}

// When a task is due (#140).

fn task(kind: ScheduleKind, run_at: Option<DateTime<Utc>>) -> TaskInput {
    TaskInput {
        title: "Water the plants".into(),
        prompt: "Both of them".into(),
        schedule_kind: kind,
        run_at: run_at.map(sent),
        interval: (kind == ScheduleKind::Recurring).then(|| "hourly".into()),
        cron_expr: None,
        event_trigger: None,
        notify_channel: NotifyChannel::Inbox,
    }
}

fn fire(db: &Database, now: DateTime<Utc>) -> usize {
    db.with_conn(|c| Ok(due::fire_due(c, now)?)).unwrap()
}

fn history(db: &Database, id: &str) -> Vec<ScheduledRunRecord> {
    list_history(db, id).unwrap()
}

fn run_sql(db: &Database, sql: &str) {
    db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap()
}

fn next_due(db: &Database, id: &str) -> String {
    let sql = "SELECT COALESCE(next_due_at, 'NULL') FROM scheduled_tasks WHERE id = ?1";
    db.with_conn(|c| Ok(c.query_row(sql, params![id], |r| r.get(0))?)).unwrap()
}

/// The time the task is waiting for.
fn waiting(db: &Database, id: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&next_due(db, id)).unwrap().with_timezone(&Utc)
}

#[test]
fn a_due_task_is_reminded_of_once_and_nothing_is_run() {
    let (_dir, db) = temp_db();
    let at = noon_in(2);
    let due = create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap();
    let later = create_task(&db, task(ScheduleKind::OneTime, Some(noon_in(9)))).unwrap();

    assert_eq!(fire(&db, at - Duration::seconds(1)), 0);
    assert_eq!(fire(&db, at), 1);
    assert_eq!(fire(&db, at + Duration::seconds(30)), 0);

    let rows = history(&db, &due.id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, RunStatus::Skipped);
    assert_eq!(rows[0].started_at, at.to_rfc3339());
    assert_eq!(rows[0].finished_at, None);
    let said = format!("Reminder: this was due {} UTC. Nothing was run.", at.format("%Y-%m-%d %H:%M"));
    assert_eq!(rows[0].summary, said);
    let after = get_task(&db, &due.id).unwrap();
    assert_eq!((after.next_run_at, after.last_run_at), (None, None));
    assert!(history(&db, &later.id).is_empty());
}

#[test]
fn a_time_missed_while_off_is_reminded_of_after_a_restart_and_marked_late() {
    let (dir, db) = temp_db();
    let at = noon_in(2);
    let id = create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap().id;
    drop(db);
    let db = Database::open(&dir.path().join("test.db")).unwrap();
    assert_eq!(get_task(&db, &id).unwrap().next_run_at, Some(at.to_rfc3339()));
    assert_eq!(fire(&db, at + Duration::days(3)), 1);
    let row = &history(&db, &id)[0];
    assert_eq!(row.started_at, at.to_rfc3339());
    assert!(row.summary.contains("It is shown late."), "{}", row.summary);
}

#[test]
fn many_missed_times_are_one_reminder_and_a_clock_set_back_repeats_none() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let first = waiting(&db, &id);
    let ahead = first + Duration::hours(50) + Duration::minutes(10);

    assert_eq!(fire(&db, ahead), 1);
    assert_eq!(history(&db, &id)[0].started_at, first.to_rfc3339());
    assert_eq!(waiting(&db, &id), first + Duration::hours(51));

    // Set back to before the time reminded of: it is not said again.
    for now in [first - Duration::minutes(1), first, first + Duration::minutes(5)] {
        assert_eq!(fire(&db, now), 0);
    }
    assert_eq!(history(&db, &id).len(), 1);
    assert_eq!(waiting(&db, &id), first + Duration::hours(1));
}

#[test]
fn an_edit_or_a_resume_with_the_clock_set_back_repeats_no_reminder() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let first = waiting(&db, &id);
    // Reminded of with the clock at `first`; the real clock is now behind it.
    assert_eq!(fire(&db, first), 1);
    for resume in [false, true] {
        if resume {
            set_status(&db, &id, TaskStatus::Paused).unwrap();
            set_status(&db, &id, TaskStatus::Active).unwrap();
        } else {
            let mut renamed = task(ScheduleKind::Recurring, None);
            renamed.title = "Renamed".into();
            update_task(&db, &id, renamed).unwrap();
        }
        assert_eq!(fire(&db, first), 0, "resume: {resume}");
        assert_eq!(history(&db, &id).len(), 1);
        assert_eq!(waiting(&db, &id), first + Duration::hours(1));
    }
}

#[test]
fn a_clock_that_was_ahead_does_not_silence_a_recurring_task() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let first = waiting(&db, &id);
    // A week ahead, twice: the second reminder is dated next week.
    assert_eq!(fire(&db, first + Duration::days(7)), 1);
    assert_eq!(fire(&db, waiting(&db, &id)), 1);
    // Put right.
    assert_eq!(fire(&db, first - Duration::minutes(1)), 0);
    assert_eq!(fire(&db, first), 0, "said already");
    assert_eq!(fire(&db, first + Duration::hours(1)), 1);
}

#[test]
fn a_reminder_that_cannot_move_on_is_not_written() {
    let (_dir, db) = temp_db();
    let at = noon_in(2);
    let id = create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap().id;
    run_sql(&db, "CREATE TRIGGER stuck BEFORE UPDATE OF next_due_at ON scheduled_tasks BEGIN SELECT RAISE(ABORT, 'no'); END");
    assert!(db.with_conn(|c| Ok(due::fire_due(c, at)?)).is_err());
    assert!(history(&db, &id).is_empty());
    run_sql(&db, "DROP TRIGGER stuck");
    assert_eq!(fire(&db, at), 1);
}

#[test]
fn a_look_with_nothing_due_takes_no_write_lock() {
    let (dir, db) = temp_db();
    let at = noon_in(2);
    create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap();
    create_task(&db, task(ScheduleKind::Recurring, None)).unwrap();
    let other = Database::open(&dir.path().join("test.db")).unwrap();
    run_sql(&other, "BEGIN IMMEDIATE");
    assert_eq!(fire(&db, Utc::now()), 0);
    run_sql(&other, "ROLLBACK");
}

#[test]
fn a_time_worked_out_with_the_clock_ahead_is_worked_out_again() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let first = waiting(&db, &id);
    run_sql(&db, "UPDATE scheduled_tasks SET next_due_at = '2099-01-01T00:00:00+00:00'");
    assert_eq!(fire(&db, first - Duration::minutes(1)), 0);
    assert_eq!(waiting(&db, &id), first);
    assert_eq!(fire(&db, first), 1);
}

#[test]
fn paused_and_deleted_tasks_never_fire() {
    let (_dir, db) = temp_db();
    let at = noon_in(2);
    let once = create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap().id;
    let hourly = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let gone = create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap().id;
    set_status(&db, &once, TaskStatus::Paused).unwrap();
    set_status(&db, &hourly, TaskStatus::Paused).unwrap();
    delete_task(&db, &gone).unwrap();
    assert_eq!(fire(&db, at + Duration::days(1)), 0);

    // Resumed: nothing is owed for the pause, and the date still counts.
    run_sql(&db, "UPDATE scheduled_tasks SET next_due_at = '2020-01-01T00:00:00+00:00' WHERE schedule_kind = 'recurring'");
    set_status(&db, &hourly, TaskStatus::Active).unwrap();
    assert!(waiting(&db, &hourly) > Utc::now());
    set_status(&db, &once, TaskStatus::Active).unwrap();
    assert_eq!(waiting(&db, &once), at);
    // Resuming what is not paused drops nothing that is due.
    run_sql(&db, "UPDATE scheduled_tasks SET next_due_at = '2020-01-01T00:00:00+00:00' WHERE schedule_kind = 'recurring'");
    set_status(&db, &hourly, TaskStatus::Active).unwrap();
    assert_eq!(next_due(&db, &hourly), "2020-01-01T00:00:00+00:00");
}

#[test]
fn an_edit_works_the_time_out_again_without_losing_or_repeating_a_reminder() {
    let (_dir, db) = temp_db();
    let at = noon_in(2);
    let id = create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap().id;
    assert_eq!(fire(&db, at), 1);
    update_task(&db, &id, task(ScheduleKind::OneTime, Some(at))).unwrap();
    assert_eq!(next_due(&db, &id), "", "reminded of, and only renamed");
    let moved = update_task(&db, &id, task(ScheduleKind::OneTime, Some(noon_in(5)))).unwrap();
    assert_eq!(moved.next_run_at, Some(noon_in(5).to_rfc3339()));

    let hourly = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    run_sql(&db, "UPDATE scheduled_tasks SET next_due_at = '2020-01-01T00:00:00+00:00' WHERE schedule_kind = 'recurring'");
    update_task(&db, &hourly, task(ScheduleKind::Recurring, None)).unwrap();
    assert_eq!(next_due(&db, &hourly), "2020-01-01T00:00:00+00:00", "due and not yet said");
    let mut daily = task(ScheduleKind::Recurring, None);
    daily.interval = Some("daily".into());
    let daily = update_task(&db, &hourly, daily).unwrap();
    assert_eq!(next_due(&db, &hourly), daily.next_run_at.unwrap());
}

#[test]
fn two_connections_at_once_write_one_reminder() {
    let (dir, db) = temp_db();
    let at = noon_in(2);
    let ids: Vec<String> =
        (0..20).map(|_| create_task(&db, task(ScheduleKind::OneTime, Some(at))).unwrap().id).collect();
    let other = Database::open(&dir.path().join("test.db")).unwrap();
    let start = std::sync::Barrier::new(2);
    let written: usize = std::thread::scope(|s| {
        let both = [&db, &other].map(|db| {
            let start = &start;
            s.spawn(move || {
                start.wait();
                fire(db, at)
            })
        });
        both.into_iter().map(|t| t.join().unwrap()).sum()
    });
    assert_eq!(written, ids.len());
    assert!(ids.iter().all(|id| history(&db, id).len() == 1));
}

/// The tables as they were before `next_due_at`.
const OLD_TABLES: &str = "
    CREATE TABLE scheduled_tasks (
        id TEXT PRIMARY KEY, title TEXT NOT NULL, prompt TEXT NOT NULL, schedule_kind TEXT NOT NULL,
        run_at TEXT, interval TEXT, cron_expr TEXT, event_trigger TEXT, notify_channel TEXT NOT NULL,
        status TEXT NOT NULL, last_run_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
    CREATE TABLE scheduled_task_runs (
        id TEXT PRIMARY KEY, task_id TEXT NOT NULL, status TEXT NOT NULL, started_at TEXT NOT NULL,
        finished_at TEXT, summary TEXT NOT NULL);";

fn old_task(id: &str, kind: &str, run_at: &str, channel: &str, last_run: &str) -> String {
    let cron = if kind == "recurring" { "'0 * * * *'" } else { "NULL" };
    format!(
        "INSERT INTO scheduled_tasks VALUES ('{id}', 't', 'p', '{kind}', {run_at}, NULL, {cron}, NULL, \
         '{channel}', 'active', {last_run}, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');"
    )
}

#[test]
fn an_old_database_is_brought_up_to_date_by_two_at_once() {
    let (dir, db) = temp_db();
    run_sql(&db, OLD_TABLES);
    let past = "'2020-05-01T09:00:00+00:00'";
    run_sql(&db, &old_task("once", "one_time", past, "phone_push", "NULL"));
    run_sql(&db, &old_task("used", "one_time", past, "inbox", past));
    run_sql(&db, &old_task("hourly", "recurring", "NULL", "local_toast", "NULL"));
    // Its date had passed, and the old button was pressed: it is still owed.
    run_sql(&db, &old_task("button", "one_time", past, "inbox", past));
    run_sql(
        &db,
        "INSERT INTO scheduled_task_runs VALUES ('r', 'button', 'succeeded', '2020-05-01T09:00:00+00:00', NULL,
         'Manually triggered (intent recorded; scheduled tasks do not run shell commands directly).');",
    );
    let other = Database::open(&dir.path().join("test.db")).unwrap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        for db in [&db, &other] {
            let start = &start;
            s.spawn(move || {
                start.wait();
                assert_eq!(list_tasks(db).unwrap().len(), 4);
            });
        }
    });
    assert_eq!(next_due(&db, "once"), "2020-05-01T09:00:00+00:00");
    assert_eq!(next_due(&db, "used"), "");
    assert!(waiting(&db, "hourly") > Utc::now(), "nothing is owed from before");
    assert_eq!(fire(&db, Utc::now()), 2);
    assert!(history(&db, "once")[0].summary.contains("late"));
    // A choice saved earlier stays.
    assert_eq!(get_task(&db, "once").unwrap().notify_channel, NotifyChannel::PhonePush);
}

#[test]
fn phone_and_desktop_alerts_cannot_be_newly_chosen() {
    let (_dir, db) = temp_db();
    let with = |channel| {
        let mut input = task(ScheduleKind::Recurring, None);
        input.notify_channel = channel;
        input
    };
    for channel in [NotifyChannel::LocalToast, NotifyChannel::PhonePush] {
        let refused = create_task(&db, with(channel)).unwrap_err();
        assert_eq!(refused.message(), "Phone and desktop alerts are not available. Choose inbox or none.");
    }
    let id = create_task(&db, with(NotifyChannel::None)).unwrap().id;
    assert!(update_task(&db, &id, with(NotifyChannel::PhonePush)).is_err());
    run_sql(&db, "UPDATE scheduled_tasks SET notify_channel = 'local_toast'");
    assert!(update_task(&db, &id, with(NotifyChannel::LocalToast)).is_ok(), "kept as it was");
    assert!(update_task(&db, &id, with(NotifyChannel::PhonePush)).is_err());
}

#[test]
fn reminders_do_not_fill_the_history_without_end() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    // Older than every reminder, and no reminder.
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO scheduled_task_runs (id, task_id, status, started_at, finished_at, summary)
             VALUES ('run', ?1, 'succeeded', '2020-01-01T00:00:00+00:00', NULL, 'Done')",
            params![id],
        )?;
        Ok(())
    })
    .unwrap();
    let mut said = Vec::new();
    for _ in 0..MAX_HISTORY_LIMIT + 3 {
        said.push(waiting(&db, &id).to_rfc3339());
        assert_eq!(fire(&db, waiting(&db, &id)), 1);
    }
    let kept: Vec<String> = db
        .with_conn(|c| {
            let mut stmt = c.prepare("SELECT started_at FROM scheduled_task_runs ORDER BY started_at")?;
            let rows = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap();
    // The other row, then the newest reminders.
    assert_eq!(kept[0], "2020-01-01T00:00:00+00:00");
    assert_eq!(kept[1..], said[3..]);
}

#[test]
fn what_the_old_run_now_button_saved_is_taken_back() {
    let (dir, db) = temp_db();
    let said = "Manually triggered (intent recorded; scheduled tasks do not run shell commands directly).";
    let (early, late) = ("2026-06-01T10:00:00+00:00", "2026-06-02T10:00:00+00:00");
    let add = |schedule_kind, run_at: Option<String>| {
        let input = TaskInput {
            title: "t".into(),
            prompt: "p".into(),
            schedule_kind,
            run_at,
            interval: (schedule_kind == ScheduleKind::Recurring).then(|| "hourly".into()),
            cron_expr: None,
            event_trigger: None,
            notify_channel: NotifyChannel::Inbox,
        };
        create_task(&db, input).unwrap().id
    };
    let once = add(ScheduleKind::OneTime, Some(sent(noon_in(9))));
    let hourly = add(ScheduleKind::Recurring, None);
    let real = add(ScheduleKind::Recurring, None);
    let due = get_task(&db, &once).unwrap().next_run_at;
    // `real` had the button pressed, and something else set its last run later.
    let rows =
        [(&once, late, said), (&hourly, early, said), (&hourly, late, said), (&real, early, said), (&real, late, "Done")];
    db.with_conn(|c| {
        for (n, (task, at, summary)) in rows.iter().enumerate() {
            c.execute(
                "INSERT INTO scheduled_task_runs (id, task_id, status, started_at, finished_at, summary)
                 VALUES (?1, ?2, 'succeeded', ?3, ?3, ?4)",
                params![n.to_string(), task, at, summary],
            )?;
            c.execute("UPDATE scheduled_tasks SET last_run_at = ?2 WHERE id = ?1", params![task, at])?;
        }
        Ok(())
    })
    .unwrap();

    // Looked for on each use, so it has an index of its own.
    let plan: String = db
        .with_conn(|c| {
            let sql = "EXPLAIN QUERY PLAN SELECT 1 FROM scheduled_task_runs WHERE status = 'succeeded' AND summary = ?1";
            Ok(c.query_row(sql, params![said], |r| r.get(3))?)
        })
        .unwrap();
    assert!(plan.contains("idx_scheduled_runs_succeeded"), "{plan}");

    // Repeated by each use, also by another TOOL.
    for db in [db.clone(), Database::open(&dir.path().join("test.db")).unwrap()] {
        let last = |id: &str| get_task(&db, id).unwrap().last_run_at;
        assert_eq!((last(&once), last(&hourly)), (None, None));
        assert_eq!(last(&real).as_deref(), Some(late));
        assert_eq!(get_task(&db, &once).unwrap().next_run_at, due);
        for (task, skipped, succeeded) in [(&once, 1, 0), (&hourly, 2, 0), (&real, 1, 1)] {
            let rows = list_history(&db, task).unwrap();
            let count = |status| rows.iter().filter(|r| r.status == status).count();
            assert_eq!((count(RunStatus::Skipped), count(RunStatus::Succeeded)), (skipped, succeeded), "{task}");
            // Nothing ran, so nothing finished.
            assert!(rows.iter().filter(|r| r.status == RunStatus::Skipped).all(|r| r.finished_at.is_none()));
        }
    }
}

#[test]
fn times_missed_after_one_already_reminded_of_are_not_lost() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let first = waiting(&db, &id);
    assert_eq!(fire(&db, first), 1);
    // The clock is behind `first` again, so an edit waits for it once more.
    update_task(&db, &id, task(ScheduleKind::Recurring, None)).unwrap();
    assert_eq!(waiting(&db, &id), first);
    // Then TOOL is off for some hours.
    let now = first + Duration::hours(3) + Duration::minutes(30);
    assert_eq!(fire(&db, now), 1);
    let rows = history(&db, &id);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].started_at, (first + Duration::hours(1)).to_rfc3339());
    assert_eq!(waiting(&db, &id), first + Duration::hours(4));
}

#[test]
fn reminders_dated_by_a_wrong_clock_do_not_push_out_new_ones() {
    let (_dir, db) = temp_db();
    let id = create_task(&db, task(ScheduleKind::Recurring, None)).unwrap().id;
    let first = waiting(&db, &id);
    assert_eq!(fire(&db, first + Duration::days(365)), 1);
    for _ in 0..MAX_HISTORY_LIMIT {
        assert_eq!(fire(&db, waiting(&db, &id)), 1);
    }
    // Put right: the time is worked out again, then comes.
    assert_eq!(fire(&db, first + Duration::minutes(1)), 0);
    assert_eq!(fire(&db, first + Duration::hours(1)), 1);
    let kept = history(&db, &id);
    assert_eq!(kept.len() as i64, MAX_HISTORY_LIMIT);
    assert!(kept.iter().any(|r| r.started_at == (first + Duration::hours(1)).to_rfc3339()));
}
#[test]
fn an_upgrade_that_another_just_did_is_left_alone() {
    let (dir, db) = temp_db();
    run_sql(&db, OLD_TABLES);
    // The indexes are there, so that only the upgrade has anything to write.
    run_sql(
        &db,
        "CREATE INDEX idx_scheduled_runs_task_id ON scheduled_task_runs(task_id, started_at DESC);
         CREATE INDEX idx_scheduled_runs_succeeded ON scheduled_task_runs(summary) WHERE status = 'succeeded';",
    );
    let other = Database::open(&dir.path().join("test.db")).unwrap();
    run_sql(&other, "BEGIN IMMEDIATE");
    std::thread::scope(|s| {
        let waiting = s.spawn(|| list_tasks(&db));
        // Long enough for it to find no column and to wait for the lock.
        std::thread::sleep(std::time::Duration::from_millis(500));
        run_sql(&other, "ALTER TABLE scheduled_tasks ADD COLUMN next_due_at TEXT; COMMIT");
        assert!(waiting.join().unwrap().is_ok());
    });
}
