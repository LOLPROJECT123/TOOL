//! A bot's monthly limit, at the gate and through the real router. Loopback
//! only: the "provider" is a local mock that counts requests.

use super::month_cap::{bot_principal, month_spent_conn, MonthCap, MonthSpend};
use super::{prices, reserve_ask, Ask, Permit, Run, RunLimits, SpendError};
use crate::api::AppState;
use crate::db::Database;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Datelike, TimeZone, Utc};
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

fn db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spend.db");
    let db = Database::open(&path).unwrap();
    // The member table is the workspace's; the gate reads it.
    crate::workspace_collab::CollabStore::open(&path).unwrap();
    // 1000 output tokens of "m-month" cost exactly $0.25.
    price(&db, "m-month", 0.0, 250.0);
    (dir, db)
}

fn price(db: &Database, model: &str, input: f64, output: f64) {
    prices::upsert(
        db,
        prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: input,
            output_per_m: output,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
}

/// Make `handle` a member with this limit, stored as SQLite takes the text.
fn limit(db: &Database, handle: &str, stored: &str) {
    db.with_conn(|c| {
        c.execute("DELETE FROM workspace_members WHERE handle = ?1", params![handle])?;
        c.execute(
            "INSERT INTO workspace_members (id, handle, display_name, kind, role, monthly_budget_usd, spent_this_month_usd, can_use_shared_keys, can_use_local_gpu, created_at)
             VALUES (?1, ?1, ?1, 'agent', 'agent', ?2, 0, 1, 1, 'now')",
            params![handle, stored],
        )?;
        Ok(())
    })
    .unwrap();
}

fn row(db: &Database, principal: &str, reserved: f64, actual: Option<f64>, status: &str, at: &str) {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, created_at)
             VALUES (?1, 'earlier', ?2, 'openai', 'x', 1, ?3, ?4, ?5, ?6)",
            params![uuid::Uuid::new_v4().to_string(), principal, reserved, actual, status, at],
        )?;
        Ok(())
    })
    .unwrap();
}

fn settled(db: &Database, principal: &str, usd: f64) {
    row(db, principal, usd, Some(usd), "settled", &Utc::now().to_rfc3339());
}

fn rows(db: &Database) -> i64 {
    db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM spend_ledger", [], |r| r.get(0))?)).unwrap()
}

/// A run of the bot `helper`, as a bot's turn makes it.
fn run_of(bot_id: &str) -> Run {
    let limits = RunLimits { max_usd: 1000.0, max_steps: 8 };
    Run::start(&bot_principal(bot_id), limits).with_month_cap(MonthCap::new(bot_id, "Helper"))
}

fn reserve_run(db: &Database, run: &Run, provider: &str, model: &str) -> Result<Permit, SpendError> {
    let ask = Ask { provider, model, endpoint: None, est_input_tokens: 0, max_output_tokens: 1000 };
    reserve_ask(db, run, &ask, |_| Ok(1000.0))
}

/// One paid $0.25 call of the bot `helper`.
fn take(db: &Database) -> Result<Permit, SpendError> {
    reserve_run(db, &run_of("helper"), "openai", "m-month")
}

#[test]
fn under_and_exactly_at_the_limit_pass_and_over_it_reserves_nothing() {
    let (_d, db) = db();
    limit(&db, "helper", "0.5");
    let under = take(&db).expect("under the limit");
    let exact = take(&db).expect("exactly at the limit");
    let before = rows(&db);
    let over = take(&db).unwrap_err();
    assert_eq!((over.code(), over.status()), ("month_cap", StatusCode::PAYMENT_REQUIRED));
    assert_eq!(rows(&db), before, "a refused call leaves no reservation");
    drop((under, exact));
}

/// The refusal of one call that could cost $0.10.
fn refused(stored: &str, used: f64) -> String {
    let (_d, db) = db();
    price(&db, "m-words", 0.0, 100.0);
    limit(&db, "helper", stored);
    settled(&db, "bot:helper", used);
    reserve_run(&db, &run_of("helper"), "openai", "m-words").unwrap_err().to_string()
}

