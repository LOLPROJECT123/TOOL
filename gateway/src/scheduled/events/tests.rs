use super::super::{
    create_task, delete_task, list_history, set_status, NotifyChannel, ScheduleKind, ScheduledRunRecord, TaskInput,
    TaskStatus, REMINDER_EVENT, REMINDER_LATE,
};
use super::*;
use crate::api::AppState;
use chrono::{Duration as Span, TimeZone};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn temp_db() -> (TempDir, Database) {
    let dir = TempDir::new().unwrap();
    let db = Database::open(&dir.path().join("test.db")).unwrap();
    (dir, db)
}

fn titled(db: &Database, title: &str, event: Option<&str>) -> String {
    let input = TaskInput {
        title: title.into(),
        prompt: "PROMPT-TEXT".into(),
        schedule_kind: if event.is_some() { ScheduleKind::Event } else { ScheduleKind::Recurring },
        run_at: None,
        interval: event.is_none().then(|| "hourly".into()),
        cron_expr: None,
        event_trigger: event.map(str::to_string),
        notify_channel: NotifyChannel::Inbox,
    };
    create_task(db, input).unwrap().id
}

/// A task waiting for `event`, or with `None` an hourly one.
fn task(db: &Database, event: Option<&str>) -> String {
    titled(db, "TITLE-TEXT", event)
}

fn history(db: &Database, id: &str) -> Vec<ScheduledRunRecord> {
    list_history(db, id).unwrap()
}

/// Times after any task these tests make.
fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2100, 1, 2, 10, 0, 0).unwrap() + Span::minutes(minute)
}

fn write_at(db: &Database, event: Event, when: DateTime<Utc>) -> usize {
    db.with_conn(|c| Ok(record(c, event, when, when, 1)?)).unwrap()
}

fn write_one(db: &Database, event: Event, minute: i64) -> usize {
    write_at(db, event, at(minute))
}

#[test]
fn only_an_active_task_waiting_for_that_event_is_reminded() {
    let (_dir, db) = temp_db();
    let waiting = task(&db, Some("on_approval_resolved"));
    let other = task(&db, Some("on_session_complete"));
    let no_place = task(&db, Some("on_workspace_change"));
    let timed = task(&db, None);
    let paused = task(&db, Some("on_approval_resolved"));
    set_status(&db, &paused, TaskStatus::Paused).unwrap();
    let deleted = task(&db, Some("on_approval_resolved"));
    delete_task(&db, &deleted).unwrap();

    assert_eq!(write_one(&db, Event::ApprovalDecided, 0), 1);
    let rows = history(&db, &waiting);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, RunStatus::Skipped);
    assert_eq!(rows[0].started_at, at(0).to_rfc3339());
    assert_eq!(
        rows[0].summary,
        format!("{REMINDER_EVENT}TITLE-TEXT”: an approval was decided at 2100-01-02 10:00 UTC. Nothing was run.")
    );
    assert!(!rows[0].summary.contains(REMINDER_LATE));
    for id in [&other, &no_place, &timed, &paused] {
        assert!(history(&db, id).is_empty());
    }

    assert_eq!(write_one(&db, Event::ChatReply, 1), 1);
    assert!(history(&db, &other)[0].summary.contains(": a chat reply finished at "));
    assert_eq!(history(&db, &waiting).len(), 1);
}

#[test]
fn a_task_made_or_resumed_after_the_event_is_not_reminded() {
    let (_dir, db) = temp_db();
    let pause = || std::thread::sleep(Duration::from_millis(20));
    let before_it = Utc::now();
    pause();
    let id = task(&db, Some("on_session_complete"));
    pause();
    let while_active = Utc::now();
    pause();
    assert_eq!(write_at(&db, Event::ChatReply, before_it), 0);
    assert_eq!(write_at(&db, Event::ChatReply, while_active), 1);

    set_status(&db, &id, TaskStatus::Paused).unwrap();
    set_status(&db, &id, TaskStatus::Active).unwrap();
    assert_eq!(write_at(&db, Event::ChatReply, while_active), 0);
    pause();
    assert_eq!(write_at(&db, Event::ChatReply, Utc::now()), 1);
}

