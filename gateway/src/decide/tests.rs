//! Decision lane tests (#28). Every model is a loopback mock that counts
//! requests; no real provider is ever called. Refusals are checked as
//! "nothing sent": every mock that could have been reached reads 0.

use super::*;
use crate::api::{build_router, AppState};
use crate::db::Database;
use crate::principal::{AgentPrincipal, DevicePrincipal, DeviceScope, Lineage, OwnerPrincipal, Principal};
use crate::router::TaskType;
use axum::body::Body;
use axum::http::Request;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootDECIDEtoken0123456789abcdef012345678";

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
    let vault = crate::providers::SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    // A paid key is present, so only the lane's own rules keep it unused.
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
    let app = build_router(state.clone());
    Env { _dir: dir, state, app }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// OpenAI-style mock: counts requests and answers `reply` as the content.
async fn mock(reply: &str) -> (String, Arc<AtomicUsize>) {
    let body = json!({
        "choices": [ { "message": { "role": "assistant", "content": reply } } ],
        "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
    })
    .to_string();
    mock_http(Some("200 OK"), body).await
}

/// Raw mock: answers `status` with `body`, or never answers when `None`.
async fn mock_http(status: Option<&'static str>, body: String) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let reply = body;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let hits = hits_bg.clone();
            let reply = reply.clone();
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
                let Some(status) = status else {
                    // Hang: hold the socket open without answering.
                    tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                    return;
                };
                let body = reply;
                let resp = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{}/v1", addr), hits)
}

/// A loopback address where nothing listens.
async fn dead_endpoint() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    format!("http://{}/v1", addr)
}

/// Every other model the lane could fall back to: the draft and improve
/// slots and a paid model, each a counting mock.
struct Others {
    draft: Arc<AtomicUsize>,
    improve: Arc<AtomicUsize>,
    paid: Arc<AtomicUsize>,
}

impl Others {
    fn total(&self) -> usize {
        self.draft.load(Ordering::SeqCst) + self.improve.load(Ordering::SeqCst) + self.paid.load(Ordering::SeqCst)
    }
}