#[test]
fn the_refusal_says_next_month_when_a_new_month_would_make_room() {
    assert_eq!(
        refused("5", 4.97),
        "Helper has reached its monthly limit of $5.00 (used $4.97, this message could cost up to $0.10). It can answer again next month. You can raise the limit in Team Channels."
    );
}

#[test]
fn a_message_larger_than_the_whole_limit_is_not_promised_next_month() {
    assert_eq!(
        refused("0.05", 0.0),
        "Helper has reached its monthly limit of $0.05 (used $0.00, this message could cost up to $0.10). You can raise the limit in Team Channels."
    );
}

#[test]
fn a_limit_of_zero_is_said_as_no_paid_calls() {
    assert_eq!(
        refused("0", 0.0),
        "Helper has a monthly limit of $0, so it makes no paid calls. You can raise the limit in Team Channels."
    );
}

#[test]
fn a_limit_lowered_after_the_turn_began_still_counts() {
    let (_d, db) = db();
    limit(&db, "helper", "5");
    let run = run_of("helper");
    limit(&db, "helper", "0.1");
    assert_eq!(reserve_run(&db, &run, "openai", "m-month").unwrap_err().code(), "month_cap");
}

#[test]
fn a_limit_being_lowered_as_the_call_is_reserved_still_counts() {
    let (dir, db) = db();
    limit(&db, "helper", "5");
    let other = rusqlite::Connection::open(dir.path().join("spend.db")).unwrap();
    // The write lock is held with the new limit not yet visible to others.
    other
        .execute_batch("BEGIN IMMEDIATE; UPDATE workspace_members SET monthly_budget_usd = 0.1 WHERE handle = 'helper';")
        .unwrap();
    let waiting = {
        let db = db.clone();
        std::thread::spawn(move || take(&db))
    };
    // The reservation waits for the lock (up to 5 s).
    std::thread::sleep(Duration::from_millis(200));
    other.execute_batch("COMMIT").unwrap();
    assert_eq!(waiting.join().unwrap().unwrap_err().code(), "month_cap");
}

#[test]
fn reserved_and_unconfirmed_amounts_count() {
    let (_d, db) = db();
    let now = Utc::now().to_rfc3339();
    row(&db, "bot:helper", 0.5, None, "reserved", &now);
    row(&db, "bot:helper", 0.25, None, "unconfirmed", &now);
    // Settled below what was reserved: the settled cost is what counts.
    row(&db, "bot:helper", 1.0, Some(0.125), "settled", &now);
    let spent = db.with_conn(|c| month_spent_conn(c, "bot:helper", Utc::now())).unwrap();
    assert_eq!(spent, MonthSpend { used_usd: 0.875, unconfirmed_usd: 0.75 });
    limit(&db, "helper", "1");
    assert_eq!(take(&db).unwrap_err().code(), "month_cap");
    limit(&db, "helper", "1.125");
    drop(take(&db).expect("0.875 + 0.25 is the limit"));
}

#[test]
fn a_cost_settled_above_what_was_reserved_counts_in_full() {
    let (_d, db) = db();
    row(&db, "bot:helper", 0.5, Some(1.0), "settled", &Utc::now().to_rfc3339());
    let spent = db.with_conn(|c| month_spent_conn(c, "bot:helper", Utc::now())).unwrap();
    assert_eq!(spent, MonthSpend { used_usd: 1.0, unconfirmed_usd: 0.0 });
}

#[test]
fn a_row_of_a_free_call_is_not_counted() {
    let (_d, db) = db();
    settled(&db, "bot:helper", 1.0);
    db.with_conn(|c| Ok(c.execute("UPDATE spend_ledger SET paid = 0", [])?)).unwrap();
    let spent = db.with_conn(|c| month_spent_conn(c, "bot:helper", Utc::now())).unwrap();
    assert_eq!(spent.used_usd, 0.0);
}