#[test]
fn a_task_made_while_events_were_gathered_is_not_told_of_those_before_it() {
    let (_dir, db) = temp_db();
    let pause = || std::thread::sleep(Duration::from_millis(20));
    let older = task(&db, Some("on_session_complete"));
    pause();
    let first = Utc::now();
    pause();
    let newer = task(&db, Some("on_session_complete"));
    pause();
    let last = Utc::now();
    let reminded = db.with_conn(|c| Ok(record(c, Event::ChatReply, first, last, 5)?)).unwrap();
    assert_eq!(reminded, 2);

    let rows = history(&db, &older);
    assert!(rows[0].summary.contains(", 5 times since "), "{}", rows[0].summary);
    assert_eq!(rows[0].started_at, first.to_rfc3339());
    // How many of the five came after it is not known: only the last is said.
    let rows = history(&db, &newer);
    assert!(rows[0].summary.contains(": a chat reply finished at "), "{}", rows[0].summary);
    assert_eq!(rows[0].started_at, last.to_rfc3339());
}

#[test]
fn gathered_events_keep_their_first_and_last_time() {
    let (_dir, db) = temp_db();
    let mut pending = Vec::new();
    for minute in [1, 0, 2] {
        gather(&mut pending, Pending::one(&db, Event::ChatReply, at(minute)));
    }
    assert_eq!(pending.len(), 1);
    assert_eq!((pending[0].times, pending[0].first, pending[0].last), (3, at(0), at(2)));
}

#[test]
fn an_earlier_event_written_later_moves_the_first_time_back() {
    let (_dir, db) = temp_db();
    let id = task(&db, Some("on_session_complete"));
    write_one(&db, Event::ChatReply, 5);
    write_one(&db, Event::ChatReply, 2);
    let rows = history(&db, &id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].started_at, at(2).to_rfc3339());
    assert!(rows[0].summary.contains(", 2 times since 2100-01-02 10:02 UTC."), "{}", rows[0].summary);
}

#[test]
fn a_broken_database_does_not_end_the_writing_thread() {
    let (_broken_dir, broken) = temp_db();
    let (_dir, db) = temp_db();
    let id = task(&db, Some("on_session_complete"));
    let holder = broken.clone();
    let panicked = std::thread::spawn(move || {
        let _: anyhow::Result<()> = holder.with_conn(|_| panic!("on purpose"));
    })
    .join();
    assert!(panicked.is_err());
    happened(&broken, Event::ChatReply);
    std::thread::sleep(Duration::from_millis(200));
    happened(&db, Event::ChatReply);
    wait_for(&db, &id, ": a chat reply finished at ");
}

#[test]
fn a_database_without_tasks_is_left_as_it_is() {
    let (_dir, db) = temp_db();
    assert_eq!(write_one(&db, Event::ChatReply, 0), 0);
    let tables: i64 = db
        .with_conn(|c| {
            Ok(c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'scheduled%'", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(tables, 0);
}

fn app_state(dir: &TempDir) -> AppState {
    let mut config = crate::config::GatewayConfig::default();
    config.data_dir = dir.path().to_path_buf();
    config.db_path = dir.path().join("test.db");
    config.auth_token = "events-root-token".into();
    AppState {
        db: Database::open(&config.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&config.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&config.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&config.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&config.db_path, "events-root-token").unwrap(),
        config,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: std::sync::Arc::new(std::sync::RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    }
}

/// The reminder shown in "Needs you" for a task, put away or not.
fn shown(state: &AppState) -> Vec<crate::notices::Notice> {
    let current = crate::notices::current(state, Utc::now()).unwrap();
    current.notices.into_iter().filter(|n| n.key.starts_with("reminder.")).collect()
}

#[test]
fn events_in_a_row_are_one_reminder_until_it_is_put_away() {
    let dir = TempDir::new().unwrap();
    let state = app_state(&dir);
    state.db.with_conn(|c| Ok(crate::notices::migrate(c)?)).unwrap();
    let id = task(&state.db, Some("on_session_complete"));

    write_one(&state.db, Event::ChatReply, 0);
    let first = shown(&state);
    for minute in 1..300 {
        write_one(&state.db, Event::ChatReply, minute);
    }
    let rows = history(&state.db, &id);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].started_at, at(0).to_rfc3339());
    assert_eq!(
        rows[0].summary,
        format!("{REMINDER_EVENT}TITLE-TEXT”: a chat reply finished, 300 times since 2100-01-02 10:00 UTC. Nothing was run.")
    );
    // Putting away what was shown before does not hide what came after it.
    let now = shown(&state);
    assert_eq!((now.len(), now[0].key.as_str()), (1, first[0].key.as_str()));
    assert_ne!(now[0].event, first[0].event);

    crate::notices::put_away(&state.db, &now[0].key, &now[0].event).unwrap();
    write_one(&state.db, Event::ChatReply, 400);
    let rows = history(&state.db, &id);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].started_at, at(400).to_rfc3339());
    assert!(rows[0].summary.contains(": a chat reply finished at "), "{}", rows[0].summary);
    let kept: i64 = state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM scheduled_event_reminders", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(kept, 2);
}

