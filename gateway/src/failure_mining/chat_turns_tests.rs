//! Chat turns in the failure list. Most rows here are written directly, so
//! each case is exact; one test goes through the chat route and the real
//! recorder.

use super::cases;
use super::chat_turns::{self, NOT_SAVED, OLDER_GONE, RECORDS_OFF};
use super::finder::{self, Limits, Report};
use crate::api::AppState;
use crate::db::Database;
use crate::providers::SecretVault;
use crate::trace_log::store::{Recorder, MAX_SPANS};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

fn db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("harness.db")).unwrap();
    (dir, db)
}

fn now_ns() -> i64 {
    chrono::Utc::now().timestamp_nanos_opt().unwrap()
}

/// Write one turn span. `n` gives it an id of the recorder's shape.
fn turn(db: &Database, n: u64, status: &str, error_class: Option<&str>) {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO trace_spans (span_id, trace_id, session_id, run_id, kind, status, start_ns, error_class,
                                      model_asked, harness_version)
             VALUES (?1, 't', 's', 'r', 'turn', ?2, ?3, ?4, 'qwen3', 'v')",
            params![format!("{n:016x}"), status, now_ns(), error_class],
        )?;
        Ok(())
    })
    .unwrap();
}

fn report(db: &Database) -> Report {
    finder::scan(db, Limits::default()).unwrap()
}

fn counts(list: &[finder::Count]) -> Vec<(&str, usize)> {
    list.iter().map(|c| (c.type_id, c.count)).collect()
}

#[test]
fn each_status_lands_in_its_group() {
    let (_dir, db) = db();
    turn(&db, 1, "failed", Some("call_failed"));
    turn(&db, 2, "failed", Some("engine_unreachable"));
    turn(&db, 3, "declined", Some("provider_declined"));
    turn(&db, 4, "refused", Some("spend_refused"));
    turn(&db, 5, "refused", Some("refused_before_sending"));
    turn(&db, 6, "cancelled", Some("cancelled"));
    turn(&db, 7, "interrupted", Some("interrupted"));
    turn(&db, 8, "ok", None);
    turn(&db, 9, "running", None);
    let r = report(&db);
    assert_eq!(counts(&r.failures), [("chat_reply_failed", 2)]);
    assert_eq!(counts(&r.refusals), [("chat_reply_declined", 1), ("chat_spend_refused", 1)]);
    assert_eq!(counts(&r.unclear), [("chat_not_sent", 1)]);
    assert!(!r.incomplete, "{:?}", r.incomplete_reasons);
    let failed = r.findings.iter().find(|f| f.row_id == format!("{:016x}", 2)).unwrap();
    assert_eq!((failed.table, failed.detail.as_str()), ("trace_spans", "error_class=engine_unreachable model=qwen3"));
    assert!(chrono::DateTime::parse_from_rfc3339(&failed.at).is_ok(), "{}", failed.at);
}

#[test]
fn only_chat_turns_are_listed() {
    let (_dir, db) = db();
    // No origin: a row from before it was kept, so a chat's.
    turn(&db, 1, "failed", Some("call_failed"));
    turn(&db, 2, "failed", Some("call_failed"));
    db.with_conn(|c| Ok(c.execute("UPDATE trace_spans SET origin = 'chat' WHERE span_id = ?1", [format!("{:016x}", 2)])?))
        .unwrap();
    let others = ["bot", "side_question", "improve_prompt", "decision", "team", "cascade", "v1", "compaction", "x"];
    for (n, origin) in (3u64..).zip(others) {
        turn(&db, n, "failed", Some("call_failed"));
        db.with_conn(|c| {
            Ok(c.execute("UPDATE trace_spans SET origin = ?2 WHERE span_id = ?1", params![format!("{n:016x}"), origin])?)
        })
        .unwrap();
    }
    let r = report(&db);
    assert_eq!(counts(&r.failures), [("chat_reply_failed", 2)], "{:?}", r.findings);
    assert!(r.refusals.is_empty() && r.unclear.is_empty(), "{:?}", r.findings);
}

#[test]
fn an_unknown_status_is_not_classified() {
    let (_dir, db) = db();
    turn(&db, 1, "exploded", None);
    turn(&db, 2, "Failed", None);
    let r = report(&db);
    assert!(r.failures.is_empty() && r.refusals.is_empty(), "{:?}", r.findings);
    assert_eq!(counts(&r.unclear), [("chat_not_classified", 2)]);
}

#[test]
fn a_turn_that_lost_its_end_makes_the_counts_incomplete() {
    let (_dir, db) = db();
    turn(&db, 1, "running", None);
    assert!(!report(&db).incomplete);
    db.with_conn(|c| Ok(c.execute("UPDATE trace_spans SET start_ns = start_ns - 3600000000000", [])?)).unwrap();
    let r = report(&db);
    assert!(r.failures.is_empty() && r.unclear.is_empty());
    assert!(r.incomplete_reasons.iter().any(|x| x.contains("no recorded end")), "{:?}", r.incomplete_reasons);
}