#[test]
fn only_rows_of_the_current_utc_month_count() {
    let (_d, db) = db();
    for (at, usd) in [
        ("2026-11-30T23:59:59.999999999+00:00", 1.0),
        ("2026-12-01T00:00:00+00:00", 2.0),
        ("2026-12-31T23:59:59.999999999+00:00", 4.0),
        ("2027-01-01T00:00:00+00:00", 8.0),
    ] {
        row(&db, "bot:helper", usd, Some(usd), "settled", at);
    }
    let used = |y, m, d| {
        let at = Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap();
        db.with_conn(|c| month_spent_conn(c, "bot:helper", at)).unwrap().used_usd
    };
    assert_eq!((used(2026, 11, 30), used(2026, 12, 15), used(2027, 1, 1), used(2027, 2, 1)), (1.0, 6.0, 8.0, 0.0));
}

#[test]
fn last_months_spend_does_not_block_this_month() {
    let (_d, db) = db();
    limit(&db, "helper", "0.25");
    let now = Utc::now();
    let first = Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0).unwrap();
    row(&db, "bot:helper", 100.0, Some(100.0), "settled", &(first - chrono::Duration::seconds(1)).to_rfc3339());
    drop(take(&db).expect("a new month starts at 0"));
    row(&db, "bot:helper", 0.25, Some(0.25), "settled", &first.to_rfc3339());
    assert_eq!(take(&db).unwrap_err().code(), "month_cap");
}

#[test]
fn another_bots_and_the_owners_spend_do_not_count() {
    let (_d, db) = db();
    limit(&db, "helper", "0.25");
    for principal in ["bot:other", "bot:helper-2", "owner", "gateway"] {
        settled(&db, principal, 100.0);
    }
    drop(take(&db).expect("none of that is this bot's"));
}

#[test]
fn a_free_call_is_never_refused_by_the_limit() {
    let (_d, db) = db();
    settled(&db, "bot:helper", 100.0);
    let free = || reserve_run(&db, &run_of("helper"), "ollama", "q");
    for stored in ["0", "1", "lots", "9e999"] {
        limit(&db, "helper", stored);
        drop(free().expect("a local model costs nothing"));
    }
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE workspace_members")?)).unwrap();
    drop(free().expect("a local model costs nothing"));
}

#[test]
fn a_limit_of_zero_allows_no_paid_call() {
    let (_d, db) = db();
    price(&db, "m-zero", 0.0, 0.0);
    limit(&db, "helper", "0");
    assert_eq!(take(&db).unwrap_err().code(), "month_cap");
    let priced_at_nothing = reserve_run(&db, &run_of("helper"), "openai", "m-zero");
    assert_eq!(priced_at_nothing.unwrap_err().code(), "month_cap");
}

#[test]
fn without_a_member_there_is_no_monthly_limit() {
    let (_d, db) = db();
    settled(&db, "bot:helper", 100.0);
    drop(take(&db).expect("no member, no monthly limit"));
}

#[test]
fn a_limit_table_or_ledger_that_cannot_be_read_refuses() {
    let (_d, db) = db();
    let unreadable = |db: &Database| {
        let refused = take(db).unwrap_err();
        assert_eq!((refused.code(), refused.status()), ("month_limit_unreadable", StatusCode::SERVICE_UNAVAILABLE));
    };
    for stored in ["lots", "9e999"] {
        limit(&db, "helper", stored);
        unreadable(&db);
    }
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE workspace_members")?)).unwrap();
    unreadable(&db);
    assert_eq!(rows(&db), 0);
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE spend_ledger")?)).unwrap();
    assert_eq!(take(&db).unwrap_err().code(), "ledger_unavailable");
}

#[test]
fn calls_at_the_same_time_never_pass_the_limit_together() {
    let (dir, db) = db();
    // Two handles, two connections: only the transaction keeps them apart.
    let handles = [db, Database::open(&dir.path().join("spend.db")).unwrap()];
    for round in 0..50 {
        let id = format!("par-{round}");
        limit(&handles[0], &id, "0.25");
        let start = Arc::new(std::sync::Barrier::new(8));
        let calls: Vec<_> = (0..8)
            .map(|i| {
                let (db, start, id) = (handles[i % 2].clone(), start.clone(), id.clone());
                std::thread::spawn(move || {
                    start.wait();
                    reserve_run(&db, &run_of(&id), "openai", "m-month")
                })
            })
            .collect();
        let results: Vec<_> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "round {round}");
        for refused in results.iter().filter_map(|r| r.as_ref().err()) {
            assert_eq!(refused.code(), "month_cap", "round {round}: {refused}");
        }
    }
}

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    app: Router,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = crate::providers::SecretVault::with_backend(Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    // A key is present, so only the spend gate can stop the call.
    vault.set_key("openai", "sk-test-not-real".into());
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault,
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
    Env { _dir: dir, app: crate::api::build_router(state.clone()), state }
}