#[test]
fn a_notice_says_which_event_it_was_and_how_often() {
    let dir = TempDir::new().unwrap();
    let state = app_state(&dir);
    // A title is not read as the mark of a late reminder.
    let id = titled(&state.db, REMINDER_LATE, Some("on_approval_resolved"));
    write_one(&state.db, Event::ApprovalDecided, 0);
    write_one(&state.db, Event::ApprovalDecided, 1);
    let notice = serde_json::to_value(&shown(&state)[0]).unwrap();
    assert_eq!(notice["key"], format!("reminder.{id}"));
    assert_eq!(notice["happened"], "on_approval_resolved");
    assert_eq!(notice["times"], 2);
    assert_eq!(notice["due"], at(0).to_rfc3339());
    assert_eq!(notice["late"], false);
}

#[test]
fn a_task_changed_to_another_event_starts_a_new_reminder() {
    let (_dir, db) = temp_db();
    let id = task(&db, Some("on_session_complete"));
    write_one(&db, Event::ChatReply, 0);
    db.with_conn(|c| Ok(c.execute("UPDATE scheduled_tasks SET event_trigger = 'on_approval_resolved'", [])?))
        .unwrap();
    write_one(&db, Event::ApprovalDecided, 1);
    let rows = history(&db, &id);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].summary.contains(": an approval was decided at "), "{}", rows[0].summary);
}

#[test]
fn two_gateways_on_one_database_write_one_reminder() {
    let (dir, db) = temp_db();
    let second = Database::open(&dir.path().join("test.db")).unwrap();
    let id = task(&db, Some("on_approval_resolved"));
    std::thread::scope(|scope| {
        for gateway in [&db, &second] {
            scope.spawn(move || {
                for _ in 0..20 {
                    write_one(gateway, Event::ApprovalDecided, 0);
                }
            });
        }
    });
    let rows = history(&db, &id);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].summary.contains(", 40 times since "), "{}", rows[0].summary);
}

