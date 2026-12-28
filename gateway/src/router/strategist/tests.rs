//! Tests of the strategist step (issue #44) on the real handler. Every model
//! call goes to a stand-in on 127.0.0.1; no provider is contacted.

use super::*;
use crate::api::{build_router, AppState};
use crate::db::Database;
use axum::body::Body;
use axum::http::Request;
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tower::ServiceExt;

mod run;

const ROOT: &str = "rootSTRATEGISTtoken0123456789abcdef01234";
const STEP: &str = "/api/router/strategist/step";
const LEDGER: &str = "/api/router/strategist/ledger";

struct Env {
    state: AppState,
    app: Router,
    // Last: fields are dropped in this order, and Windows cannot delete a
    // database that is still open.
    dir: tempfile::TempDir,
}

fn open_env(dir: &Path) -> (AppState, Router) {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = crate::providers::SecretVault::with_backend(Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    vault.set_key("openai", "sk-test-not-real".into());
    vault.set_key("deepseek", "sk-test-deepseek".into());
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
    let app = build_router(state.clone());
    (state, app)
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = open_env(dir.path());
    Env { dir, state, app }
}

#[tokio::test]
async fn dropping_the_environment_removes_its_folder() {
    let e = env();
    let folder = e.dir.path().to_path_buf();
    drop(e);
    assert!(!folder.exists(), "the test's folder was left behind");
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    run_id: Option<&str>,
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
    if let Some(id) = run_id {
        b = b.header("x-run-id", id);
    }
    let req = match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    send(app, method, uri, token, None, body.map(|v| v.to_string())).await
}

async fn step(app: &Router, body: Value) -> (StatusCode, Value) {
    call(app, "POST", STEP, ROOT, Some(body)).await
}

/// A step request for `sid` with the draft slot's model.
fn ask(sid: &str) -> Value {
    json!({ "session_id": sid, "prompt": "test", "target_score": 0.9 })
}

/// A step request that names a paid model and allows it.
fn ask_paid(sid: &str, model: &str) -> Value {
    json!({
        "session_id": sid, "prompt": "test", "target_score": 0.9,
        "provider": "openai", "model_id": model, "allow_paid": true
    })
}

fn with(mut body: Value, key: &str, value: Value) -> Value {
    body[key] = value;
    body
}

/// What a stand-in answers.
#[derive(Clone)]
struct Reply {
    status: u16,
    content: String,
    usage: Option<(u64, u64)>,
    finish: Option<&'static str>,
    delay_ms: u64,
    /// Never answer the engine's "where does this model run" question.
    hang_show: bool,
    /// What the second and later calls say; the last one repeats.
    later: Vec<String>,
}

fn reply(content: &str) -> Reply {
    Reply {
        status: 200,
        content: content.to_string(),
        usage: Some((120, 80)),
        finish: None,
        delay_ms: 0,
        hang_show: false,
        later: Vec::new(),
    }
}

fn scored(score: f64) -> Reply {
    reply(&format!("{{\"score\":{score}}}"))
}

struct Mock {
    base: String,
    /// Model calls received.
    hits: Arc<AtomicUsize>,
    shows: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Mock {
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

async fn stand_in(reply: Reply) -> Mock {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock = Mock {
        base: format!("http://{}/v1", addr),
        hits: Arc::default(),
        shows: Arc::default(),
        bodies: Arc::default(),
    };
    let (hits, shows, bodies) = (mock.hits.clone(), mock.shows.clone(), mock.bodies.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (hits, shows, bodies, reply) =
                (hits.clone(), shows.clone(), bodies.clone(), reply.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let split = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(split) = text.find("\r\n\r\n") {
                        let len = text[..split]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + len {
                            break split;
                        }
                    }
                };
                let (status, body) = if buf.starts_with(b"POST /api/show ") {
                    shows.fetch_add(1, Ordering::SeqCst);
                    if reply.hang_show {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                    }
                    (200, "{}".to_string())
                } else {
                    bodies
                        .lock()
                        .unwrap()
                        .push(serde_json::from_slice(&buf[split + 4..]).unwrap_or(Value::Null));
                    let call = hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(reply.delay_ms)).await;
                    let content = match call {
                        0 => &reply.content,
                        n => reply.later.get(n - 1).or(reply.later.last()).unwrap_or(&reply.content),
                    };
                    let mut choice = json!({ "message": { "role": "assistant", "content": content } });
                    if let Some(fr) = reply.finish {
                        choice["finish_reason"] = json!(fr);
                    }
                    let mut body = json!({ "choices": [choice] });
                    if let Some((p, c)) = reply.usage {
                        body["usage"] = json!({ "prompt_tokens": p, "completion_tokens": c });
                    }
                    (reply.status, body.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    mock
}

/// A local model in the draft slot.
async fn local(state: &AppState, reply: Reply) -> Mock {
    let mock = stand_in(reply).await;
    crate::spend::slots::set(&state.db, "draft", "ollama", "qwen3-8b", Some(&mock.base), "owner")
        .unwrap();
    mock
}

fn price(state: &AppState, provider: &str, model: &str, per_m: f64) {
    let today = Utc::now().date_naive();
    let day = |d: chrono::NaiveDate| d.format("%Y-%m-%d").to_string();
    crate::spend::prices::upsert(
        &state.db,
        crate::spend::prices::PriceRow {
            provider: provider.into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: per_m,
            output_per_m: per_m,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: day(today - chrono::Duration::days(1)),
            expires_on: day(today + chrono::Duration::days(30)),
        },
    )
    .unwrap();
}

fn allow_paid_setting(state: &AppState) {
    state
        .db
        .set_setting("model_picker.allow_paid", &json!(true), false)
        .unwrap();
}

/// A paid model, allowed in Settings, priced at `per_m` dollars per million
/// tokens and answered by a stand-in.
async fn paid(state: &AppState, model: &str, per_m: f64, reply: Reply) -> Mock {
    let mock = stand_in(reply).await;
    crate::providers::set_test_base_url(model, Some(mock.base.clone()));
    price(state, "openai", model, per_m);
    allow_paid_setting(state);
    mock
}

fn lock(state: &AppState, on: bool) {
    state
        .db
        .set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": on }), false)
        .unwrap();
}

fn number(state: &AppState, sql: &str) -> f64 {
    state
        .db
        .with_conn(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

fn step_rows(state: &AppState) -> i64 {
    number(state, "SELECT COUNT(*) FROM strategist_step_trials") as i64
}

fn run_sql(state: &AppState, sql: &str) {
    state.db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap();
}

/// (status, actual_usd, price_source) of every spend row.
fn spend_rows(state: &AppState) -> Vec<(String, Option<f64>, Option<String>)> {
    state
        .db
        .with_conn(|c| {
            let mut stmt = c.prepare("SELECT status, actual_usd, price_source FROM spend_ledger ORDER BY rowid")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
}

async fn entries(app: &Router, sid: &str) -> Vec<Value> {
    let (st, v) = call(app, "GET", &format!("{LEDGER}?session_id={sid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["entries"].as_array().unwrap().clone()
}

async fn until(what: impl Fn() -> bool) {
    for _ in 0..500 {
        if what() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the expected state was not reached");
}

#[tokio::test]
async fn a_step_records_measured_metrics_and_a_suggestion() {
    let e = env();
    let mock = local(
        &e.state,
        reply(r#"{"score":0.45,"action_hint":"refine","plan":"try step 2"}"#),
    )
    .await;
    let (st, v) = step(&e.app, ask("strat-s1")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(mock.hits(), 1);
    assert_eq!(v["decision"], "continue_local");
    assert!(v["reason"].as_str().unwrap().contains("Suggestion:"), "{v}");
    assert_eq!(v["halted"], false);
    assert_eq!(v["cumulative_trials"], 1);
    assert_eq!(v["cumulative_tokens"], 200);
    assert_eq!(v["cumulative_tokens_source"], "measured");
    assert_eq!(v["entry"]["status"], "done");
    assert_eq!(v["entry"]["score"], 0.45);
    assert_eq!(v["entry"]["score_source"], "model_stated");
    assert_eq!(v["entry"]["tokens_used"], 200);
    assert_eq!(v["entry"]["tokens_source"], "measured");
    assert_eq!(v["entry"]["cost_usd"], 0.0);
    assert_eq!(v["entry"]["cost_confirmed"], true);
    assert!(v["entry"]["wall_ms"].is_u64());
    assert_eq!(v["action_hint"], "refine");
    assert_eq!(v["plan"], "try step 2");
    assert_eq!(entries(&e.app, "strat-s1").await.len(), 1);
}

#[tokio::test]
async fn budget_and_use_survive_a_restart_and_a_halted_session_takes_no_more_steps() {
    let e = env();
    let mock = local(&e.state, scored(0.3)).await;
    let body = with(ask("persist-s1"), "budget", json!({ "max_trials": 2, "max_total_tokens": 5000 }));
    let (st, v) = step(&e.app, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");

    let (_state2, app2) = open_env(e.dir.path());
    let raise = with(ask("persist-s1"), "budget", json!({ "max_trials": 5 }));
    let (st, v) = step(&app2, raise).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(mock.hits(), 1);

    let (st, v) = step(&app2, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["cumulative_trials"], 2);
    assert_eq!(v["cumulative_tokens"], 400);
    assert_eq!(v["decision"], "halt_budget_exceeded");
    assert_eq!(v["halted"], true);

    let (st, v) = step(&app2, body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("This session has stopped"), "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(mock.hits(), 2);
}

#[tokio::test]
async fn reaching_the_target_counts_before_reaching_a_limit() {
    let e = env();
    let mock = local(&e.state, scored(0.95)).await;
    let body = with(ask("conv-s1"), "budget", json!({ "max_trials": 1 }));
    let (st, v) = step(&e.app, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["decision"], "halt_converged");
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn invalid_budgets_are_refused_with_no_call() {
    let e = env();
    let mock = local(&e.state, scored(0.5)).await;
    for bad in [
        StrategistHardBudget { max_total_cost_usd: f64::NAN, ..Default::default() },
        StrategistHardBudget { max_total_cost_usd: f64::INFINITY, ..Default::default() },
    ] {
        assert!(bad.validate().is_err(), "expected invalid: {bad:?}");
    }
    for (i, budget) in [
        json!({ "max_trials": 0 }),
        json!({ "max_trials": 13 }),
        json!({ "max_total_tokens": 0 }),
        json!({ "max_total_tokens": 100 }),
        json!({ "max_total_tokens": 150_001 }),
        json!({ "max_total_cost_usd": 0.0 }),
        json!({ "max_total_cost_usd": -1.0 }),
        json!({ "max_total_cost_usd": 5.0 }),
        json!({ "stagnation_limit": 0 }),
        json!({ "stagnation_limit": 6 }),
    ]
    .into_iter()
    .enumerate()
    {
        let (st, v) = step(&e.app, with(ask(&format!("bad-b-{i}")), "budget", budget.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "budget {budget}: {v}");
        assert_eq!(v["sent"], false);
    }
    assert_eq!(mock.hits(), 0);
}

#[tokio::test]
async fn local_only_blocks_third_party_and_only_suggests_local_steps() {
    let e = env();
    let api = paid(&e.state, "strategist-lo", 1.0, scored(0.9)).await;
    let (st, v) = step(
        &e.app,
        with(ask_paid("lo-block", "strategist-lo"), "privacy_class", json!("local_only")),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Local Only"), "{v}");
    assert_eq!(api.hits(), 0);

    let mock = local(&e.state, scored(0.4)).await;
    let body = with(
        with(ask("lo-stag"), "privacy_class", json!("local_only")),
        "budget",
        json!({ "stagnation_limit": 2 }),
    );
    for want in ["continue_local", "continue_local", "compact_and_retry"] {
        let (st, v) = step(&e.app, body.clone()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["decision"], want);
        assert!(v["reason"].as_str().unwrap().contains("Suggestion:"), "{v}");
    }
    assert_eq!(mock.hits(), 3);
}

#[tokio::test]
async fn agent_and_device_tokens_get_403() {
    let e = env();
    let mock = local(&e.state, scored(0.5)).await;
    let sid = e
        .state
        .db
        .create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native")
        .unwrap()
        .id;
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        ROOT,
        Some(json!({ "agent_id": "coder", "session_id": sid, "caps": ["tools.call"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let agent = v["token"].as_str().unwrap().to_string();
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        ROOT,
        Some(json!({ "name": "Phone", "scopes": ["read_approvals", "decide_approvals"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let phone = v["token"].as_str().unwrap().to_string();

    for tok in [&agent, &phone] {
        let (st, _) = call(&e.app, "POST", STEP, tok, Some(ask("auth-test"))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = call(&e.app, "GET", LEDGER, tok, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }
    assert_eq!(mock.hits(), 0);
}

#[tokio::test]
async fn an_unreadable_reply_has_no_score_and_never_converges() {
    let e = env();
    local(&e.state, reply("not valid json at all")).await;
    let (st, v) = step(&e.app, with(ask("malformed-s1"), "target_score", json!(0.0))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["entry"]["score"], Value::Null);
    assert_eq!(v["entry"]["score_source"], "unparseable_reply");
    assert_eq!(v["decision"], "continue_local");

    for bad in [
        r#"{"score":0.5,"extra":1}"#,
        r#"{"score":1.2}"#,
        r#"{"score":-0.1}"#,
        r#"{"score":0.7,"score":0.8}"#,
    ] {
        assert_eq!(parse_model_reply(bad).1, "unparseable_reply", "{bad}");
    }
}

#[tokio::test]
async fn the_token_limit_halts_the_session() {
    let e = env();
    let mut big = scored(0.4);
    big.usage = Some((4000, 1000));
    let mock = local(&e.state, big).await;
    let body = with(ask("tok-s1"), "budget", json!({ "max_total_tokens": 4000 }));
    let (st, v) = step(&e.app, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["cumulative_tokens"], 5000);
    assert_eq!(v["decision"], "halt_budget_exceeded");
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_question_that_does_not_fit_the_token_limit_is_not_sent() {
    let e = env();
    let mock = local(&e.state, scored(0.4)).await;
    let body = with(
        with(ask("fit-s1"), "prompt", json!("word ".repeat(600))),
        "budget",
        json!({ "max_total_tokens": 1500 }),
    );
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert!(v["reason"].as_str().unwrap().contains("Too few tokens left"), "{v}");
    assert_eq!(v["model_called"], false);
    assert_eq!(mock.hits(), 0);
    assert_eq!(step_rows(&e.state), 0);
    assert!(spend_rows(&e.state).is_empty());
}

#[tokio::test]
async fn the_answer_is_limited_to_what_is_left_and_unreported_use_stays_counted() {
    let e = env();
    let mut silent = scored(0.4);
    silent.usage = None;
    let mock = local(&e.state, silent).await;
    let body = with(ask("left-s1"), "budget", json!({ "max_total_tokens": 1500 }));
    let (st, v) = step(&e.app, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let max_tokens = mock.bodies.lock().unwrap()[0]["max_tokens"].as_u64().unwrap();
    assert!((512..1500).contains(&max_tokens), "max_tokens {max_tokens}");
    assert_eq!(v["entry"]["tokens_reserved"], 1500);
    assert_eq!(v["entry"]["tokens_used"], Value::Null);
    assert_eq!(v["entry"]["tokens_source"], "not_measured");
    assert_eq!(v["cumulative_tokens"], 1500);
    assert_eq!(v["cumulative_tokens_source"], "includes_reserved");
    assert_eq!(v["decision"], "halt_budget_exceeded");
}

#[tokio::test]
async fn a_failure_after_sending_keeps_the_reservation() {
    let e = env();
    let mut broken = scored(0.4);
    broken.status = 500;
    let api = paid(&e.state, "strategist-fails", 10.0, broken).await;
    let (st, v) = step(&e.app, ask_paid("fail-s1", "strategist-fails")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{v}");
    assert_eq!(v["sent"], true);
    let row = entries(&e.app, "fail-s1").await.remove(0);
    assert_eq!(row["status"], "failed");
    assert_eq!(row["decision"], "provider_error");
    assert_eq!(row["score"], Value::Null);
    assert_eq!(row["tokens_used"], Value::Null);
    assert!(row["cost_usd"].as_f64().unwrap() > 0.0, "{row}");
    assert_eq!(row["cost_confirmed"], false);
    assert_eq!(spend_rows(&e.state)[0].0, "unconfirmed");
    // Not a halt: the owner may try again.
    let (st, v) = step(&e.app, ask_paid("fail-s1", "strategist-fails")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{v}");
    assert_eq!(api.hits(), 2);
}

#[tokio::test]
async fn what_an_unreported_step_reserved_counts_at_the_next_one() {
    let e = env();
    let mut silent = scored(0.4);
    silent.usage = None;
    local(&e.state, silent).await;
    let (st, first) = step(&e.app, ask("held-s1")).await;
    assert_eq!(st, StatusCode::OK, "{first}");
    let (st, second) = step(&e.app, ask("held-s1")).await;
    assert_eq!(st, StatusCode::OK, "{second}");
    let reserved = |v: &Value| v["entry"]["tokens_reserved"].as_u64().unwrap();
    assert_eq!(
        second["cumulative_tokens"].as_u64().unwrap(),
        reserved(&first) + reserved(&second)
    );
}

#[tokio::test]
async fn a_step_whose_end_cannot_be_written_says_sent_and_is_not_called_running() {
    let e = env();
    let mock = local(&e.state, scored(0.4)).await;
    run_sql(
        &e.state,
        "CREATE TRIGGER no_end BEFORE UPDATE OF status ON strategist_step_trials
         BEGIN SELECT RAISE(ABORT, 'blocked'); END",
    );
    let (st, v) = step(&e.app, ask("unwritten-s1")).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert_eq!(v["sent"], true);
    let (st, v) = step(&e.app, ask("unwritten-s1")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Could not confirm how the last step ended"), "{v}");
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_new_session_refused_for_too_few_tokens_is_bounded_too() {
    let e = env();
    local(&e.state, scored(0.4)).await;
    let mut sql = String::new();
    for i in 0..MAX_SESSIONS {
        sql.push_str(&format!(
            "INSERT INTO strategist_step_sessions VALUES ('old-{i}', 12, 1000, 1.0, 3, 'api_ok', NULL, '2000', '2000-{i:05}');"
        ));
    }
    run_sql(&e.state, &sql);
    let body = with(ask("tiny-s1"), "budget", json!({ "max_total_tokens": 256 }));
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(
        number(&e.state, "SELECT COUNT(*) FROM strategist_step_sessions"),
        MAX_SESSIONS as f64
    );
}

#[tokio::test]
async fn a_declined_step_halts_the_session() {
    let e = env();
    let mut declined = reply("refused");
    declined.finish = Some("content_filter");
    let mock = local(&e.state, declined).await;
    let (st, v) = step(&e.app, ask("decline-s1")).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let row = entries(&e.app, "decline-s1").await.remove(0);
    assert_eq!(row["status"], "declined");
    assert_eq!(row["decision"], "halt_declined");
    assert_eq!(row["score"], Value::Null);
    let (st, v) = step(&e.app, ask("decline-s1")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_paid_model_needs_the_request_and_the_setting() {
    let e = env();
    let api = paid(&e.state, "strategist-allow", 1.0, scored(0.4)).await;
    for (i, (in_request, in_settings)) in [(false, false), (true, false), (false, true)]
        .into_iter()
        .enumerate()
    {
        e.state
            .db
            .set_setting("model_picker.allow_paid", &json!(in_settings), false)
            .unwrap();
        let body = with(
            ask_paid(&format!("allow-{i}"), "strategist-allow"),
            "allow_paid",
            json!(in_request),
        );
        let (st, v) = step(&e.app, body).await;
        assert_eq!(st, StatusCode::CONFLICT, "{in_request} {in_settings}: {v}");
        assert!(v["error"].as_str().unwrap().contains("paid model"), "{v}");
    }
    // The paid draft slot is held to the same rule.
    crate::spend::slots::set(&e.state.db, "draft", "openai", "strategist-allow", None, "owner").unwrap();
    let (st, v) = step(&e.app, ask("allow-slot")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(api.hits(), 0);
    assert_eq!(step_rows(&e.state), 0);
    assert!(spend_rows(&e.state).is_empty());

    allow_paid_setting(&e.state);
    let (st, v) = step(&e.app, with(ask("allow-slot"), "allow_paid", json!(true))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(api.hits(), 1);
}

#[tokio::test]
async fn the_run_dollar_limit_counts_for_the_whole_session() {
    let e = env();
    let mut silent = scored(0.4);
    silent.usage = None;
    // Each step reserves about $0.19; the gateway's run limit is $0.50.
    let api = paid(&e.state, "strategist-runcap", 80.0, silent).await;
    let body = ask_paid("runcap-s1", "strategist-runcap");
    let mut total = 0.0;
    for _ in 0..2 {
        let (st, v) = step(&e.app, body.clone()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        total = v["cumulative_cost_usd"].as_f64().unwrap();
    }
    let ledger = number(&e.state, "SELECT SUM(reserved_usd) FROM spend_ledger");
    assert!((total - ledger).abs() < 1e-9, "{total} != {ledger}");
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert_eq!(v["spend_refused"], "run_cap");
    assert_eq!(api.hits(), 2);
}

#[tokio::test]
async fn the_session_dollar_limit_counts_what_earlier_steps_hold() {
    let e = env();
    let mut silent = scored(0.4);
    silent.usage = None;
    let api = paid(&e.state, "strategist-usd", 10.0, silent).await;
    let body = with(
        ask_paid("usd-s1", "strategist-usd"),
        "budget",
        json!({ "max_total_cost_usd": 0.03 }),
    );
    let (st, v) = step(&e.app, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(api.hits(), 1);
    assert_eq!(step_rows(&e.state), 1);
}

#[tokio::test]
async fn the_run_step_limit_counts_for_the_whole_session() {
    let e = env();
    let mock = local(&e.state, scored(0.4)).await;
    let steps = crate::spend::DEFAULT_RUN_MAX_STEPS;
    for i in 1..=steps {
        let (st, v) = step(&e.app, ask("steps-s1")).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["halted"], i == steps, "step {i}: {v}");
    }
    let (st, v) = step(&e.app, ask("steps-s1")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(mock.hits(), steps as usize);
}

#[tokio::test]
async fn concurrent_steps_respect_max_trials_one() {
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 150;
    let mock = local(&e.state, slow).await;
    let body = with(ask("race-s1"), "budget", json!({ "max_trials": 1 }));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let (app, body) = (e.app.clone(), body.clone());
        handles.push(tokio::spawn(async move { step(&app, body).await }));
    }
    let mut ok = 0;
    for h in handles {
        let (st, v) = h.await.unwrap();
        match st {
            StatusCode::OK => ok += 1,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::CONFLICT => assert_eq!(v["sent"], false),
            other => panic!("unexpected status {other}: {v}"),
        }
    }
    assert_eq!(ok, 1);
    assert_eq!(mock.hits(), 1);
}

/// Real threads. The stand-in for a paid provider is set per thread, so every
/// worker gets it.
#[test]
fn concurrent_paid_steps_cannot_pass_the_session_dollar_limit() {
    const MODEL: &str = "strategist-concurrent-usd";
    // The stand-in runs on a runtime of its own, so that its address is known
    // before the workers that send to it start.
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let mut slow = scored(0.4);
    slow.delay_ms = 500;
    let mock = server.block_on(stand_in(slow));
    let base = mock.base.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(move || crate::providers::set_test_base_url(MODEL, Some(base.clone())))
        .build()
        .unwrap();

    let e = env();
    price(&e.state, "openai", MODEL, 10.0);
    allow_paid_setting(&e.state);
    let body = with(
        ask_paid("race-usd-s1", MODEL),
        "budget",
        json!({ "max_total_cost_usd": 0.03 }),
    );
    let barrier = std::sync::Barrier::new(4);
    let answers: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    crate::providers::set_test_base_url(MODEL, Some(mock.base.clone()));
                    barrier.wait();
                    runtime.block_on(step(&e.app, body.clone()))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let ok = answers.iter().filter(|(st, _)| *st == StatusCode::OK).count();
    assert_eq!(ok, 1, "{answers:?}");
    // One that came while the first ran is told so; one that came after it
    // ended, on a slow machine, meets the dollar limit. Neither sends.
    for (st, v) in answers.iter().filter(|(st, _)| *st != StatusCode::OK) {
        match *st {
            StatusCode::CONFLICT => {
                assert!(v["error"].as_str().unwrap().contains("still running"), "{v}")
            }
            StatusCode::PAYMENT_REQUIRED => assert_eq!(v["sent"], false, "{v}"),
            other => panic!("unexpected status {other}: {v}"),
        }
    }
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn the_gateway_lock_setting_applies_and_is_not_kept_by_the_session() {
    let e = env();
    let api = paid(&e.state, "strategist-lock", 1.0, scored(0.4)).await;
    let mock = local(&e.state, scored(0.4)).await;
    lock(&e.state, true);
    let (st, v) = step(&e.app, ask_paid("lock-s1", "strategist-lock")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Local Only"), "{v}");
    let (st, v) = step(&e.app, ask("lock-s1")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(mock.hits(), 1);
    assert_eq!(api.hits(), 0);

    lock(&e.state, false);
    let (st, v) = step(&e.app, ask_paid("lock-s1", "strategist-lock")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(api.hits(), 1);
}

#[tokio::test]
async fn the_class_of_the_chat_with_the_same_id_applies() {
    let e = env();
    let api = paid(&e.state, "strategist-chat", 1.0, scored(0.4)).await;
    for class in ["local_only", "fleet"] {
        let sid = e
            .state
            .db
            .create_session("c", class, "qwen3", "ollama", "Auto", "Standard", "native")
            .unwrap()
            .id;
        let (st, v) = step(&e.app, ask_paid(&sid, "strategist-chat")).await;
        assert_eq!(st, StatusCode::CONFLICT, "{class}: {v}");
    }
    assert_eq!(api.hits(), 0);
    assert!(spend_rows(&e.state).is_empty());
}

#[tokio::test]
async fn a_class_that_became_stricter_before_sending_stops_the_step() {
    let e = env();
    let api = paid(&e.state, "strategist-late", 1.0, scored(0.4)).await;
    let chat = e
        .state
        .db
        .create_session("c", "api_ok", "qwen3", "ollama", "Auto", "Standard", "native")
        .unwrap()
        .id;
    let changes: [(&str, Box<dyn FnOnce(&AppState) + Send>); 3] = [
        (
            chat.as_str(),
            Box::new({
                let chat = chat.clone();
                move |s: &AppState| run_sql(s, &format!("UPDATE sessions SET privacy_class = 'local_only' WHERE id = '{chat}'"))
            }),
        ),
        (
            "late-row",
            Box::new(|s: &AppState| {
                run_sql(s, "UPDATE strategist_step_sessions SET privacy_class = 'fleet' WHERE session_id = 'late-row'")
            }),
        ),
        ("late-lock", Box::new(|s: &AppState| lock(s, true))),
    ];
    for (sid, change) in changes {
        let state = e.state.clone();
        BEFORE_SEND
            .lock()
            .unwrap()
            .push((sid.to_string(), Box::new(move || change(&state))));
        let (st, v) = step(&e.app, ask_paid(sid, "strategist-late")).await;
        assert_eq!(st, StatusCode::CONFLICT, "{sid}: {v}");
        assert!(v["error"].as_str().unwrap().contains("became stricter"), "{v}");
        assert_eq!(v["sent"], false);
    }
    assert_eq!(api.hits(), 0);
    assert_eq!(step_rows(&e.state), 0);
    let rows = spend_rows(&e.state);
    assert_eq!(rows.len(), 3);
    for (status, actual, source) in rows {
        assert_eq!((status.as_str(), actual, source.as_deref()), ("settled", Some(0.0), Some("not sent")));
    }
}

#[tokio::test]
async fn a_model_file_that_failed_its_check_is_not_used() {
    let e = env();
    let mock = local(&e.state, scored(0.4)).await;
    let now = Utc::now().to_rfc3339();
    e.state
        .db
        .upsert_model_file(&crate::db::model_files::ModelFileRecord {
            path: "missing/blocked.gguf".into(),
            file_name: "blocked.gguf".into(),
            size: 1,
            mtime_unix: 1,
            sha256: "00".into(),
            gguf_version: None,
            status: "mismatch".into(),
            expected_sha256: None,
            first_seen: now.clone(),
            last_checked: now,
            detail: "test".into(),
        })
        .unwrap();
    let body = with(with(ask("gate-s1"), "provider", json!("ollama")), "model_id", json!("blocked"));
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["type"], "model_integrity");
    assert_eq!(mock.hits(), 0);
    assert_eq!(step_rows(&e.state), 0);
}

#[tokio::test]
async fn a_plain_refusal_reaches_the_owner_as_it_is() {
    let e = env();
    price(&e.state, "qwen", "strategist-nokey", 1.0);
    allow_paid_setting(&e.state);
    let body = with(ask_paid("nokey-s1", "strategist-nokey"), "provider", json!("qwen"));
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("API key not configured"), "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(step_rows(&e.state), 0);
    assert_eq!(spend_rows(&e.state)[0].2.as_deref(), Some("not sent"));
}

#[tokio::test]
async fn requests_are_typed_and_answers_do_not_repeat_them() {
    let e = env();
    local(&e.state, scored(0.4)).await;
    let marker = "zzz_not_echoed";
    for body in [
        with(ask("typed-s1"), "budget", json!({ marker: 1 })),
        with(ask("typed-s1"), marker, json!(1)),
    ] {
        let (st, v) = step(&e.app, body).await;
        assert!(st.is_client_error(), "{v}");
        assert_eq!(v["sent"], false, "{v}");
        assert!(!v.to_string().contains(marker), "{v}");
    }
    let (st, v) = send(&e.app, "POST", STEP, ROOT, None, Some(format!("{{{marker}"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(!v.to_string().contains(marker), "{v}");

    let (st, v) = call(&e.app, "GET", &format!("{LEDGER}?{marker}=1"), ROOT, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(!v.to_string().contains(marker), "{v}");

    let long = "p".repeat(500);
    let body = with(with(ask("typed-s2"), "provider", json!(long)), "model_id", json!("m"));
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().len() < 200, "{v}");
}

#[tokio::test]
async fn a_budget_field_left_out_keeps_the_sessions_value() {
    let e = env();
    local(&e.state, scored(0.4)).await;
    for budget in [json!({ "max_trials": 3 }), json!({ "max_total_tokens": 50_000 }), json!({})] {
        let (st, v) = step(&e.app, with(ask("part-s1"), "budget", budget.clone())).await;
        assert_eq!(st, StatusCode::OK, "{budget}: {v}");
    }
    assert_eq!(
        number(&e.state, "SELECT max_trials FROM strategist_step_sessions"),
        3.0
    );
}

#[tokio::test]
async fn the_list_is_newest_first_and_the_tables_are_bounded() {
    let e = env();
    local(&e.state, scored(0.4)).await;
    let mut sql = String::new();
    for i in 0..MAX_SESSIONS {
        sql.push_str(&format!(
            "INSERT INTO strategist_step_sessions VALUES ('old-{i}', 12, 1000, 1.0, 3, 'api_ok', NULL, '2000', '2000-{i:05}');"
        ));
    }
    // The longest unused session still has a running step.
    sql.push_str(
        "INSERT INTO strategist_step_trials (trial_id, session_id, strategist_model, provider, status, score_source, tokens_reserved, reason, created_at)
         VALUES ('running', 'old-0', 'm', 'ollama', 'in_flight', 'in_flight', 1, 'running', '2000');
         INSERT INTO strategist_step_trials (trial_id, session_id, strategist_model, provider, status, score_source, tokens_reserved, reason, created_at)
         VALUES ('finished', 'old-1', 'm', 'ollama', 'done', 'x', 1, 'done', '2000');",
    );
    run_sql(&e.state, &sql);

    let mut ids = Vec::new();
    for _ in 0..2 {
        let (st, v) = step(&e.app, ask("new-s1")).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        ids.push(v["entry"]["trial_id"].clone());
    }
    let count = |id: &str| {
        number(&e.state, &format!("SELECT COUNT(*) FROM strategist_step_sessions WHERE session_id = '{id}'"))
    };
    assert_eq!(number(&e.state, "SELECT COUNT(*) FROM strategist_step_sessions"), MAX_SESSIONS as f64);
    assert_eq!(count("old-0"), 1.0, "a running session was dropped");
    assert_eq!(count("old-1"), 0.0);
    assert_eq!(number(&e.state, "SELECT COUNT(*) FROM strategist_step_trials WHERE trial_id = 'finished'"), 0.0);

    let (_, v) = call(&e.app, "GET", LEDGER, ROOT, None).await;
    assert_eq!(v["entries"][0]["trial_id"], ids[1]);
    assert_eq!(v["entries"][1]["trial_id"], ids[0]);
}

fn insert_running(state: &AppState, trial: &str) {
    run_sql(
        state,
        &format!(
            "INSERT INTO strategist_step_trials (trial_id, session_id, strategist_model, provider, status, score_source, tokens_reserved, reason, created_at)
             VALUES ('{trial}', 'guard-s1', 'm', 'ollama', 'in_flight', 'in_flight', 40, 'running', '2000')"
        ),
    );
}

#[test]
fn a_dropped_step_is_removed_if_unsent_and_kept_if_sent() {
    let e = env();
    insert_running(&e.state, "unsent");
    drop(StepGuard::new(e.state.db.clone(), "unsent".into()));
    assert_eq!(step_rows(&e.state), 0);

    insert_running(&e.state, "sent");
    let mut guard = StepGuard::new(e.state.db.clone(), "sent".into());
    guard.sent = true;
    guard.tokens = Some(33);
    drop(guard);
    let row = e
        .state
        .db
        .with_conn(|c| Ok(load_ledger(c, None, Some("sent"))?))
        .unwrap()
        .remove(0);
    assert_eq!(row.status, "cancelled");
    assert_eq!(row.decision, Some(StrategistAction::Cancelled));
    assert_eq!(row.tokens_used, Some(33));
    assert_eq!(row.score, None);
}

#[test]
fn dropping_a_step_never_panics() {
    let e = env();
    let db = e.state.db.clone();
    let broken = std::thread::spawn(move || {
        let _ = db.with_conn(|_| -> anyhow::Result<()> { panic!("leave the database lock unusable") });
    });
    assert!(broken.join().is_err());
    drop(StepGuard::new(e.state.db.clone(), "unsent".into()));
    let mut guard = StepGuard::new(e.state.db.clone(), "sent".into());
    guard.sent = true;
    drop(guard);
}

#[tokio::test]
async fn a_step_left_running_by_a_stopped_gateway_is_marked_at_the_next_start() {
    let e = env();
    insert_running(&e.state, "left-over");
    run_sql(
        &e.state,
        "UPDATE strategist_step_trials SET ledger_run_id = 'run_left';
         INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, status, created_at)
         VALUES ('spend_left', 'run_left', 'owner', 'openai', 'm', 1, 0.25, 'reserved', '2000')",
    );
    // Another open of the database, as a second process does, changes nothing.
    let (state2, app2) = open_env(e.dir.path());
    let row = entries(&app2, "guard-s1").await.remove(0);
    assert_eq!(row["status"], "in_flight");

    assert_eq!(fail_interrupted_steps(&state2.db).unwrap(), 1);
    let row = entries(&app2, "guard-s1").await.remove(0);
    assert_eq!(row["status"], "cancelled");
    assert_eq!(row["score_source"], "interrupted");
    assert!(row["reason"].as_str().unwrap().contains("may have been billed"), "{row}");
    assert_eq!(row["cost_usd"], 0.25);
    assert_eq!(row["cost_confirmed"], false);
}

async fn stop(app: &Router, id: &str) -> (StatusCode, Value) {
    call(app, "POST", &format!("/api/stops/{id}"), ROOT, None).await
}

#[tokio::test]
async fn stopping_a_sent_step_keeps_what_was_reserved() {
    const ID: &str = "0123456789abcdef0123456789abcde1";
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 60_000;
    let api = paid(&e.state, "strategist-stop", 10.0, slow).await;
    let app = e.app.clone();
    let body = ask_paid("stop-s1", "strategist-stop").to_string();
    let running = tokio::spawn(async move { send(&app, "POST", STEP, ROOT, Some(ID), Some(body)).await });
    until(|| api.hits() == 1).await;
    let (st, v) = stop(&e.app, ID).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, v) = running.await.unwrap();
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["stopped"], true);

    let row = entries(&e.app, "stop-s1").await.remove(0);
    assert_eq!(row["status"], "cancelled");
    assert_eq!(row["score"], Value::Null);
    assert_eq!(row["tokens_used"], Value::Null);
    assert!(row["cost_usd"].as_f64().unwrap() > 0.0, "{row}");
    assert_eq!(spend_rows(&e.state)[0].0, "unconfirmed");
}

#[tokio::test]
async fn stopping_before_anything_was_sent_costs_nothing() {
    const ID: &str = "0123456789abcdef0123456789abcde2";
    let e = env();
    let mut silent = scored(0.4);
    silent.hang_show = true;
    let mock = local(&e.state, silent).await;
    let app = e.app.clone();
    let body = ask("stop-s2").to_string();
    let running = tokio::spawn(async move { send(&app, "POST", STEP, ROOT, Some(ID), Some(body)).await });
    until(|| mock.shows.load(Ordering::SeqCst) == 1).await;
    stop(&e.app, ID).await;
    let (st, v) = running.await.unwrap();
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    // The Stop ended it, not the engine's question running out of time.
    assert_eq!(v["stopped"], true, "{v}");
    assert_eq!(mock.hits(), 0);
    assert_eq!(step_rows(&e.state), 0);
    let rows = spend_rows(&e.state);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].1, rows[0].2.as_deref()), (Some(0.0), Some("not sent")));
}

#[tokio::test]
async fn fleet_and_self_hosted_block_paid_and_a_class_is_never_loosened() {
    let e = env();
    let api = paid(&e.state, "strategist-priv", 1.0, scored(0.9)).await;
    for class in ["fleet", "self_hosted"] {
        let body = with(
            ask_paid(&format!("priv-{class}"), "strategist-priv"),
            "privacy_class",
            json!(class),
        );
        let (st, v) = step(&e.app, body).await;
        assert_eq!(st, StatusCode::CONFLICT, "{class}: {v}");
    }
    local(&e.state, scored(0.4)).await;
    let (st, v) = step(&e.app, with(ask("mono"), "privacy_class", json!("local_only"))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let body = with(ask_paid("mono", "strategist-priv"), "privacy_class", json!("api_ok"));
    let (st, v) = step(&e.app, body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(api.hits(), 0);
}

#[tokio::test]
async fn a_sub_half_cent_cost_is_not_rounded_away() {
    let e = env();
    let mut small = scored(0.4);
    small.usage = Some((10, 5));
    paid(&e.state, "strategist-micro", 1.0, small).await;
    let (st, v) = step(&e.app, ask_paid("micro-s1", "strategist-micro")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let cost = v["entry"]["cost_usd"].as_f64().unwrap();
    assert!(cost > 0.0 && cost < 0.00005, "got {cost}");
    assert_eq!(v["entry"]["cost_confirmed"], true);
}

#[test]
fn what_is_suggested_after_a_step() {
    let budget = StrategistHardBudget {
        max_trials: 10,
        max_total_tokens: 10_000,
        max_total_cost_usd: 1.0,
        stagnation_limit: 3,
    };
    let next = |prior: &[Option<f64>], score: Option<f64>, source: &str, target: f64, tests: bool, restricted: bool| {
        decide_next(&budget, prior, 4, 400, 0.01, score, source, target, tests, restricted).0
    };
    let rising = [Some(0.2), Some(0.5), Some(0.8)];
    assert_eq!(next(&rising, Some(0.7), "model_stated", 0.95, false, false), StrategistAction::ContinueLocal);
    assert_eq!(next(&rising, None, "sandbox_not_verified", 0.0, true, false), StrategistAction::HaltNotVerified);
    assert_eq!(next(&[], Some(0.0), "sandbox_failed", 0.0, true, false), StrategistAction::ContinueLocal);
    assert_eq!(next(&[], Some(1.0), "sandbox_passed", 0.9, true, false), StrategistAction::HaltConverged);
    let flat = [Some(0.4), Some(0.4), Some(0.4)];
    assert_eq!(next(&flat, Some(0.4), "model_stated", 0.9, false, true), StrategistAction::CompactAndRetry);
    assert_eq!(next(&flat, Some(0.4), "model_stated", 0.9, false, false), StrategistAction::EscalateFrontier);
}

#[tokio::test]
async fn invalid_session_id_provider_and_model_are_refused() {
    let e = env();
    for bad in [" lead", "trail ", "has space", "zero\u{200b}width", "ctl\nchar"] {
        let (st, v) = step(&e.app, ask(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad:?}: {v}");
    }
    for (provider, model) in [
        ("local_builtin", "builtin"),
        ("OpenAI", "gpt-4o"),
        ("unknown_prov", "m"),
        ("ollama", "   "),
        ("ollama", "bad\nmodel"),
    ] {
        let body = with(with(ask("bad-pm"), "provider", json!(provider)), "model_id", json!(model));
        let (st, v) = step(&e.app, body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{provider:?} {model:?}: {v}");
    }
}

#[tokio::test]
async fn a_server_address_on_a_named_provider_is_refused() {
    let e = env();
    let mock = stand_in(scored(0.5)).await;
    for body in [
        json!({ "session_id": "named-provider-endpoint", "prompt": "test", "target_score": 0.9,
                "provider": "deepseek", "model_id": "deepseek-chat", "endpoint": mock.base }),
        json!({ "session_id": "compat-no-ep", "prompt": "test", "target_score": 0.9,
                "provider": "openai_compat", "model_id": "custom" }),
    ] {
        let (st, v) = step(&e.app, body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["sent"], false);
    }
    assert_eq!(mock.hits(), 0);
}

#[tokio::test]
async fn the_draft_slot_is_held_to_the_same_address_rules() {
    let e = env();
    let mock = stand_in(scored(0.5)).await;
    for (provider, model, endpoint) in [
        ("deepseek", "deepseek-chat", Some(mock.base.clone())),
        ("openai_compat", "custom-model", None),
    ] {
        // Written directly, past the slot API's own checks.
        e.state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO utility_slots (slot, provider, model_id, endpoint, updated_at, updated_by)
                     VALUES ('draft', ?1, ?2, ?3, '2000', 'owner')",
                    params![provider, model, endpoint],
                )?;
                Ok(())
            })
            .unwrap();
        let (st, v) = step(&e.app, ask("draft-ep")).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    }
    assert_eq!(mock.hits(), 0);
}

const ADD: &str = "```python\ndef add(a, b):\n    return a + b\n```";

fn ask_code(sid: &str) -> Value {
    with(ask(sid), "test_code", json!("assert add(2, 3) == 5"))
}

#[tokio::test]
async fn code_that_cannot_run_in_a_sandbox_halts_without_a_score() {
    let e = env();
    let mock = local(&e.state, reply(ADD)).await;
    crate::sandbox::set_tier_override_for_test(Some(crate::sandbox::fallback_tier_for_test()));
    let answer = step(&e.app, ask_code("nosandbox-s1")).await;
    crate::sandbox::set_tier_override_for_test(None);
    let (st, v) = answer;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["entry"]["score"], Value::Null);
    assert_eq!(v["entry"]["score_source"], "sandbox_not_verified");
    assert_eq!(v["decision"], "halt_not_verified");
    let (st, v) = step(&e.app, ask_code("nosandbox-s1")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn code_is_checked_by_running_it_in_the_sandbox() {
    const NAME: &str = "code_is_checked_by_running_it_in_the_sandbox";
    if !crate::sandbox::real_sandbox_or_skip(NAME) {
        return;
    }
    // A sandbox without a Python interpreter runs nothing.
    let probe = code_verify::verify_python_code("x = 1", "assert x == 1").await;
    if probe.verdict != Verdict::Passed {
        assert!(
            !(cfg!(unix) && crate::sandbox::sandbox_required_for_test()),
            "python did not run in the sandbox: {}",
            probe.message
        );
        eprintln!("SKIPPED: {NAME}: {}", probe.message);
        return;
    }
    let e = env();
    local(&e.state, reply(ADD)).await;
    let (st, v) = step(&e.app, ask_code("sandbox-pass")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["entry"]["score_source"], "sandbox_passed");
    assert_eq!(v["decision"], "halt_converged");

    local(&e.state, reply(&ADD.replace("a + b", "a - b"))).await;
    let (st, v) = step(&e.app, ask_code("sandbox-fail")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["entry"]["score_source"], "sandbox_failed");
    assert_eq!(v["entry"]["score"], 0.0);
    assert_eq!(v["decision"], "continue_local");
}