#[tokio::test]
async fn records_switched_off_make_the_report_incomplete() {
    let (_dir, app, db) = gateway();
    let set = |on: bool| send(&app, "PUT", "/api/trace/enabled".into(), json!({ "enabled": on }));
    assert!(!report(&db).incomplete);
    // Only ever set on.
    assert_eq!(set(true).await, StatusCode::OK);
    assert!(!report(&db).incomplete, "{:?}", report(&db).incomplete_reasons);
    assert_eq!(set(false).await, StatusCode::OK);
    let r = report(&db);
    assert!(r.incomplete);
    assert_eq!(r.incomplete_reasons, [RECORDS_OFF]);
    // No count of 0 is given for chat replies.
    assert!(r.failures.is_empty());
    // On again: the time it was off is still missing.
    assert_eq!(set(true).await, StatusCode::OK);
    assert_eq!(report(&db).incomplete_reasons, [RECORDS_OFF]);
}

#[test]
fn an_unreadable_audit_log_counts_as_records_possibly_off() {
    let (_dir, db) = db();
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE audit_log")?)).unwrap();
    let (_, reasons) = chat_turns::read(&db, Limits::default(), 0);
    assert_eq!(reasons, [RECORDS_OFF]);
}

#[test]
fn an_entry_without_a_time_is_listed_after_the_dated_ones() {
    let (_dir, db) = db();
    turn(&db, 1, "failed", Some("call_failed"));
    turn(&db, 2, "failed", Some("call_failed"));
    db.with_conn(|c| {
        Ok(c.execute("UPDATE trace_spans SET start_ns = 'none' WHERE span_id = '0000000000000002'", [])?)
    })
    .unwrap();
    let r = report(&db);
    let at: Vec<&str> = r.findings.iter().map(|f| f.row_id.as_str()).collect();
    assert_eq!(at, ["0000000000000001", "0000000000000002"]);
}

#[test]
fn one_row_with_bad_text_does_not_hide_the_others() {
    let (_dir, db) = db();
    turn(&db, 1, "failed", Some("call_failed"));
    turn(&db, 2, "failed", Some("call_failed"));
    db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE trace_spans SET status = CAST(x'ff' AS TEXT), model_asked = CAST(x'ff' AS TEXT)
             WHERE span_id = '0000000000000002'",
            [],
        )?)
    })
    .unwrap();
    let r = report(&db);
    assert_eq!(counts(&r.failures), [("chat_reply_failed", 1)], "{:?}", r.incomplete_reasons);
    assert_eq!(counts(&r.unclear), [("chat_not_classified", 1)]);
}

#[test]
fn a_full_table_or_lost_records_are_said() {
    let (_dir, db) = db();
    let fill = |from: i64, to: i64| {
        db.with_conn(|c| {
            c.execute(
                "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
                 INSERT INTO trace_spans (span_id, trace_id, session_id, run_id, kind, status, start_ns, harness_version)
                 SELECT printf('%016x', i), 't', 's', 'r', 'turn', 'ok', 0, 'v' FROM n",
                params![from, to],
            )?;
            Ok(())
        })
        .unwrap();
    };
    fill(1, MAX_SPANS - 1);
    assert!(!report(&db).incomplete);
    let lost = finder::scan_with_drops(&db, Limits::default(), 1).unwrap();
    assert_eq!(lost.incomplete_reasons, [NOT_SAVED]);
    fill(MAX_SPANS, MAX_SPANS);
    assert_eq!(report(&db).incomplete_reasons, [OLDER_GONE]);
}

#[test]
fn the_row_limit_keeps_the_newest_turns_and_says_so() {
    let (_dir, db) = db();
    for n in 1..=5 {
        turn(&db, n, "failed", Some("call_failed"));
    }
    let all = finder::scan(&db, Limits { rows: 5, ..Limits::default() }).unwrap();
    assert_eq!((counts(&all.failures), all.incomplete), (vec![("chat_reply_failed", 5)], false));
    let some = finder::scan(&db, Limits { rows: 3, ..Limits::default() }).unwrap();
    assert_eq!(counts(&some.failures), [("chat_reply_failed", 3)]);
    assert!(some.incomplete_reasons.iter().any(|x| x.contains("newest 3 chat turns")), "{:?}", some.incomplete_reasons);
    let mut ids: Vec<&str> = some.findings.iter().map(|f| f.row_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["0000000000000003", "0000000000000004", "0000000000000005"]);
}