async fn send(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty))
        .unwrap();
    let res = app.clone().oneshot(request).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn call(e: &Env, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    send(&e.app, method, uri, ROOT, body).await
}

/// A loopback mock that counts whole requests and answers each, or (with
/// `answers` false) holds them open.
async fn mock(model: &str, answers: bool) -> Arc<AtomicUsize> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    crate::providers::set_test_base_url(model, Some(format!("http://{}/v1", listener.local_addr().unwrap())));
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let hits = counted.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(split) = text.find("\r\n\r\n") {
                        let len = text[..split]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + len {
                            break;
                        }
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                if !answers {
                    std::future::pending::<()>().await;
                }
                let body = json!({
                    "choices": [ { "message": { "role": "assistant", "content": "hello from the mock" } } ],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                })
                .to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    hits
}

fn make_bot(e: &Env, name: &str, provider: &str, model: &str) -> String {
    e.state.superbot.create_bot(name, "Helps", None, None, None, Some(provider), Some(model), None).unwrap().id
}

/// A bot on a paid model whose "provider" is a counting mock.
async fn paid_bot(e: &Env, name: &str, model: &str, answers: bool) -> (String, Arc<AtomicUsize>) {
    let hits = mock(model, answers).await;
    price(&e.state.db, model, 1.0, 2.0);
    (make_bot(e, name, "openai", model), hits)
}

fn member(e: &Env, handle: &str, limit: f64) {
    e.state.collab.add_member(handle, handle, "agent", "agent", limit, true, true).unwrap();
}

fn set_limit(e: &Env, handle: &str, limit: &str) {
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE workspace_members SET monthly_budget_usd = ?2 WHERE handle = ?1", params![handle, limit])?))
        .unwrap();
}

async fn say(e: &Env, id: &str) -> (StatusCode, Value) {
    call(e, "POST", &format!("/api/bots/{id}/messages"), Some(json!({ "content": "hello" }))).await
}

async fn figures(e: &Env, handle: &str) -> Value {
    let (status, v) = call(e, "GET", "/api/workspace/members", None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["members"].as_array().unwrap().iter().find(|m| m["handle"] == handle).expect("the member is listed").clone()
}

/// What one "hello" to this bot reserves. The ledger is emptied afterwards.
async fn upper_bound(e: &Env, id: &str) -> f64 {
    member(e, id, 100.0);
    let (status, v) = say(e, id).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    e.state
        .db
        .with_conn(|c| {
            let usd: f64 = c.query_row("SELECT reserved_usd FROM spend_ledger WHERE principal = ?1", params![bot_principal(id)], |r| r.get(0))?;
            c.execute("DELETE FROM spend_ledger", [])?;
            Ok(usd)
        })
        .unwrap()
}

#[tokio::test]
async fn a_bots_chat_is_held_to_its_limit() {
    let e = env();
    let (id, hits) = paid_bot(&e, "Helper", "month-chat", true).await;
    let bound = upper_bound(&e, &id).await;
    hits.store(0, Ordering::SeqCst);

    set_limit(&e, &id, &(bound - 0.000_001).to_string());
    let (status, v) = say(&e, &id).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("Helper has reached its monthly limit of $"), "{v}");
    assert_eq!(v["sent"], json!(false), "{v}");
    assert_eq!((hits.load(Ordering::SeqCst), rows(&e.state.db)), (0, 0), "nothing is sent or reserved");

    set_limit(&e, &id, &bound.to_string());
    let (status, v) = say(&e, &id).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // 20 in at $1/M + 10 out at $2/M.
    let shown = figures(&e, &id).await;
    assert!((shown["spent_this_month_usd"].as_f64().unwrap() - 0.00004).abs() < 1e-9, "{shown}");
    assert_eq!((&shown["spend_tracked"], shown["unconfirmed_usd"].as_f64()), (&json!(true), Some(0.0)));
}

