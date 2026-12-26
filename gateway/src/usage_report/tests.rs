use super::{open_read, report, Limits};
use crate::api::AppState;
use crate::db::{Database, UsageCacheFields, UsageRecord};
use crate::principal::{AgentPrincipal, Principal};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use rusqlite::{params, types::Value};
use serde_json::{json, Value as Json};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

struct Env {
    _dir: tempfile::TempDir,
    db: Database,
    state: AppState,
    app: Router,
}

fn env() -> Env {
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
    Env { _dir: dir, db: state.db.clone(), app: crate::api::build_router(state.clone()), state }
}

async fn call(app: &Router, uri: &str, token: &str) -> (StatusCode, Json) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Json::String(text)))
}

async fn owner_report(e: &Env) -> Json {
    let (status, body) = call(&e.app, "/api/usage-report", ROOT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn ago(days: i64) -> String {
    (Utc::now() - Duration::days(days)).to_rfc3339()
}

/// One paid ledger row. `actual` may be anything the column can hold.
struct Spend<'a> {
    principal: &'a str,
    status: &'a str,
    reserved: f64,
    actual: Value,
    paid: bool,
    source: &'a str,
    run: &'a str,
    at: String,
}

fn spend<'a>(principal: &'a str, status: &'a str, reserved: f64, actual: Option<f64>) -> Spend<'a> {
    Spend {
        principal,
        status,
        reserved,
        actual: actual.map_or(Value::Null, Value::Real),
        paid: true,
        source: "price table",
        run: "run_1",
        at: ago(0),
    }
}

fn put(db: &Database, s: Spend<'_>) {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, price_source, created_at)
             VALUES (?1, ?2, ?3, 'claude', 'm', ?4, ?5, ?6, ?7, ?8, ?9)",
            params![uuid::Uuid::new_v4().to_string(), s.run, s.principal, s.paid, s.reserved, s.actual, s.status, s.source, s.at],
        )?;
        Ok(())
    })
    .unwrap();
}

fn used(db: &Database, session: &str, input: i64, cached: i64, reported: bool, at: String) {
    db.record_usage(&UsageRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session.into(),
        provider: "claude".into(),
        model_id: "m".into(),
        residency: "Third-party API".into(),
        input_tokens: input,
        output_tokens: 1,
        cached_tokens: cached,
        ttft_ms: 1.0,
        cold_load_ms: 0.0,
        tok_per_sec: 1.0,
        cache_hit_rate: 0.0,
        context_used: input,
        context_limit: 16384,
        est_cost_usd: 0.0,
        cost_source: "price_row".into(),
        created_at: at,
        cache: UsageCacheFields { cache_reported: reported, ..Default::default() },
    })
    .unwrap();
}

fn chat(e: &Env, title: &str) -> String {
    e.db.create_session(title, "api_ok", "claude-sonnet-5", "claude", "Auto", "Standard", "native").unwrap().id
}

fn direct(e: &Env, limits: Limits) -> Json {
    let conn = open_read(&e.state.config.db_path).unwrap();
    serde_json::to_value(report(&conn, Utc::now(), 30, limits).unwrap()).unwrap()
}

fn rows<'a>(report: &'a Json, list: &str) -> &'a Vec<Json> {
    report[list]["rows"].as_array().unwrap()
}

fn close(v: &Json, want: f64) {
    let got = v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"));
    assert!((got - want).abs() < 1e-9, "{got} is not {want}");
}