async fn others(e: &Env, paid_model: &str) -> Others {
    let (d, draft) = mock(r#"{"value":"general","p_null":0.0}"#).await;
    let (i, improve) = mock(r#"{"value":"general","p_null":0.0}"#).await;
    crate::spend::slots::set(&e.state.db, "draft", "ollama", "qwen3", Some(&d), "owner").unwrap();
    crate::spend::slots::set(&e.state.db, "improve", "ollama", "qwen3", Some(&i), "owner").unwrap();
    let (p, paid) = mock(r#"{"value":"general","p_null":0.0}"#).await;
    crate::providers::set_test_base_url(paid_model, Some(p));
    crate::spend::prices::upsert(
        &e.state.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: paid_model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 2.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    Others { draft, improve, paid }
}

async fn set_decide(e: &Env, reply: &str) -> Arc<AtomicUsize> {
    let (base, hits) = mock(reply).await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&base), "owner").unwrap();
    hits
}

/// Write a slot row directly, as an older or edited database might hold it
/// (`slots::set` would refuse these).
fn force_decide_slot(e: &Env, provider: &str, endpoint: Option<&str>) {
    e.state
        .db
        .with_conn(|c| {
            Ok(c.execute(
                "INSERT OR REPLACE INTO utility_slots (slot, provider, model_id, endpoint, updated_at, updated_by) VALUES ('decide', ?1, 'm', ?2, 'now', 'owner')",
                params![provider, endpoint],
            )?)
        })
        .unwrap();
}

fn decision_rows(e: &Env) -> usize {
    e.state.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM decisions", [], |r| r.get::<_, i64>(0))?)).unwrap() as usize
}

fn choice(input: &str, labels: &[&str]) -> Value {
    json!({ "input": input, "choice": { "labels": labels } })
}

// ---------------------------------------------------------------------------
// Request schema
// ---------------------------------------------------------------------------

#[test]
fn request_schema_is_checked() {
    assert!(parse_request(&choice("x", &["a", "b"])).is_ok());
    assert!(parse_request(&json!({ "input": "x", "extract": { "fields": { "name": "string", "age": "number", "ok": "bool" } } })).is_ok());
    for bad in [
        json!({ "input": "x" }),
        json!({ "input": "x", "choice": { "labels": ["a", "b"] }, "extract": { "fields": { "a": "string" } } }),
        json!({ "input": "", "choice": { "labels": ["a", "b"] } }),
        json!({ "input": "x", "choice": { "labels": ["a"] } }),
        json!({ "input": "x", "choice": { "labels": ["a", "a"] } }),
        json!({ "input": "x", "choice": { "labels": ["a", " b"] } }),
        json!({ "input": "x", "choice": { "labels": ["a", 1] } }),
        json!({ "input": "x", "choice": { "labels": ["a", "b"], "extra": 1 } }),
        json!({ "input": "x", "extract": { "fields": {} } }),
        json!({ "input": "x", "extract": { "fields": { "a": "date" } } }),
        json!({ "input": "x", "extract": { "fields": { "a b": "string" } } }),
        json!({ "input": "x", "choice": { "labels": ["a", "b"] }, "provider": "openai" }),
        json!({ "input": "x".repeat(MAX_INPUT_CHARS + 1), "choice": { "labels": ["a", "b"] } }),
    ] {
        assert!(parse_request(&bad).is_err(), "{bad}");
    }
}

// ---------------------------------------------------------------------------
// Reply rules
// ---------------------------------------------------------------------------

fn colors() -> Schema {
    Schema::choice(&["red", "green"]).unwrap()
}

fn person() -> Schema {
    parse_request(&json!({ "input": "x", "extract": { "fields": { "name": "string", "age": "number", "ok": "bool" } } })).unwrap().1
}

#[test]
fn a_well_formed_reply_answers() {
    let p = parse_reply(r#"{"value":"red","p_null":0.2}"#, &colors());
    assert_eq!(p, Parsed { candidate: Some(json!("red")), p_null: Some(0.2), abstain: None });
    // One surrounding code fence is only syntax.
    let p = parse_reply("```json\n{\"value\":\"green\",\"p_null\":0}\n```", &colors());
    assert_eq!(p.abstain, None);
    assert_eq!(p.candidate, Some(json!("green")));
    // Exactly 0.5 still answers; above it abstains.
    assert_eq!(parse_reply(r#"{"value":"red","p_null":0.5}"#, &colors()).abstain, None);
    let p = parse_reply(r#"{"value":"red","p_null":0.51}"#, &colors());
    assert_eq!(p.abstain, Some("unsure"));
    assert_eq!(p.candidate, Some(json!("red")), "kept for labelling, not returned");
    let p = parse_reply(r#"{"value":{"name":"Ann","age":41,"ok":true},"p_null":0.1}"#, &person());
    assert_eq!(p.abstain, None);
}

#[test]
fn malformed_replies_abstain() {
    let c = colors();
    for (reply, reason) in [
        ("red", "not_json"),
        ("Sure! {\"value\":\"red\",\"p_null\":0.1}", "not_json"),
        (r#"{"value":"red","p_null":0.1,"value":"green"}"#, "not_json"),
        (r#"["red", 0.1]"#, "not_an_object"),
        (r#"{"value":"red","p_null":0.1,"approve":true}"#, "extra_keys"),
        (r#"{"value":"blue","p_null":0.1}"#, "unknown_label"),
        (r#"{"value":"Red","p_null":0.1}"#, "unknown_label"),
        (r#"{"value":1,"p_null":0.1}"#, "wrong_type"),
        (r#"{"value":null,"p_null":0.1}"#, "model_said_null"),
        (r#"{"p_null":0.1}"#, "missing_value"),
        (r#"{"value":"red"}"#, "missing_p_null"),
        (r#"{"value":"red","p_null":null}"#, "bad_p_null"),
        (r#"{"value":"red","p_null":"0.1"}"#, "bad_p_null"),
        (r#"{"value":"red","p_null":1.5}"#, "bad_p_null"),
        (r#"{"value":"red","p_null":-0.1}"#, "bad_p_null"),
        (r#"{"value":"red","p_null":1e999}"#, "not_json"),
    ] {
        let p = parse_reply(reply, &c);
        assert_eq!(p.abstain, Some(reason), "{reply}: {p:?}");
        assert_eq!(p.candidate, None, "{reply}");
    }
    let s = person();
    for (reply, reason) in [
        (r#"{"value":{"name":"Ann","age":41},"p_null":0.1}"#, "missing_field"),
        (r#"{"value":{"name":"Ann","age":41,"ok":true,"extra":1},"p_null":0.1}"#, "extra_field"),
        (r#"{"value":{"name":"Ann","age":"41","ok":true},"p_null":0.1}"#, "wrong_type"),
        (r#"{"value":{"name":"Ann","age":41,"ok":"yes"},"p_null":0.1}"#, "wrong_type"),
        (r#"{"value":{"name":null,"age":41,"ok":true},"p_null":0.1}"#, "wrong_type"),
        (r#"{"value":"Ann","p_null":0.1}"#, "wrong_type"),
    ] {
        assert_eq!(parse_reply(reply, &s).abstain, Some(reason), "{reply}");
    }
}

// ---------------------------------------------------------------------------
// Slot rules and migration
// ---------------------------------------------------------------------------

#[test]
fn decide_slot_must_be_a_local_engine_on_a_local_address() {
    let e = env();
    let db = &e.state.db;
    assert!(crate::spend::slots::set(db, "decide", "ollama", "q", Some("http://127.0.0.1:11434/v1"), "owner").is_ok());
    assert!(crate::spend::slots::set(db, "decide", "llamacpp", "q", Some("http://192.168.1.20:8080/v1"), "owner").is_err());
    assert!(crate::spend::slots::set(db, "decide", "llamacpp", "q", Some("http://localhost:8080/v1"), "owner").is_ok());
    for (p, ep) in [
        ("local_builtin", None),
        ("openai", None),
        ("claude", None),
        ("openai_compat", Some("http://127.0.0.1:8000/v1")),
        ("ollama", Some("https://api.example.com/v1")),
        ("ollama", Some("http://100.64.0.1:11434/v1")),
    ] {
        assert!(crate::spend::slots::set(db, "decide", p, "q", ep, "owner").is_err(), "{p} {ep:?}");
        assert!(crate::spend::slots::local_only_target_for(FEATURE, p, ep).is_err(), "{p} {ep:?}");
    }
}

#[test]
fn old_slot_table_is_rebuilt_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE utility_slots (
                slot TEXT PRIMARY KEY CHECK (slot IN ('draft', 'improve')),
                provider TEXT NOT NULL, model_id TEXT NOT NULL, endpoint TEXT,
                updated_at TEXT NOT NULL, updated_by TEXT NOT NULL);
             INSERT INTO utility_slots VALUES ('draft', 'ollama', 'd', NULL, 't', 'owner');
             INSERT INTO utility_slots VALUES ('improve', 'ollama', 'i', 'http://127.0.0.1:11434/v1', 't', 'owner');",
        )
        .unwrap();
        assert!(c.execute("INSERT INTO utility_slots VALUES ('decide', 'ollama', 'x', NULL, 't', 'o')", []).is_err());
    }
    let db = Database::open(&path).unwrap();
    let draft = crate::spend::slots::get(&db, "draft").unwrap().unwrap();
    assert_eq!((draft.model_id.as_str(), draft.updated_by.as_str()), ("d", "owner"));
    let improve = crate::spend::slots::get(&db, "improve").unwrap().unwrap();
    assert_eq!(improve.endpoint.as_deref(), Some("http://127.0.0.1:11434/v1"));
    crate::spend::slots::set(&db, "decide", "ollama", "q", None, "owner").unwrap();
    // The CHECK still refuses unknown slots.
    let bad = db.with_conn(|c| Ok(c.execute("INSERT INTO utility_slots VALUES ('bogus', 'ollama', 'x', NULL, 't', 'o')", [])?));
    assert!(bad.is_err());
    drop(db);
    // Opening again is a no-op and keeps every row.
    let db = Database::open(&path).unwrap();
    assert_eq!(crate::spend::slots::list(&db).unwrap().len(), 3);
    let leftovers = db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'utility_slots_new'", [], |r| r.get::<_, i64>(0))?))
        .unwrap();
    assert_eq!(leftovers, 0);
}

// ---------------------------------------------------------------------------
// The call
// ---------------------------------------------------------------------------

#[tokio::test]
async fn answers_from_the_local_slot_and_stores_no_text() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"bug","p_null":0.2}"#).await;
    let input = "the save button crashes the app when clicked twice";
    let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice(input, &["bug", "feature", "question"]))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["value"], "bug");
    assert_eq!(v["p_null"], 0.2);
    assert_eq!(v["abstained"], false);
    assert_eq!(v["p_source"], "model-stated");
    assert_eq!(v["model"], "qwen3");
    assert!(v["latency_ms"].is_u64());
    assert!(v["id"].as_str().unwrap().starts_with("dec_"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // The row has a hash of the input and never the text.
    let dump: String = e
        .state
        .db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT input_sha256 || '|' || schema_json || '|' || COALESCE(value_json,'') || '|' || COALESCE(candidate_json,'') || '|' || caller || '|' || source FROM decisions",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(dump.starts_with(&input_hash(input)), "{dump}");
    assert!(!dump.contains("crashes"), "{dump}");
    assert!(dump.ends_with("|owner|api"), "{dump}");
    // Free destination: nothing counted against a paid cap.
    assert_eq!(crate::spend::provider_spent(&e.state.db, "openai").unwrap(), 0.0);

    // Extract.
    let hits = set_decide(&e, r#"{"value":{"name":"Ann","age":41},"p_null":0.05}"#).await;
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/decide",
        ROOT,
        Some(json!({ "input": "Ann is 41.", "extract": { "fields": { "name": "string", "age": "number" } } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["value"], json!({ "name": "Ann", "age": 41 }));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn bad_replies_abstain_through_the_api() {
    let e = env();
    for reply in [
        "bug",
        r#"{"value":"crash","p_null":0.1}"#,
        r#"{"value":"bug"}"#,
        r#"{"value":"bug","p_null":2}"#,
        r#"{"value":"bug","p_null":0.9}"#,
        r#"{"value":"bug","p_null":0.1,"approve":true}"#,
    ] {
        let hits = set_decide(&e, reply).await;
        let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("x", &["bug", "feature"]))).await;
        assert_eq!(st, StatusCode::OK, "{reply}: {v}");
        assert_eq!(v["abstained"], true, "{reply}: {v}");
        assert!(v["value"].is_null(), "{reply}: {v}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn refusals_send_nothing_anywhere() {
    let e = env();
    let o = others(&e, "decidetest-refuse").await;
    let body = choice("hello", &["a", "b"]);
    // No slot.
    let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(body.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["sent"], false);
    // Slots an older or edited database could hold.
    for (provider, ep) in [
        ("local_builtin", None),
        ("openai", None),
        ("openai_compat", Some("http://127.0.0.1:9/v1")),
        ("openai_compat", Some("https://api.example.com/v1")),
        ("ollama", Some("https://api.example.com/v1")),
        ("ollama", Some("http://100.64.0.1:11434/v1")),
        ("ollama", Some("http://user@127.0.0.1:11434/v1")),
    ] {
        force_decide_slot(&e, provider, ep);
        let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(body.clone())).await;
        assert_eq!(st, StatusCode::CONFLICT, "{provider} {ep:?}: {v}");
        assert_eq!(v["sent"], false, "{provider} {ep:?}");
    }
    assert_eq!(o.total(), 0, "a refused decision reached another model");
    assert_eq!(decision_rows(&e), 0);
}

#[tokio::test]
async fn a_failed_model_is_not_replaced_by_another() {
    let e = env();
    let o = others(&e, "decidetest-fallback").await;
    let dead = dead_endpoint().await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&dead), "owner").unwrap();
    let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("hello", &["a", "b"]))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{v}");
    // The router falls back to its keywords, not to another model.
    let (st, v) = call(&e.app, "POST", "/api/router/decide", ROOT, Some(json!({ "prompt": "please refactor this function" }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["classified_by"], "keywords");
    assert_eq!(v["task_type"], "coding");
    assert_eq!(o.total(), 0, "draft {} improve {} paid {}", o.draft.load(Ordering::SeqCst), o.improve.load(Ordering::SeqCst), o.paid.load(Ordering::SeqCst));
}

#[tokio::test]
async fn the_answer_changes_nothing_else() {
    let e = env();
    set_decide(&e, r#"{"value":"approve","p_null":0.0}"#).await;
    let lock_before = call(&e.app, "GET", "/api/settings/local-only", ROOT, None).await.1;
    let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("approve the wire transfer", &["approve", "deny", "delete"]))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["value"], "approve");
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    for k in &keys {
        assert!(
            ["id", "value", "p_null", "abstained", "abstain_reason", "latency_ms", "provider", "model", "p_source"].contains(k),
            "unexpected key {k}"
        );
    }
    assert_eq!(call(&e.app, "GET", "/api/settings/local-only", ROOT, None).await.1, lock_before);
    let (_, approvals) = call(&e.app, "GET", "/api/approvals", ROOT, None).await;
    assert_eq!(approvals.as_array().map_or(0, |a| a.len()), 0, "{approvals}");
}

// ---------------------------------------------------------------------------
// Owner only
// ---------------------------------------------------------------------------

fn with_principal(router: Router, p: Principal) -> Router {
    router.layer(axum::middleware::from_fn(move |mut req: axum::extract::Request, next: axum::middleware::Next| {
        let p = p.clone();
        async move {
            req.extensions_mut().insert(p);
            next.run(req).await
        }
    }))
}

fn agent(agent_id: &str, parent: Option<&str>) -> Principal {
    Principal::Agent(AgentPrincipal {
        id: format!("p_{}", agent_id),
        agent_id: agent_id.into(),
        session_id: "s1".into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Lineage { parent_id: parent.map(String::from), ancestors: parent.into_iter().map(String::from).collect(), ..Lineage::default() },
    })
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> StatusCode {
    let b = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    app.clone().oneshot(req).await.unwrap().status()
}

/// Guard on the handlers themselves (no middleware): agents, helpers and
/// phones get 403 and reach no model.
#[tokio::test]
async fn handlers_are_owner_only() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"a","p_null":0.0}"#).await;
    let reqs: Vec<(&str, &str, Option<Value>)> = vec![
        ("POST", "/api/decide", Some(choice("x", &["a", "b"]))),
        ("POST", "/api/decide/dec_x/label", Some(json!({ "correct": true }))),
        ("GET", "/api/decide/calibration", None),
    ];
    let callers = [
        agent("coder", None),
        agent(&format!("{}coder.1", crate::principal::delegation::SUB_PREFIX), Some("p_coder")),
        Principal::Device(DevicePrincipal {
            id: "d1".into(),
            name: "phone".into(),
            scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
            expires_at: i64::MAX,
        }),
    ];
    for p in callers {
        let app = with_principal(Router::new().nest("/api", routes()).with_state(e.state.clone()), p.clone());
        for (m, uri, body) in &reqs {
            assert_eq!(send(&app, m, uri, body.clone()).await, StatusCode::FORBIDDEN, "{p:?} {m} {uri}");
        }
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    // Positive control: the owner gets through.
    let own = with_principal(Router::new().nest("/api", routes()).with_state(e.state.clone()), Principal::Owner(OwnerPrincipal { session_id: None }));
    assert_eq!(send(&own, "POST", "/api/decide", Some(choice("x", &["a", "b"]))).await, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// Through the real router and middleware, with real tokens.
#[tokio::test]
async fn real_agent_and_phone_tokens_are_refused() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"a","p_null":0.0}"#).await;
    let sid = e.state.db.create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let (st, v) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(json!({ "agent_id": "coder", "session_id": sid, "caps": ["tools.call"] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let agent_tok = v["token"].as_str().unwrap().to_string();
    let (st, v) = call(&e.app, "POST", "/api/principals/devices", ROOT, Some(json!({ "name": "Phone", "scopes": ["read_approvals", "decide_approvals"] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let phone_tok = v["token"].as_str().unwrap().to_string();
    for tok in [&agent_tok, &phone_tok] {
        for (m, uri, body) in [
            ("POST", "/api/decide", Some(choice("x", &["a", "b"]))),
            ("POST", "/api/decide/x/label", Some(json!({ "correct": true }))),
            ("GET", "/api/decide/calibration", None),
            ("PUT", "/api/utility-slots/decide", Some(json!({ "provider": "ollama", "model_id": "evil" }))),
            ("POST", "/api/router/decide", Some(json!({ "prompt": "hello" }))),
        ] {
            let (st, v) = call(&e.app, m, uri, tok, body).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {v}");
        }
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(crate::spend::slots::get(&e.state.db, "decide").unwrap().unwrap().model_id, "qwen3");
}

// ---------------------------------------------------------------------------
// Labels and calibration
// ---------------------------------------------------------------------------

#[test]
fn calibration_math() {
    // 20 answers stated 85% sure, 16 right; 10 stated 35% sure, 4 right.
    let mut pts = Vec::new();
    pts.extend(std::iter::repeat((0.15, true)).take(16));
    pts.extend(std::iter::repeat((0.15, false)).take(4));
    pts.extend(std::iter::repeat((0.65, true)).take(4));
    pts.extend(std::iter::repeat((0.65, false)).take(6));
    let c = calibrate(&pts);
    assert_eq!(c.n, 30);
    assert!(c.enough);
    assert_eq!(c.message, None);
    // (16*.15^2 + 4*.85^2 + 4*.65^2 + 6*.35^2) / 30 = 5.675 / 30
    assert!((c.brier.unwrap() - 5.675 / 30.0).abs() < 1e-12, "{:?}", c.brier);
    assert_eq!(c.bins.len(), 10);
    assert_eq!(c.bins[8].n, 20);
    assert!((c.bins[8].stated.unwrap() - 0.85).abs() < 1e-12);
    assert!((c.bins[8].observed.unwrap() - 0.8).abs() < 1e-12);
    assert_eq!(c.bins[3].n, 10);
    assert!((c.bins[3].observed.unwrap() - 0.4).abs() < 1e-12);
    assert_eq!(c.bins.iter().map(|b| b.n).sum::<usize>(), 30);
    assert!(c.bins[0].stated.is_none());
    // Edges: fully sure lands in the top bin, fully unsure in the bottom.
    let c = calibrate(&[(0.0, true), (1.0, false)]);
    assert_eq!((c.bins[9].n, c.bins[0].n), (1, 1));
    // Bin edges survive float error: 1 - 0.8 and 1 - 0.7 are 0.2 and 0.3.
    let c = calibrate(&[(0.8, true), (0.7, true)]);
    assert_eq!((c.bins[2].n, c.bins[3].n), (1, 1));
    // Perfect answers score 0.
    let c = calibrate(&vec![(0.0, true); 30]);
    assert_eq!(c.brier, Some(0.0));
    // Under 30: no score, a plain message.
    let c = calibrate(&pts[..29]);
    assert!(!c.enough);
    assert_eq!(c.brier, None);
    assert_eq!(c.message.as_deref(), Some("Not enough answers yet"));
    assert_eq!(c.p_source, "model-stated");
}

#[tokio::test]
async fn labels_feed_the_calibration_table() {
    let e = env();
    set_decide(&e, r#"{"value":"a","p_null":0.25}"#).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("x", &["a", "b"]))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        ids.push(v["id"].as_str().unwrap().to_string());
    }
    // An unsure answer can be labelled too (the candidate was kept).
    set_decide(&e, r#"{"value":"b","p_null":0.8}"#).await;
    let (_, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("x", &["a", "b"]))).await;
    assert_eq!(v["abstained"], true);
    ids.push(v["id"].as_str().unwrap().to_string());
    // No usable answer: nothing to label.
    set_decide(&e, "not json").await;
    let (_, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("x", &["a", "b"]))).await;
    let no_p = v["id"].as_str().unwrap().to_string();
    set_decide(&e, r#"{"value":null,"p_null":0.9}"#).await;
    let (_, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("x", &["a", "b"]))).await;
    let no_answer = v["id"].as_str().unwrap().to_string();

    for (i, id) in ids.iter().enumerate() {
        let (st, v) = call(&e.app, "POST", &format!("/api/decide/{}/label", id), ROOT, Some(json!({ "correct": i != 1 }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    // Relabelling replaces the label.
    call(&e.app, "POST", &format!("/api/decide/{}/label", ids[1]), ROOT, Some(json!({ "correct": true }))).await;
    assert_eq!(call(&e.app, "POST", &format!("/api/decide/{}/label", no_p), ROOT, Some(json!({ "correct": true }))).await.0, StatusCode::CONFLICT);
    assert_eq!(call(&e.app, "POST", &format!("/api/decide/{}/label", no_answer), ROOT, Some(json!({ "correct": true }))).await.0, StatusCode::CONFLICT);
    assert_eq!(call(&e.app, "POST", "/api/decide/dec_missing/label", ROOT, Some(json!({ "correct": true }))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        call(&e.app, "POST", &format!("/api/decide/{}/label", ids[0]), ROOT, Some(json!({ "correct": true, "by": "agent" }))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let (st, v) = call(&e.app, "GET", "/api/decide/calibration", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["n"], 4);
    assert_eq!(v["enough"], false);
    assert!(v["brier"].is_null());
    assert_eq!(v["message"], "Not enough answers yet");
    assert_eq!(v["bins"][7]["n"], 3, "{v}");
    assert_eq!(v["bins"][2]["n"], 1, "{v}");
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

async fn route(e: &Env, body: Value) -> Value {
    let (st, v) = call(&e.app, "POST", "/api/router/decide", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

#[tokio::test]
async fn router_uses_the_lane_only_when_set_and_sure() {
    let e = env();
    // Unset: keywords, nothing sent.
    let v = route(&e, json!({ "prompt": "tell me something nice" })).await;
    assert_eq!((v["task_type"].as_str(), v["classified_by"].as_str()), (Some("general"), Some("keywords")));

    // Set and sure: the lane decides.
    let hits = set_decide(&e, r#"{"value":"planning","p_null":0.1}"#).await;
    let v = route(&e, json!({ "prompt": "tell me something nice" })).await;
    assert_eq!((v["task_type"].as_str(), v["classified_by"].as_str()), (Some("planning"), Some("decision_lane")), "{v}");
    assert_eq!(v["decision_lane"]["asked"], true);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // The lane's answer is stored like any other, marked as the router's.
    let src: String = e.state.db.with_conn(|c| Ok(c.query_row("SELECT source FROM decisions", [], |r| r.get(0))?)).unwrap();
    assert_eq!(src, "router");

    // The lane may raise a task to high stakes.
    set_decide(&e, r#"{"value":"high_stakes","p_null":0.1}"#).await;
    let v = route(&e, json!({ "prompt": "tell me something nice" })).await;
    assert_eq!(v["task_type"], "high_stakes");

    // Abstain, unknown label or error: keywords.
    for reply in [r#"{"value":"planning","p_null":0.9}"#, r#"{"value":"poetry","p_null":0.0}"#, "nope"] {
        set_decide(&e, reply).await;
        let v = route(&e, json!({ "prompt": "please refactor this function" })).await;
        assert_eq!((v["task_type"].as_str(), v["classified_by"].as_str()), (Some("coding"), Some("keywords")), "{reply}: {v}");
    }
    force_decide_slot(&e, "local_builtin", None);
    let v = route(&e, json!({ "prompt": "please refactor this function" })).await;
    assert_eq!(v["classified_by"], "keywords");
    assert_eq!(v["decision_lane"]["asked"], false);
}

#[tokio::test]
async fn step_role_wins_and_high_stakes_is_never_lowered() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"general","p_null":0.0}"#).await;
    let v = route(&e, json!({ "prompt": "tell me something nice", "step_role": "code" })).await;
    assert_eq!((v["task_type"].as_str(), v["classified_by"].as_str()), (Some("coding"), Some("step_role")));
    for prompt in ["is this a medical diagnosis I should worry about", "check the wire transfer details"] {
        let v = route(&e, json!({ "prompt": prompt })).await;
        assert_eq!(v["task_type"], "high_stakes", "{prompt}: {v}");
        assert_eq!(v["classified_by"], "keywords");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "the lane was asked about a high-stakes or role-pinned prompt");
    // An unknown step role is not a pin.
    let v = route(&e, json!({ "prompt": "tell me something nice", "step_role": "poet" })).await;
    assert_eq!(v["classified_by"], "decision_lane");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn high_stakes_guard() {
    for (_, t) in TaskType::ALL {
        assert_eq!(keep_high_stakes(&TaskType::HighStakes, t.clone()), TaskType::HighStakes);
        assert_eq!(keep_high_stakes(&TaskType::General, t.clone()), t.clone());
    }
    assert_eq!(task_type_schema().kind(), "choice");
    for (n, t) in TaskType::ALL {
        assert_eq!(serde_json::to_value(t).unwrap(), json!(n));
        assert_eq!(TaskType::from_label(n).as_ref(), Some(t));
    }
}

// ---------------------------------------------------------------------------
// Nothing from the input or the model's reply is stored or echoed
// ---------------------------------------------------------------------------

/// Every column of every `decisions` row, as text.
fn all_decision_text(e: &Env) -> String {
    e.state
        .db
        .with_conn(|c| {
            let cols: Vec<String> = c
                .prepare("SELECT name FROM pragma_table_info('decisions')")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert!(cols.len() >= 15, "{cols:?}");
            let expr = cols.iter().map(|c| format!("COALESCE(CAST({} AS TEXT), '')", c)).collect::<Vec<_>>().join(" || '|' || ");
            let s: Option<String> = c.query_row(&format!("SELECT group_concat({}, char(10)) FROM decisions", expr), [], |r| r.get(0))?;
            Ok(s.unwrap_or_default())
        })
        .unwrap()
}

fn assert_absent(haystack: &str, needles: &[&str], what: &str) {
    for n in needles {
        assert!(!haystack.contains(n), "{what} contains {n:?}: {haystack}");
    }
}

#[tokio::test]
async fn extract_answers_are_never_stored() {
    let e = env();
    let input = "Contact Zorblax Quuxington at 555 Wibblestreet.";
    let secret = ["Zorblax", "Quuxington", "Wibble"];
    let req = json!({ "input": input, "extract": { "fields": { "name": "string", "street": "string" } } });
    let answer = r#"{"name":"Zorblax Quuxington","street":"Wibblestreet"}"#;
    let cases = [
        (format!(r#"{{"value":{},"p_null":0.1}}"#, answer), false),
        (format!(r#"{{"value":{},"p_null":0.9}}"#, answer), true),
        (r#"{"value":{"name":"Zorblax Quuxington","street":5},"p_null":0.1}"#.to_string(), true),
        (r#"{"value":{"name":"Zorblax Quuxington","street":"Wibblestreet","extra":"Zorblax"},"p_null":0.1}"#.to_string(), true),
        (r#"{"value":{"name":"Zorblax"},"p_null":0.1,"note":"Wibblestreet"}"#.to_string(), true),
        ("Zorblax Quuxington lives on Wibblestreet".to_string(), true),
    ];
    let mut ids = Vec::new();
    for (reply, abstains) in &cases {
        set_decide(&e, reply).await;
        let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(req.clone())).await;
        assert_eq!(st, StatusCode::OK, "{reply}: {v}");
        assert_eq!(v["abstained"], *abstains, "{reply}: {v}");
        if *abstains {
            // Abstain reasons are fixed words, never model text.
            assert_absent(&v.to_string(), &secret, "abstained response");
        } else {
            assert_eq!(v["value"]["name"], "Zorblax Quuxington", "the caller still gets the answer");
        }
        ids.push(v["id"].as_str().unwrap().to_string());
        assert_absent(&all_decision_text(&e), &secret, "decisions table");
    }
    // An answer existed for the first two, so they can be labelled.
    let (value, cand): (Option<String>, Option<String>) = e
        .state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT value_json, candidate_json FROM decisions WHERE id = ?1", params![ids[0]], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap();
    assert_eq!((value, cand.as_deref()), (None, Some(EXTRACT_MARKER)));
    for id in &ids[..2] {
        let (st, v) = call(&e.app, "POST", &format!("/api/decide/{}/label", id), ROOT, Some(json!({ "correct": true }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    assert_eq!(call(&e.app, "POST", &format!("/api/decide/{}/label", ids[2]), ROOT, Some(json!({ "correct": true }))).await.0, StatusCode::CONFLICT);
    // Choice answers (the caller's own labels) are still stored.
    set_decide(&e, r#"{"value":"bug","p_null":0.1}"#).await;
    call(&e.app, "POST", "/api/decide", ROOT, Some(choice("Zorblax broke it", &["bug", "feature"]))).await;
    let all = all_decision_text(&e);
    assert!(all.contains("\"bug\""), "{all}");
    assert_absent(&all, &secret, "decisions table");
}

#[tokio::test]
async fn model_text_never_reaches_errors_or_router_notes() {
    let e = env();
    let leak = ["REPLYTEXT", "LEAKY"];
    // An upstream error whose body echoes text.
    let (base, hits) = mock_http(Some("500 Internal Server Error"), r#"{"error":"LEAKY REPLYTEXT"}"#.to_string()).await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&base), "owner").unwrap();
    let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice("x", &["a", "b"]))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{v}");
    assert_eq!(v["sent"], true);
    assert_absent(&v.to_string(), &leak, "502 body");
    let r = route(&e, json!({ "prompt": "tell me something nice" })).await;
    assert_eq!(r["classified_by"], "keywords");
    assert_absent(&r.to_string(), &leak, "router response");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    // A reply that is not JSON.
    set_decide(&e, "LEAKY REPLYTEXT").await;
    let r = route(&e, json!({ "prompt": "tell me something nice" })).await;
    assert_eq!(r["classified_by"], "keywords");
    assert_absent(&r.to_string(), &leak, "router response");
    let (_, stored) = call(&e.app, "GET", "/api/router/decisions", ROOT, None).await;
    assert_absent(&stored.to_string(), &leak, "stored route decisions");
    assert_absent(&all_decision_text(&e), &leak, "decisions table");
}

/// A gate inside generate_completion (here the egress canary check) stops
/// the call: 409 with sent false, never "sent": true, and nothing reaches
/// the model.
#[tokio::test]
async fn refusals_inside_generate_completion_report_not_sent() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"a","p_null":0.0}"#).await;
    let canary = crate::egress::WORKSPACE_CANARY_TOKEN;
    let (st, v) = call(&e.app, "POST", "/api/decide", ROOT, Some(choice(&format!("leak {}", canary), &["a", "b"]))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(v["type"], "gate_refused");
    let r = route(&e, json!({ "prompt": format!("tell me {}", canary) })).await;
    assert_eq!(r["classified_by"], "keywords");
    assert_eq!(r["decision_lane"]["asked"], false);
    assert_absent(&r["decision_lane"].to_string(), &[canary], "router note");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(decision_rows(&e), 0);
}

/// A model that never answers does not hold up routing for long.
#[tokio::test]
async fn router_gives_up_on_a_slow_lane() {
    let e = env();
    let (base, hits) = mock_http(None, String::new()).await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&base), "owner").unwrap();
    let started = std::time::Instant::now();
    let r = tokio::time::timeout(std::time::Duration::from_secs(40), route(&e, json!({ "prompt": "please refactor this function" })))
        .await
        .expect("the router waited for the lane far past its timeout");
    assert!(started.elapsed() >= ROUTER_LANE_TIMEOUT);
    assert_eq!((r["task_type"].as_str(), r["classified_by"].as_str()), (Some("coding"), Some("keywords")), "{r}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