#[tokio::test]
async fn of_two_turns_at_once_with_room_for_one_only_one_is_sent() {
    let e = env();
    let (id, hits) = paid_bot(&e, "Helper", "month-two", true).await;
    let bound = upper_bound(&e, &id).await;
    let held = mock("month-two", false).await;
    set_limit(&e, &id, &(bound * 1.5).to_string());

    let (app, uri) = (e.app.clone(), format!("/api/bots/{id}/messages"));
    let first = tokio::spawn(async move { send(&app, "POST", &uri, ROOT, Some(json!({ "content": "hello" }))).await });
    tokio::time::timeout(Duration::from_secs(20), async {
        while held.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the first turn reaches the model");
    let (status, v) = tokio::time::timeout(Duration::from_secs(20), say(&e, &id)).await.expect("refused at once");
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert_eq!((held.load(Ordering::SeqCst), hits.load(Ordering::SeqCst)), (1, 1), "one of the two was sent");

    first.abort();
    let _ = first.await;
    let shown = figures(&e, &id).await;
    assert!((shown["unconfirmed_usd"].as_f64().unwrap() - bound).abs() < 1e-9, "{shown}");
    assert_eq!(shown["spent_this_month_usd"], shown["unconfirmed_usd"]);
}

#[tokio::test]
async fn a_hand_off_is_held_to_the_limit_of_the_bot_that_runs_it() {
    let e = env();
    let (from, _) = paid_bot(&e, "Sender", "month-from", true).await;
    let (to, hits) = paid_bot(&e, "Runner", "month-to", true).await;
    member(&e, &to, 0.0);
    let body = json!({ "target_bot_id": to, "task": "tidy up" });
    let (status, v) = call(&e, "POST", &format!("/api/bots/{from}/delegate"), Some(body)).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert!(v["error"].as_str().unwrap().starts_with("Runner has a monthly limit of $0,"), "{v}");
    assert_eq!(v["sent"], json!(false), "{v}");
    assert_eq!((hits.load(Ordering::SeqCst), rows(&e.state.db)), (0, 0));
}

#[tokio::test]
async fn in_a_channel_the_other_bots_still_answer() {
    let e = env();
    let (full, full_hits) = paid_bot(&e, "Full", "month-full", true).await;
    let (free, free_hits) = paid_bot(&e, "Spare", "month-spare", true).await;
    member(&e, &full, 0.0);
    let body = json!({ "name": "room", "topic": "t", "owner_bot_id": full, "member_bot_ids": [full, free] });
    let (_, channel) = call(&e, "POST", "/api/channels", Some(body)).await;
    let uri = format!("/api/channels/{}/messages", channel["id"].as_str().unwrap());
    let (status, v) = call(&e, "POST", &uri, Some(json!({ "content": format!("@{full} @{free} hello") }))).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    assert_eq!(v["agent_replies"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["agent_errors"][0]["bot"], json!(full), "{v}");
    assert!(v["agent_errors"][0]["error"].as_str().unwrap().starts_with("Full has a monthly limit of $0,"), "{v}");
    assert_eq!(v["agent_errors"][0]["sent"], json!(false), "{v}");
    assert_eq!((full_hits.load(Ordering::SeqCst), free_hits.load(Ordering::SeqCst)), (0, 1));
}

#[tokio::test]
async fn a_bot_that_is_no_member_is_listed_without_a_monthly_limit() {
    let e = env();
    let (id, hits) = paid_bot(&e, "Loose", "month-loose", true).await;
    let (status, v) = say(&e, &id).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let (_, v) = call(&e, "GET", "/api/workspace/members", None).await;
    assert!(v["bots_without_limit"].as_array().unwrap().iter().any(|b| b["id"] == json!(id)), "{v}");
}

#[tokio::test]
async fn an_unreadable_limit_refuses_a_paid_turn_and_not_a_local_one() {
    let e = env();
    let (paid, hits) = paid_bot(&e, "Paid", "month-unread", true).await;
    let local = make_bot(&e, "Local", "local_builtin", "month-local");
    for id in [&paid, &local] {
        member(&e, id, 5.0);
        set_limit(&e, id, "lots");
    }
    let (status, v) = say(&e, &paid).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let (status, v) = say(&e, &local).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn every_spend_refusal_of_a_bot_says_nothing_was_sent() {
    let e = env();
    // A paid model with no price row: refused by the gate, not by a limit.
    let id = make_bot(&e, "Unpriced", "openai", "month-unpriced");
    let (status, v) = say(&e, &id).await;
    assert_eq!((status, &v["sent"]), (StatusCode::PAYMENT_REQUIRED, &json!(false)), "{v}");
}

#[tokio::test]
async fn a_turn_that_failed_after_sending_does_not_say_nothing_was_sent() {
    let e = env();
    // Priced, and nothing listens where it is sent.
    crate::providers::set_test_base_url("month-gone", Some("http://127.0.0.1:9/v1".into()));
    price(&e.state.db, "month-gone", 1.0, 2.0);
    let id = make_bot(&e, "Gone", "openai", "month-gone");
    let (status, v) = say(&e, &id).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert_eq!(v["sent"], Value::Null, "{v}");
}

/// A stand-in provider that answers every chat request with `status`.
async fn failing_mock(model: &str, status: u16) -> Arc<AtomicUsize> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    crate::providers::set_test_base_url(model, Some(format!("http://{}/v1", listener.local_addr().unwrap())));
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let _ = sock.read(&mut [0u8; 8192]).await;
            counted.fetch_add(1, Ordering::SeqCst);
            let reply = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
            let _ = sock.write_all(reply.as_bytes()).await;
        }
    });
    hits
}