#[tokio::test]
async fn only_the_owner_reads_the_report() {
    let e = env();
    let sid = chat(&e, "c");
    let (_, agent_token) = crate::principal::issue_agent(
        &e.db,
        &crate::principal::IssueAgent {
            agent_id: "helper".into(),
            session_id: sid.clone(),
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone_token) = crate::principal::issue_device(
        &e.db,
        &crate::principal::IssueDevice {
            name: "phone".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();
    for token in [&agent_token, &phone_token] {
        let (status, body) = call(&e.app, "/api/usage-report", token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let (status, body) = call(&e.app, "/api/usage-report", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    // The handler checks for itself, without the middleware in front.
    let agent = Principal::Agent(AgentPrincipal {
        id: "a".into(),
        agent_id: "helper".into(),
        session_id: sid,
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let bare = super::routes().layer(axum::Extension(agent)).with_state(e.state.clone());
    let (status, body) = call(&bare, "/usage-report", ROOT).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn a_principal_named_in_the_request_is_ignored() {
    let e = env();
    put(&e.db, spend("owner", "settled", 1.0, Some(1.0)));
    put(&e.db, spend("bot:helper", "settled", 2.0, Some(2.0)));
    let plain = owner_report(&e).await;
    let (status, asked) = call(&e.app, "/api/usage-report?principal=bot:helper&actor=owner", ROOT).await;
    assert_eq!(status, StatusCode::OK, "{asked}");
    assert_eq!(asked["by_actor"], plain["by_actor"]);
    assert_eq!(rows(&asked, "by_actor").len(), 2);
}

#[tokio::test]
async fn days_outside_the_range_are_refused() {
    let e = env();
    for bad in ["0", "91", "-1", "soon", "1.5", ""] {
        let (status, body) = call(&e.app, &format!("/api/usage-report?days={bad}"), ROOT).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {body}");
        assert_eq!(body["error"], "Choose a number of days from 1 to 90.", "{bad}");
    }
    for good in [1, 90] {
        let (status, body) = call(&e.app, &format!("/api/usage-report?days={good}"), ROOT).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["days"], good);
    }
    assert_eq!(owner_report(&e).await["days"], 30);
}

#[tokio::test]
async fn all_owner_rows_are_you_and_a_bot_is_one_line() {
    let e = env();
    put(&e.db, spend("owner", "settled", 0.25, Some(0.25)));
    put(&e.db, spend("owner:abcd1234", "settled", 0.5, Some(0.5)));
    put(&e.db, spend("bot:Helper", "settled", 0.1, Some(0.1)));
    put(&e.db, spend("bot:helper", "settled", 0.1, Some(0.1)));
    let report = owner_report(&e).await;
    let actors = rows(&report, "by_actor");
    assert_eq!(actors.len(), 2, "{report}");
    assert_eq!(actors[0]["kind"], "you");
    assert_eq!(actors[0]["calls"], 2);
    close(&actors[0]["settled_usd"], 0.75);
    assert_eq!(actors[1]["kind"], "bot");
    assert_eq!(actors[1]["calls"], 2);
}

#[tokio::test]
async fn unconfirmed_calls_are_not_in_the_settled_sum() {
    let e = env();
    put(&e.db, spend("owner", "settled", 0.4, Some(0.25)));
    // No actual cost stored: the reserved amount, as the spend gate counts it.
    put(&e.db, spend("owner", "settled", 0.05, None));
    put(&e.db, spend("owner", "unconfirmed", 0.5, None));
    put(&e.db, spend("owner", "reserved", 0.1, None));
    // None of these is a paid call of the period.
    put(&e.db, Spend { source: "not sent", ..spend("owner", "settled", 0.0, Some(0.0)) });
    put(&e.db, Spend { paid: false, ..spend("owner", "settled", 9.0, Some(9.0)) });
    put(&e.db, Spend { run: "carryover", ..spend("gateway", "settled", 9.0, Some(9.0)) });
    let report = owner_report(&e).await;
    let actors = rows(&report, "by_actor");
    assert_eq!(actors.len(), 1, "{report}");
    assert_eq!(actors[0]["calls"], 4);
    close(&actors[0]["settled_usd"], 0.3);
    assert_eq!(actors[0]["unconfirmed_calls"], 2);
    close(&actors[0]["unconfirmed_usd_max"], 0.6);
}

#[tokio::test]
async fn an_amount_that_cannot_be_read_is_not_counted_as_zero() {
    let e = env();
    put(&e.db, Spend { actual: Value::Text("oops".into()), ..spend("bot:a", "settled", 1.0, None) });
    put(&e.db, spend("bot:b", "settled", 1.0, Some(-1.0)));
    // Too large to be answered as a number.
    put(&e.db, spend("bot:d", "settled", 1.0, Some(1e300)));
    // A cost was recorded and nothing was held: the price was not known.
    put(&e.db, spend("bot:c", "unconfirmed", 0.0, Some(0.0)));
    let report = owner_report(&e).await;
    let actors = rows(&report, "by_actor");
    let of = |name: &str| actors.iter().find(|a| a["name"] == name).unwrap();
    for name in ["a", "b", "d"] {
        assert!(of(name)["settled_usd"].is_null(), "{report}");
        assert_eq!(of(name)["not_readable"], 1);
    }
    assert!(of("c")["unconfirmed_usd_max"].is_null(), "{report}");
    assert_eq!(of("c")["unconfirmed_calls"], 1);
}

#[tokio::test]
async fn calls_that_did_not_report_cache_use_do_not_lower_the_share() {
    let e = env();
    let a = chat(&e, "Plans");
    let b = chat(&e, "Silent");
    used(&e.db, &a, 1000, 600, true, ago(0));
    used(&e.db, &a, 5000, 0, false, ago(0));
    used(&e.db, &b, 300, 0, false, ago(0));
    let report = owner_report(&e).await;
    let chats = rows(&report, "by_chat");
    let of = |title: &str| chats.iter().find(|c| c["title"] == title).unwrap();
    assert_eq!(of("Plans")["input_tokens"], 1000);
    assert_eq!(of("Plans")["cached_tokens"], 600);
    assert_eq!(of("Plans")["calls"], 2);
    assert_eq!(of("Plans")["not_reported_calls"], 1);
    assert!(of("Silent")["input_tokens"].is_null(), "{report}");
    assert!(of("Silent")["cached_tokens"].is_null(), "{report}");
}

#[tokio::test]
async fn temporary_chats_are_one_group_without_times() {
    let e = env();
    used(&e.db, crate::temp_chat::LABEL, 10, 1, true, ago(0));
    used(&e.db, crate::temp_chat::LABEL, 20, 2, true, ago(1));
    used(&e.db, "bot:helper", 5, 0, true, ago(0));
    used(&e.db, "external-v1-proxy", 7, 0, true, ago(0));
    let report = owner_report(&e).await;
    let chats = rows(&report, "by_chat");
    assert_eq!(chats.len(), 2, "{report}");
    assert_eq!(chats[0]["kind"], "temporary");
    assert_eq!(chats[0]["calls"], 2);
    assert_eq!(chats[0]["input_tokens"], 30);
    assert_eq!(chats[1]["kind"], "other");
    assert_eq!(chats[1]["input_tokens"], 12);
    let mut keys: Vec<&str> = chats[0].as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["cached_tokens", "calls", "input_tokens", "kind", "not_readable", "not_reported_calls", "title"]
    );
    assert!(chats[0]["title"].is_null());
}

#[tokio::test]
async fn calls_before_the_period_are_not_counted() {
    let e = env();
    put(&e.db, Spend { at: ago(40), ..spend("owner", "settled", 1.0, Some(1.0)) });
    used(&e.db, "bot:x", 5, 0, true, ago(40));
    let report = owner_report(&e).await;
    assert!(rows(&report, "by_actor").is_empty(), "{report}");
    assert!(rows(&report, "by_chat").is_empty(), "{report}");
    assert_eq!(report["by_actor"]["older_rows_left_out"], false);
}

#[test]
fn the_answer_says_when_rows_or_groups_were_left_out() {
    assert_eq!((super::MAX_ROWS, super::MAX_GROUPS), (20_000, 100));
    let e = env();
    for (who, usd) in [("bot:a", 1.0), ("bot:b", 2.0), ("bot:c", 3.0)] {
        put(&e.db, spend(who, "settled", usd, Some(usd)));
    }
    for title in ["one", "two", "three"] {
        let id = chat(&e, title);
        used(&e.db, &id, 10, 0, true, ago(0));
    }
    let all = direct(&e, Limits::default());
    for list in ["by_actor", "by_chat"] {
        assert_eq!(all[list]["older_rows_left_out"], false, "{all}");
        assert_eq!(all[list]["groups_left_out"], 0, "{all}");
    }
    let few = direct(&e, Limits { rows: 2, groups: 1 });
    for list in ["by_actor", "by_chat"] {
        assert_eq!(few[list]["older_rows_left_out"], true, "{few}");
        assert_eq!(few[list]["groups_left_out"], 1, "{few}");
        assert_eq!(rows(&few, list).len(), 1);
    }
}

#[test]
fn older_rows_outside_the_period_are_not_called_left_out() {
    let e = env();
    for days in [40, 0, 0] {
        used(&e.db, "bot:x", 1, 0, true, ago(days));
        put(&e.db, Spend { at: ago(days), ..spend("owner", "settled", 1.0, Some(1.0)) });
    }
    let report = direct(&e, Limits { rows: 2, groups: 10 });
    for list in ["by_actor", "by_chat"] {
        assert_eq!(report[list]["older_rows_left_out"], false, "{report}");
    }
    // With room for one row only, a row of the period is past the limit.
    let report = direct(&e, Limits { rows: 1, groups: 10 });
    for list in ["by_actor", "by_chat"] {
        assert_eq!(report[list]["older_rows_left_out"], true, "{report}");
    }
}

#[test]
fn a_row_past_the_limit_that_is_not_listed_may_hide_one_that_is() {
    let e = env();
    put(&e.db, spend("owner", "settled", 1.0, Some(1.0)));
    put(&e.db, Spend { paid: false, ..spend("owner", "settled", 1.0, Some(1.0)) });
    put(&e.db, spend("owner", "settled", 1.0, Some(1.0)));
    let report = direct(&e, Limits { rows: 1, groups: 10 });
    assert_eq!(report["by_actor"]["older_rows_left_out"], true, "{report}");
}

#[tokio::test]
async fn reading_writes_nothing() {
    let e = env();
    put(&e.db, spend("owner", "reserved", 0.1, None));
    used(&e.db, "bot:x", 5, 0, true, ago(0));
    let dump = || {
        e.db.with_conn(|c| {
            Ok(c.query_row(
                "SELECT (SELECT group_concat(status) FROM spend_ledger), (SELECT COUNT(*) FROM usage_ledger), total_changes()",
                [],
                |r| Ok(json!([r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?])),
            )?)
        })
        .unwrap()
    };
    // The handler alone, so nothing around it is counted.
    let owner = Principal::Owner(crate::principal::OwnerPrincipal { session_id: None });
    let bare = super::routes().layer(axum::Extension(owner)).with_state(e.state.clone());
    let before = dump();
    let (status, body) = call(&bare, "/usage-report", ROOT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(dump(), before);
    let own = open_read(&e.state.config.db_path).unwrap();
    assert!(own.execute("DELETE FROM usage_ledger", []).is_err(), "the report's connection can write");
    assert_eq!(dump(), before);
}

/// Neither the gateway's own database lock nor another writer holds it up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_writer_does_not_block_the_report() {
    let e = env();
    used(&e.db, "bot:x", 5, 0, true, ago(0));
    let writer = rusqlite::Connection::open(&e.state.config.db_path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE; UPDATE usage_ledger SET input_tokens = 999;").unwrap();
    let (held, is_held) = std::sync::mpsc::channel();
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let db = e.db.clone();
    let holder = std::thread::spawn(move || {
        db.with_conn(|_| {
            held.send(()).unwrap();
            Ok(is_done.recv_timeout(std::time::Duration::from_secs(60)).is_ok())
        })
        .unwrap()
    });
    is_held.recv().unwrap();
    // The middleware may need the gateway's lock, so the handler is asked
    // directly.
    let owner = Principal::Owner(crate::principal::OwnerPrincipal { session_id: None });
    let bare = super::routes().layer(axum::Extension(owner)).with_state(e.state.clone());
    let (status, report) = call(&bare, "/usage-report", ROOT).await;
    let _ = done.send(());
    assert!(holder.join().unwrap(), "the report waited for the gateway's database lock");
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(rows(&report, "by_chat")[0]["input_tokens"], 5);
    writer.execute_batch("ROLLBACK").unwrap();
}