/// Error text in every column, and a chat title, must not come out.
#[test]
fn only_the_reason_word_model_and_time_are_shown() {
    let (_dir, db) = db();
    let chat = db.create_session("LEAK title", "local_only", "m", "llamacpp", "Auto", "Simple", "native").unwrap().id;
    db.with_conn(|c| {
        // A 16-character id that is not one the recorder writes, then a status
        // column that holds text too.
        for (span_id, status) in [("LEAK MARK 000001", "failed"), ("LEAK MARK 000002", "LEAK MARK")] {
            c.execute(
                "INSERT INTO trace_spans (span_id, trace_id, parent_id, session_id, run_id, kind, status, start_ns,
                    duration_ns, provider, model_asked, model_served, input_tokens, output_tokens, cached_tokens,
                    ttft_ms, ttft_source, error_class, retry_count, harness_version, privacy_class, left_computer,
                    decline_category)
                 VALUES (?1, ?3, ?3, ?4, ?3, 'turn', ?2, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3, ?3,
                    ?3, ?3)",
                params![span_id, status, "LEAK MARK", chat],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let r = report(&db);
    assert_eq!(counts(&r.failures), [("chat_reply_failed", 1)]);
    assert_eq!(counts(&r.unclear), [("chat_not_classified", 1)]);
    let text = serde_json::to_string(&r).unwrap();
    assert!(!text.contains("LEAK") && !text.contains(&chat), "{text}");
    assert_eq!(r.findings[0].detail, "error_class=not recognized model=not recorded");
    // Nor in a saved case.
    let f = &r.findings[0];
    let d = cases::draft(&db, f.table, &f.row_id, f.type_id).unwrap().unwrap();
    cases::save(&db, f.table, &f.row_id, f.type_id, &d.digest()).unwrap();
    let saved = serde_json::to_string(&cases::list(&db).unwrap()).unwrap();
    assert!(!saved.contains("LEAK") && !saved.contains(&chat), "{saved}");
}

#[test]
fn a_missing_table_is_said_and_the_rest_still_works() {
    let (_dir, db) = db();
    db.record_audit("s", "owner", "file_read", "f", "ReadOnly", None, None, "error", "r").unwrap();
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE trace_spans")?)).unwrap();
    let r = report(&db);
    assert_eq!(counts(&r.failures), [("tool_error", 1)]);
    assert_eq!(r.incomplete_reasons, ["Failed chat replies are not included: the table is missing."]);
}

/// The view has rows only while writing is turned off, so records read any
/// other way are not found.
#[test]
fn the_records_are_read_under_the_read_only_hold() {
    let (_dir, db) = db();
    turn(&db, 1, "failed", Some("call_failed"));
    db.with_conn(|c| {
        c.execute_batch(
            "CREATE TEMP VIEW trace_spans AS SELECT rowid AS rowid, * FROM main.trace_spans
             WHERE (SELECT query_only FROM pragma_query_only) = 1",
        )?;
        let seen: i64 = c.query_row("SELECT COUNT(*) FROM trace_spans", [], |r| r.get(0))?;
        assert_eq!(seen, 0);
        Ok(())
    })
    .unwrap();
    assert_eq!(counts(&report(&db).failures), [("chat_reply_failed", 1)]);
}

// ---------------------------------------------------------------------------
// Through the chat route
// ---------------------------------------------------------------------------

const ROOT: &str = "rootCHATtoken0123456789abcdef0123456789ab";

/// A loopback model server that always answers with `status` and `reply`.
async fn model_server(status: u16, reply: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&buf[..split]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        break;
                    }
                }
                let out = if status == 200 {
                    json!({ "choices": [ { "message": { "role": "assistant", "content": reply } } ],
                            "usage": { "prompt_tokens": 10, "completion_tokens": 1 } })
                } else {
                    json!({ "error": { "message": reply } })
                }
                .to_string();
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    url
}

/// The whole gateway on a new database.
fn gateway() -> (tempfile::TempDir, Router, Database) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default())),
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
    let db = state.db.clone();
    (dir, crate::api::build_router(state), db)
}

/// One request as the owner.
async fn send(app: &Router, method: &str, uri: String, body: Value) -> StatusCode {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

/// A blank reply is a saved message and a turn that ended well, so it is
/// counted once. A failed reply has no saved message and comes from the turn.
#[tokio::test]
async fn a_blank_reply_and_a_failed_reply_are_each_counted_once() {
    let (_dir, app, db) = gateway();
    let chat = db.create_session("s", "local_only", "m", "llamacpp", "Auto", "Simple", "native").unwrap().id;

    for (status, reply) in [(200, "   "), (500, "LEAK MARK")] {
        let url = model_server(status, reply).await;
        let body = json!({ "text": "hello", "endpoint": url });
        let got = send(&app, "POST", format!("/api/sessions/{chat}/messages"), body).await;
        assert_eq!(got == StatusCode::OK, status == 200, "{got}");
    }
    Recorder::global().flush();

    let r = report(&db);
    assert_eq!(counts(&r.failures), [("empty_reply", 1), ("chat_reply_failed", 1)], "{:?}", r.findings);
    assert!(r.refusals.is_empty() && r.unclear.is_empty());
    let failed = r.findings.iter().find(|f| f.type_id == "chat_reply_failed").unwrap();
    assert_eq!(failed.detail, "error_class=call_failed model=m");
    let shown: Value = serde_json::to_value(&r).unwrap();
    assert!(!shown.to_string().contains("LEAK"), "{shown}");
}