/// The reminder is written on another thread: wait for it.
fn wait_for(db: &Database, id: &str, said: &str) -> String {
    for _ in 0..500 {
        if let Some(row) = history(db, id).first().filter(|r| r.summary.contains(said)) {
            return row.summary.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no reminder saying {said}: {:?}", history(db, id));
}

#[test]
fn a_locked_database_is_not_waited_for_and_the_events_are_gathered() {
    let (dir, db) = temp_db();
    let id = task(&db, Some("on_session_complete"));
    let other = Connection::open(dir.path().join("test.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    for _ in 0..100 {
        happened(&db, Event::ChatReply);
    }
    std::thread::sleep(Duration::from_millis(300));
    // The connection is free for others, with its usual wait.
    let wait: i64 = db.with_conn(|c| Ok(c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?)).unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert_eq!(wait, 5000);
    assert!(history(&db, &id).is_empty());
    other.execute_batch("ROLLBACK").unwrap();
    wait_for(&db, &id, ", 100 times since ");
    assert_eq!(history(&db, &id).len(), 1);
}

fn session(db: &Database) -> String {
    db.create_session("s", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap().id
}

fn status_of(db: &Database, code: &str) -> String {
    db.with_conn(|c| Ok(c.query_row("SELECT status FROM approvals WHERE code = ?1", params![code], |r| r.get(0))?))
        .unwrap()
}

#[test]
fn a_decided_approval_reminds_and_a_wrong_or_expired_code_does_not() {
    let (_dir, db) = temp_db();
    let id = task(&db, Some("on_approval_resolved"));
    let session = session(&db);
    let expires = (Utc::now() + Span::hours(1)).to_rfc3339();
    let expired = (Utc::now() - Span::hours(1)).to_rfc3339();
    db.create_approval(&session, "SUMMARY-TEXT", "high", "AAAA1111", &expires).unwrap();
    db.create_bound_approval(&session, "SUMMARY-TEXT", Some("hash"), "high", "BBBB2222", &expires).unwrap();
    db.create_approval(&session, "SUMMARY-TEXT", "high", "DDDD4444", &expired).unwrap();

    db.decide_approval("WRONG000", "approved", "owner", None).unwrap();
    db.decide_approval("DDDD4444", "approved", "owner", None).unwrap();
    assert_eq!(status_of(&db, "DDDD4444"), "expired");

    // The first reminder counts one decision: the two above were none.
    db.decide_approval("AAAA1111", "denied", "owner", None).unwrap();
    let said = wait_for(&db, &id, ": an approval was decided at ");
    assert!(!said.contains("SUMMARY-TEXT"), "{said}");
    db.redeem_bound_approval("BBBB2222", "owner", &session, "hash").unwrap();
    wait_for(&db, &id, ", 2 times since ");
    // And nothing more comes.
    std::thread::sleep(Duration::from_millis(200));
    wait_for(&db, &id, ", 2 times since ");
}

#[test]
fn a_decided_openspec_change_reminds() {
    use crate::workspace_collab::openspec::{create_change, decide_change, CreateReq, DecideReq};
    let dir = TempDir::new().unwrap();
    let workspace = TempDir::new().unwrap();
    let state = app_state(&dir);
    let id = task(&state.db, Some("on_approval_resolved"));
    let change = CreateReq {
        session_id: session(&state.db),
        change_id: "remind-me".into(),
        title: "A change".into(),
        proposal_md: "PROPOSAL-TEXT".into(),
        tasks: vec![],
    };
    create_change(&state.db, workspace.path(), "owner", "owner", &change).unwrap();
    assert!(history(&state.db, &id).is_empty());
    let decision = DecideReq { decision: "denied".into(), content_sha256: None };
    decide_change(&state.db, workspace.path(), "owner", "remind-me", &decision).unwrap();
    let said = wait_for(&state.db, &id, ": an approval was decided at ");
    assert!(!said.contains("PROPOSAL-TEXT"), "{said}");
}

#[test]
fn a_reminder_that_cannot_be_written_does_not_undo_the_decision() {
    let (_dir, db) = temp_db();
    let id = task(&db, Some("on_approval_resolved"));
    db.with_conn(|c| {
        Ok(c.execute_batch(
            "CREATE TRIGGER stuck BEFORE INSERT ON scheduled_task_runs BEGIN SELECT RAISE(ABORT, 'no'); END",
        )?)
    })
    .unwrap();
    let session = session(&db);
    let expires = (Utc::now() + Span::hours(1)).to_rfc3339();
    db.create_approval(&session, "SUMMARY-TEXT", "high", "CCCC3333", &expires).unwrap();
    let outcome = db.decide_approval("CCCC3333", "approved", "owner", None).unwrap();
    assert!(matches!(outcome, ApprovalOutcome::Decided(_)));
    // Done with it, not to be tried again.
    assert!(write(&db, Event::ApprovalDecided, at(0), at(0), 1));
    assert!(history(&db, &id).is_empty());
    assert_eq!(status_of(&db, "CCCC3333"), "approved");
}

/// How the stand-in for the local model ends a reply.
#[derive(Clone, Copy)]
enum Model {
    /// A whole reply with this reason for ending.
    Ends(&'static str),
    Fails,
    /// One piece of text, then nothing more.
    Hangs,
}

async fn model(kind: Model) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
            tokio::spawn(async move {
                // The whole request, to see whether a stream is asked for.
                let mut request = Vec::new();
                let mut part = [0u8; 4096];
                loop {
                    let n = sock.read(&mut part).await.unwrap_or(0);
                    request.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&request);
                    let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let length = head.to_ascii_lowercase().lines().find_map(|l| {
                            l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())
                        });
                        body.len() >= length.unwrap_or(0)
                    });
                    if n == 0 || whole {
                        break;
                    }
                }
                let stream = String::from_utf8_lossy(&request).contains("\"stream\":true");
                let reply = match kind {
                    Model::Fails => "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                    Model::Hangs => concat!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Part\"}}]}\n\n"
                    )
                    .to_string(),
                    Model::Ends(reason) => {
                        let (content_type, body) = if stream {
                            let end = format!("data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"{reason}\"}}]}}\n\n");
                            let piece = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
                            ("text/event-stream", format!("{piece}{end}data: [DONE]\n\n"))
                        } else {
                            let one = format!(
                                r#"{{"choices":[{{"message":{{"content":"hi"}},"finish_reason":"{reason}"}}],"message":{{"content":"hi"}},"done":true,"done_reason":"{reason}"}}"#
                            );
                            ("application/json", one)
                        };
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                };
                let _ = sock.write_all(reply.as_bytes()).await;
                if matches!(kind, Model::Hangs) {
                    std::future::pending::<()>().await;
                }
            });
        }
    });
    base
}