#[tokio::test]
async fn a_providers_own_402_or_503_does_not_say_nothing_was_sent() {
    let e = env();
    for (name, model, code) in [("Broke", "month-402", 402), ("Busy", "month-503", 503)] {
        let hits = failing_mock(model, code).await;
        price(&e.state.db, model, 1.0, 2.0);
        let id = make_bot(&e, name, "openai", model);
        let (status, v) = say(&e, &id).await;
        assert!(hits.load(Ordering::SeqCst) > 0, "{code}: the call was sent");
        assert!(!status.is_success(), "{code}: {v}");
        assert_eq!(v["sent"], Value::Null, "{code}: {v}");
    }
}

#[tokio::test]
async fn the_totals_are_of_bots_with_and_without_a_limit() {
    let e = env();
    let loose = make_bot(&e, "Loose", "openai", "month-total");
    settled(&e.state.db, "bot:developer", 1.0);
    row(&e.state.db, &bot_principal(&loose), 0.25, None, "unconfirmed", &Utc::now().to_rfc3339());
    settled(&e.state.db, "owner", 3.0);
    let (status, v) = call(&e, "GET", "/api/workspace/members", None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["total_pool_spent_usd"].as_f64(), Some(1.25), "{v}");
    assert_eq!(v["total_pool_unconfirmed_usd"].as_f64(), Some(0.25), "{v}");
    // The starting bots' limits: 5 + 5 + 3 + 2. A person's is not counted.
    assert_eq!(v["total_pool_budget_usd"].as_f64(), Some(15.0), "{v}");
    let row = v["bots_without_limit"].as_array().unwrap().iter().find(|b| b["id"] == json!(loose)).unwrap();
    assert_eq!((row["spent_this_month_usd"].as_f64(), row["unconfirmed_usd"].as_f64()), (Some(0.25), Some(0.25)));
}

#[tokio::test]
async fn an_agent_member_that_is_no_bot_has_no_bot_figures() {
    let e = env();
    member(&e, "scraper", 4.0);
    let shown = figures(&e, "scraper").await;
    assert_eq!((&shown["spend_tracked"], &shown["bot_id"]), (&json!(false), &Value::Null), "{shown}");
}

#[tokio::test]
async fn one_unreadable_limit_does_not_hide_the_list() {
    let e = env();
    set_limit(&e, "developer", "lots");
    let shown = figures(&e, "developer").await;
    assert_eq!(shown["monthly_budget_usd"], Value::Null, "{shown}");
    assert_eq!(figures(&e, "inbox").await["monthly_budget_usd"].as_f64(), Some(2.0));
}

#[tokio::test]
async fn a_members_spend_is_not_tracked_for_a_person() {
    let e = env();
    settled(&e.state.db, "owner", 3.0);
    let shown = figures(&e, "you").await;
    assert_eq!((&shown["spend_tracked"], &shown["spent_this_month_usd"]), (&json!(false), &Value::Null));
}

#[tokio::test]
async fn member_spend_cannot_be_written_by_a_request() {
    let e = env();
    let uri = "/api/workspace/members/developer/spend";
    // 405 here would mean the route still exists for another method.
    assert_eq!(call(&e, "GET", uri, None).await.0, StatusCode::NOT_FOUND);
    let (status, v) = call(&e, "POST", uri, Some(json!({ "amount_usd": 1.0 }))).await;
    assert!(!status.is_success(), "{status} {v}");
    assert_eq!(figures(&e, "developer").await["spent_this_month_usd"].as_f64(), Some(0.0));
}

fn limit_uri(id: &str) -> String {
    format!("/api/workspace/bots/{id}/monthly-limit")
}

async fn put_limit(e: &Env, id: &str, limit: f64) -> (StatusCode, Value) {
    call(e, "PUT", &limit_uri(id), Some(json!({ "monthly_limit_usd": limit }))).await
}

/// The members, as (handle, display name, limit).
fn members(e: &Env) -> Vec<(String, String, f64)> {
    let listed = e.state.collab.list_members().unwrap();
    listed.into_iter().map(|m| (m.handle, m.display_name, m.monthly_budget_usd)).collect()
}

fn members_of(e: &Env, id: &str) -> Vec<(String, String, f64)> {
    members(e).into_iter().filter(|m| m.0.eq_ignore_ascii_case(id)).collect()
}

#[tokio::test]
async fn the_owner_sets_raises_and_lowers_a_bots_limit() {
    let e = env();
    let id = make_bot(&e, "Fresh", "openai", "month-set");
    assert!(members_of(&e, &id).is_empty());
    for limit in [2.5, 10.0, 0.5, 0.0, 100_000.0] {
        let (status, v) = put_limit(&e, &id, limit).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v, json!({ "bot_id": id, "monthly_limit_usd": limit }));
        assert_eq!(members_of(&e, &id), vec![(id.clone(), "Fresh".to_string(), limit)], "one member, the bot's name");
    }
    // A bot that already is a member keeps that member.
    let before = members(&e).len();
    let (status, v) = put_limit(&e, "developer", 7.0).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!((members(&e).len(), members_of(&e, "developer")[0].2), (before, 7.0));
}

#[tokio::test]
async fn a_bad_limit_is_refused_and_changes_nothing() {
    let e = env();
    let before = members(&e);
    for body in [
        r#"{"monthly_limit_usd": -0.01}"#,
        r#"{"monthly_limit_usd": 100000.01}"#,
        r#"{"monthly_limit_usd": 1e400}"#,
        r#"{"monthly_limit_usd": NaN}"#,
        r#"{"monthly_limit_usd": "5"}"#,
        r#"{"monthly_limit_usd": null}"#,
        r#"{"monthly_limit_usd": 5, "kind": "human"}"#,
        r#"{}"#,
        "",
    ] {
        let request = Request::builder()
            .method("PUT")
            .uri(limit_uri("developer"))
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {ROOT}"))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let status = e.app.clone().oneshot(request).await.unwrap().status();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(members(&e), before);
}

#[tokio::test]
async fn a_limit_is_only_set_for_a_bot_that_exists() {
    let e = env();
    let before = members(&e);
    for id in ["nobody", "you"] {
        let (status, v) = put_limit(&e, id, 5.0).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {v}");
    }
    assert_eq!(members(&e), before);
}

#[test]
fn two_settings_at_once_make_one_member() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("collab.db");
    // Two stores: two connections, so only the transaction keeps them apart.
    let stores = [
        crate::workspace_collab::CollabStore::open(&path).unwrap(),
        crate::workspace_collab::CollabStore::open(&path).unwrap(),
    ];
    for round in 0..30 {
        let id = format!("bot-{round}");
        let start = Arc::new(std::sync::Barrier::new(2));
        let calls: Vec<_> = stores
            .iter()
            .map(|store| {
                let (store, start, id) = (store.clone(), start.clone(), id.clone());
                std::thread::spawn(move || {
                    start.wait();
                    store.set_monthly_limit(&id, "Twice", 3.0).map_err(|e| e.to_string())
                })
            })
            .collect();
        for call in calls {
            assert_eq!(call.join().unwrap(), Ok(3.0), "round {round}");
        }
        let made = stores[0].list_members().unwrap().into_iter().filter(|m| m.handle == id).count();
        assert_eq!(made, 1, "round {round}");
    }
}