async fn send(app: &axum::Router, method: &str, uri: String, body: Option<serde_json::Value>) -> (bool, String) {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", "Bearer events-root-token")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let ok = response.status().is_success();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (ok, String::from_utf8_lossy(&bytes).into_owned())
}

/// A message to a new chat, answered by `model`.
async fn say(app: &axum::Router, db: &Database, route: &str, model: &str) -> (bool, String) {
    let chat = db.create_session("s", "local_only", "llama3", "ollama", "Auto", "Simple", "native").unwrap().id;
    let body = serde_json::json!({
        "text": "hello", "provider": "ollama", "model_id": "llama3",
        "endpoint": model, "privacy_class": "local_only"
    });
    send(app, "POST", format!("/api/sessions/{chat}/{route}"), Some(body)).await
}

#[tokio::test]
async fn a_finished_chat_reply_reminds_and_a_failed_or_stopped_one_does_not() {
    let dir = TempDir::new().unwrap();
    let state = app_state(&dir);
    let db = state.db.clone();
    let id = task(&db, Some("on_session_complete"));
    let app = crate::api::build_router(state);
    let (whole, cut) = (model(Model::Ends("stop")).await, model(Model::Ends("length")).await);
    let (fails, hangs) = (model(Model::Fails).await, model(Model::Hangs).await);

    for route in ["messages", "messages/stream"] {
        say(&app, &db, route, &fails).await;
    }
    // Stopped while the text is arriving.
    let chat = db.create_session("s", "local_only", "llama3", "ollama", "Auto", "Simple", "native").unwrap().id;
    let body = serde_json::json!({
        "text": "hello", "provider": "ollama", "model_id": "llama3",
        "endpoint": hangs, "privacy_class": "local_only"
    });
    let reading = tokio::spawn({
        let (app, uri) = (app.clone(), format!("/api/sessions/{chat}/messages/stream"));
        async move { send(&app, "POST", uri, Some(body)).await }
    });
    let shown = async {
        while !send(&app, "GET", format!("/api/sessions/{chat}/run"), None).await.1.contains("Part") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), shown).await.expect("the text is shown");
    let (_, stopped) = send(&app, "POST", format!("/api/sessions/{chat}/cancel"), Some(serde_json::json!({}))).await;
    assert!(stopped.contains("\"cancelled\":true"), "{stopped}");
    reading.await.unwrap();

    // One that reached its length limit is finished. It is the first counted.
    let (ok, said) = say(&app, &db, "messages", &cut).await;
    assert!(ok && said.contains("\"cut_off\":true"), "{said}");
    wait_for(&db, &id, ": a chat reply finished at ");
    for (route, model, count) in [("messages/stream", &whole, 2), ("messages/stream", &cut, 3), ("messages", &whole, 4)] {
        assert!(say(&app, &db, route, model).await.0, "{route}");
        wait_for(&db, &id, &format!(", {count} times since "));
    }

    // A reply that could not be saved is none.
    db.with_conn(|c| {
        Ok(c.execute_batch(
            "CREATE TRIGGER unsaved BEFORE INSERT ON events WHEN NEW.actor_kind = 'assistant'
             BEGIN SELECT RAISE(ABORT, 'no'); END",
        )?)
    })
    .unwrap();
    for route in ["messages", "messages/stream"] {
        say(&app, &db, route, &whole).await;
    }
    std::thread::sleep(Duration::from_millis(200));
    wait_for(&db, &id, ", 4 times since ");
    db.with_conn(|c| Ok(c.execute_batch("DROP TRIGGER unsaved")?)).unwrap();

    // Saved, though what it used could not be counted: answered as saved.
    db.with_conn(|c| {
        Ok(c.execute_batch("CREATE TRIGGER stuck BEFORE INSERT ON usage_ledger BEGIN SELECT RAISE(ABORT, 'no'); END")?)
    })
    .unwrap();
    let (ok, said) = say(&app, &db, "messages", &whole).await;
    assert!(ok && said.contains("\"actor_kind\":\"assistant\""), "{said}");
    wait_for(&db, &id, ", 5 times since ");
}