#[tokio::test]
async fn a_raised_limit_lets_the_next_turn_through() {
    let e = env();
    let (id, hits) = paid_bot(&e, "Helper", "month-raise", true).await;
    assert_eq!(put_limit(&e, &id, 0.0).await.0, StatusCode::OK);
    let (status, v) = say(&e, &id).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(put_limit(&e, &id, 1.0).await.0, StatusCode::OK);
    let (status, v) = say(&e, &id).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// The check on the route itself, without the middleware in front of it.
#[tokio::test]
async fn the_limit_route_refuses_an_agent_by_itself() {
    let e = env();
    let bare: Router = Router::new()
        .route("/limit/{id}", axum::routing::put(crate::api::set_bot_monthly_limit_handler))
        .with_state(e.state.clone());
    let mut request = Request::builder()
        .method("PUT")
        .uri("/limit/developer")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "monthly_limit_usd": 99.0 }).to_string()))
        .unwrap();
    request.extensions_mut().insert(crate::principal::Principal::Agent(crate::principal::AgentPrincipal {
        id: "p".into(),
        agent_id: "coder".into(),
        session_id: "s".into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    }));
    let before = members(&e);
    assert_eq!(bare.oneshot(request).await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(members(&e), before);
}

#[tokio::test]
async fn agents_helpers_and_phones_cannot_set_a_limit() {
    let e = env();
    let session = e.state.db.create_session("c", "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "agent_id": "lead", "session_id": session, "caps": ["tools.call", "agents.delegate"], "max_depth": 1 });
    let (status, v) = call(&e, "POST", "/api/principals/agents", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let agent = v["token"].as_str().unwrap().to_string();
    let body = json!({ "caps": ["tools.call"] });
    let (status, v) = send(&e.app, "POST", "/api/principals/agents/delegate", &agent, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let helper = v["token"].as_str().unwrap().to_string();
    let body = json!({ "name": "Test phone", "scopes": ["read_approvals", "decide_approvals"] });
    let (status, v) = call(&e, "POST", "/api/principals/devices", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let phone = v["token"].as_str().unwrap().to_string();

    let before = members(&e);
    for (who, token) in [("agent", agent), ("helper", helper), ("phone", phone)] {
        let body = json!({ "monthly_limit_usd": 99.0 });
        let (status, v) = send(&e.app, "PUT", &limit_uri("developer"), &token, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {v}");
    }
    assert_eq!(members(&e), before);
}

#[tokio::test]
async fn the_member_routes_are_for_the_owner() {
    let e = env();
    let session = e.state.db.create_session("c", "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "agent_id": "coder", "session_id": session, "caps": ["tools.call"] });
    let (status, v) = call(&e, "POST", "/api/principals/agents", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let agent = v["token"].as_str().unwrap();
    let added = json!({ "handle": "x", "display_name": "x", "monthly_budget_usd": 1.0 });
    for (method, body) in [("GET", None), ("POST", Some(added))] {
        let (status, v) = send(&e.app, method, "/api/workspace/members", agent, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {v}");
    }
}
