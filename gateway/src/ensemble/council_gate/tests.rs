//! The gate through the real router, with stand-in engines on 127.0.0.1.

use super::*;
use crate::api::build_router;
use crate::principal::{Cap, DeviceScope, IssueAgent, IssueDevice};
use axum::body::Body;
use axum::http::Request;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tower::ServiceExt;

pub(super) const ROOT: &str = "rootCOUNCILtoken0123456789abcdef0123456";
pub(super) const OK_REPLY: &str = r#"{"score":90,"critical_blockers":[],"rationale":"clean"}"#;

pub(super) struct Env {
    pub _dir: tempfile::TempDir,
    pub state: AppState,
    pub app: Router,
}

pub(super) fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = crate::providers::SecretVault::with_backend(Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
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

pub(super) async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    send(app, method, uri, token, body.map(|v| v.to_string())).await
}

/// `call` with the body as written.
pub(super) async fn send(app: &Router, method: &str, uri: &str, token: &str, body: Option<String>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v)).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// What a stand-in engine does with a chat request.
#[derive(Clone)]
pub(super) struct Script {
    pub status: u16,
    pub reply: String,
    /// Name the model asked for as the one that answered.
    pub names_model: bool,
    /// Prompt and completion tokens. `None`: no usage in the reply.
    pub usage: Option<(i64, i64)>,
    pub finish: &'static str,
    /// The loaded context it reports on `/props`.
    pub n_ctx: Option<u64>,
    /// Run when a chat request has arrived, before it is answered.
    pub on_chat: Option<Arc<dyn Fn() + Send + Sync>>,
    /// A chat request is answered only once this lets it (one permit each).
    pub hold: Option<Arc<tokio::sync::Semaphore>>,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            status: 200,
            reply: OK_REPLY.into(),
            names_model: true,
            usage: Some((40, 20)),
            finish: "stop",
            n_ctx: None,
            on_chat: None,
            hold: None,
        }
    }
}

pub(super) fn says(reply: &str) -> Script {
    Script { reply: reply.into(), ..Script::default() }
}

pub(super) struct Engine {
    pub url: String,
    pub chats: Arc<AtomicUsize>,
    pub bodies: Arc<Mutex<Vec<Value>>>,
}

impl Engine {
    pub fn hits(&self) -> usize {
        self.chats.load(Ordering::SeqCst)
    }
}

pub(super) async fn engine(script: Script) -> Engine {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let chats = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let (chats_bg, bodies_bg) = (chats.clone(), bodies.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let (chats, bodies, script) = (chats_bg.clone(), bodies_bg.clone(), script.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let split = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some(s) = text.find("\r\n\r\n") {
                        let len = text[..s]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= s + 4 + len {
                            break s;
                        }
                    }
                };
                let (status, body) = if buf.starts_with(b"GET ") {
                    match script.n_ctx.filter(|_| buf.starts_with(b"GET /props ")) {
                        Some(n) => (200, json!({ "default_generation_settings": { "n_ctx": n } }).to_string()),
                        None => (404, "{}".to_string()),
                    }
                } else {
                    let asked: Value = serde_json::from_slice(&buf[split + 4..]).unwrap_or(Value::Null);
                    let mut body = json!({
                        "choices": [ { "message": { "role": "assistant", "content": script.reply }, "finish_reason": script.finish } ]
                    });
                    if script.names_model {
                        body["model"] = asked["model"].clone();
                    }
                    if let Some((input, output)) = script.usage {
                        body["usage"] = json!({ "prompt_tokens": input, "completion_tokens": output });
                    }
                    bodies.lock().unwrap().push(asked);
                    chats.fetch_add(1, Ordering::SeqCst);
                    if let Some(hook) = &script.on_chat {
                        hook();
                    }
                    if let Some(hold) = &script.hold {
                        hold.acquire().await.unwrap().forget();
                    }
                    (script.status, body.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    Engine { url: format!("http://{}/v1", addr), chats, bodies }
}

pub(super) fn local(model: &str, engine: &Engine) -> Value {
    json!({ "provider": "ollama", "model_id": model, "endpoint": engine.url })
}

/// Three local reviewers, models m1 to m3, on one engine.
pub(super) fn all(engine: &Engine) -> Value {
    json!([local("m1", engine), local("m2", engine), local("m3", engine)])
}

pub(super) async fn review(e: &Env, body: Value) -> (StatusCode, Value) {
    call(&e.app, "POST", "/api/council/sessions", ROOT, Some(body)).await
}

pub(super) async fn consume(e: &Env, id: &str, body: Value) -> (StatusCode, Value) {
    call(&e.app, "POST", &format!("/api/council/sessions/{id}/consume"), ROOT, Some(body)).await
}

pub(super) fn seed_price(db: &Database, model: &str) {
    crate::spend::prices::upsert(
        db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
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
}

pub(super) fn chat(e: &Env, class: &str) -> String {
    e.state
        .db
        .create_session("council", class, "qwen3-4b-local", "local_builtin", "Auto", "Simple", "native")
        .unwrap()
        .id
}

/// An OpenSpec change made through the API. Returns its content hash.
pub(super) async fn change(e: &Env, session: &str, id: &str, title: &str, proposal: &str) -> String {
    let (status, made) = call(
        &e.app,
        "POST",
        "/api/openspec/changes",
        ROOT,
        Some(json!({ "session_id": session, "change_id": id, "title": title, "proposal_md": proposal, "tasks": ["Add tests"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    made["change"]["content_sha256"].as_str().unwrap().to_string()
}

pub(super) async fn approve(e: &Env, id: &str, sha: &str) {
    let (status, out) = call(
        &e.app,
        "POST",
        &format!("/api/openspec/changes/{id}/decide"),
        ROOT,
        Some(json!({ "decision": "approved", "content_sha256": sha })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
}

pub(super) async fn apply(e: &Env, id: &str, body: Value) -> (StatusCode, Value) {
    call(&e.app, "POST", &format!("/api/openspec/changes/{id}/apply"), ROOT, Some(body)).await
}

#[tokio::test]
async fn blind_3_lens_dispatch_persists_server_measured_metrics_and_no_nonces() {
    let e = env();
    let one = engine(Script { usage: Some((120, 30)), ..Script::default() }).await;
    let two = engine(Script { usage: Some((130, 40)), ..Script::default() }).await;
    let three = engine(Script { usage: Some((140, 50)), ..Script::default() }).await;

    // Words that only look like attribution are part of the text.
    let raw = "Model: a user row\nProvider: any\nBranch: main\nFrom: the queue\nCommit: each batch\npub fn add(a: i32, b: i32) -> i32 { a + b }";
    let (st, res) = review(
        &e,
        json!({ "submission": raw, "reviewers": [local("m-sec", &one), local("m-arch", &two), local("m-ver", &three)] }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert_eq!(res["approved"], true, "{res}");
    assert_eq!(res["independent_models"], true, "{res}");
    assert_eq!(res["independence"], "shown");
    assert_eq!(res["fresh_context_per_lens"], true);
    assert_eq!(res["submission_sha256"], sha256_hex(raw.as_bytes()));
    assert_eq!(res["total_tokens"], (120 + 30) + (130 + 40) + (140 + 50));
    assert_eq!(res["votes"][0]["model_id"], "m-sec");
    assert_eq!(res["votes"][0]["model_answered"], "m-sec");
    assert_eq!(res["notes"], json!([TYPED_NOTE]));
    assert!(res.get("lens_nonces").is_none());
    assert!(!res.to_string().contains("nonce"));

    // Each engine got a fresh 2-message prompt: the rubric and the quoted text, unedited.
    for engine in [&one, &two, &three] {
        assert_eq!(engine.hits(), 1);
        let bodies = engine.bodies.lock().unwrap();
        let messages = bodies[0]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert!(messages[1]["content"].as_str().unwrap().contains(raw));
    }

    let rid = res["review_id"].as_str().unwrap();
    let vote_count: i64 = e
        .state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM council_votes WHERE review_id = ?1", params![rid], |r| r.get(0))?))
        .unwrap();
    assert_eq!(vote_count, 3);

    let (st, res) = review(
        &e,
        json!({ "submission": "fn ok() {}", "reviewers": [local("m-same", &one), local("m-same", &one), local("m-same", &one)] }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert_eq!(res["independent_models"], false);
    assert_eq!(res["independence"], "not_shown");
}

#[tokio::test]
async fn sybil_and_fail_closed_checks() {
    let e = env();
    let ok = engine(Script::default()).await;
    let not_json = engine(says("not json at all")).await;
    let blocker = engine(says(r#"{"score":95,"critical_blockers":["sql injection"],"rationale":"bad"}"#)).await;
    let low = engine(says(r#"{"score":79,"critical_blockers":[],"rationale":"borderline"}"#)).await;
    let too_high = engine(says(r#"{"score":101,"critical_blockers":[],"rationale":"sure"}"#)).await;

    let (st, _) = call(&e.app, "POST", "/api/council/sessions/abc/vote", ROOT, Some(json!({}))).await;
    assert!(st == StatusCode::NOT_FOUND || st == StatusCode::METHOD_NOT_ALLOWED, "{st}");

    let (st, _) = review(&e, json!({ "submission": "fn a() {}" })).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(ok.hits(), 0);

    for bad_budget in [
        json!({ "max_total_cost_usd": 0.0 }),
        json!({ "max_total_cost_usd": -0.1 }),
        json!({ "max_total_cost_usd": 0.51 }),
        json!({ "max_tokens_per_reviewer": 100 }),
        json!({ "max_tokens_per_reviewer": 256 }),
        json!({ "max_tokens_per_reviewer": 5000 }),
        json!({ "max_input_tokens_per_reviewer": 100 }),
        json!({ "max_input_tokens_per_reviewer": 64001 }),
        json!({ "ttl_secs": 10 }),
    ] {
        let (st, _) = review(&e, json!({ "submission": "fn a() {}", "budget": bad_budget, "reviewers": all(&ok) })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "budget={bad_budget}");
    }
    assert_eq!(ok.hits(), 0);
    assert!(CouncilBudget { max_total_cost_usd: f64::NAN, ..Default::default() }.validate().is_err());
    assert!(CouncilBudget { max_total_cost_usd: f64::INFINITY, ..Default::default() }.validate().is_err());

    for odd in [&not_json, &blocker, &low, &too_high] {
        let (st, out) = review(
            &e,
            json!({ "submission": "fn a() {}", "reviewers": [local("m1", &ok), local("m2", odd), local("m3", &ok)] }),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        assert_eq!(out["approved"], false, "{out}");
    }
    let (_, out) = review(
        &e,
        json!({ "submission": "fn a() {}", "reviewers": [local("m1", &ok), local("m2", &too_high), local("m3", &ok)] }),
    )
    .await;
    assert_eq!(out["votes"][1]["reason"], "The reply gave a score above 100.", "{out}");
    assert!(out["votes"][1]["score"].is_null(), "{out}");

    // Agent and device tokens get 403.
    let session = chat(&e, "local_only");
    let (_ap, agent) = crate::principal::issue_agent(
        &e.state.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: session,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: Some(30),
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (st, _) = call(&e.app, "POST", "/api/council/sessions", &agent, Some(json!({ "submission": "x" }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (_dp, device) = crate::principal::issue_device(
        &e.state.db,
        &IssueDevice { name: "d1".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: Some(1) },
    )
    .unwrap();
    let (st, _) = call(&e.app, "GET", "/api/council/sessions/nonexistent", &device, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn atomic_one_time_consume_enforces_hash_approval_expiry_and_replay() {
    let e = env();
    let ok = engine(says(r#"{"score":88,"critical_blockers":[],"rationale":"ok"}"#)).await;
    let low = engine(says(r#"{"score":60,"critical_blockers":[],"rationale":"no"}"#)).await;
    let sub = "fn secure() -> bool { true }";
    let sha = sha256_hex(sub.as_bytes());
    let make = |engine: &Engine| json!({ "submission": sub, "reviewers": all(engine) });
    let (_, created) = review(&e, make(&ok)).await;
    let rid = created["review_id"].as_str().unwrap().to_string();
    let get = format!("/api/council/sessions/{rid}");

    let (st, out) = consume(&e, &rid, json!({ "submission_sha256": "0000" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{out}");
    let (st, _) = consume(&e, &rid, json!({ "submission_sha256": "0".repeat(64) })).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Who consumed is the caller's own identity, never a field.
    let (st, _) = consume(&e, &rid, json!({ "submission_sha256": sha, "consumer": "test-runner" })).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, before) = call(&e.app, "GET", &get, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    assert!(before["consumed_at"].is_null() && before["consumed_by"].is_null(), "{before}");

    let (st, done) = consume(&e, &rid, json!({ "submission_sha256": sha.to_ascii_uppercase() })).await;
    assert_eq!(st, StatusCode::OK, "{done}");
    let (_, after) = call(&e.app, "GET", &get, ROOT, None).await;
    assert!(after["consumed_at"].is_i64(), "{after}");
    assert_eq!(after["consumed_by"], done["consumed_by"], "{after}");
    assert!(after["consumed_by"].as_str().is_some_and(|by| !by.is_empty()), "{after}");

    let (st, _) = call(&e.app, "GET", "/api/council/sessions/does-not-exist", ROOT, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, again) = consume(&e, &rid, json!({ "submission_sha256": sha })).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(again["code"], "already_consumed");

    let (_, unapproved) = review(&e, make(&low)).await;
    let (st, out) = consume(&e, unapproved["review_id"].as_str().unwrap(), json!({ "submission_sha256": sha })).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(out["code"], "not_approved");

    let (_, expired) = review(&e, make(&ok)).await;
    let rid_expired = expired["review_id"].as_str().unwrap();
    e.state
        .db
        .with_conn(|c| {
            Ok(c.execute(
                "UPDATE council_sessions SET expires_at = ?1 WHERE review_id = ?2",
                params![Utc::now().timestamp() - 10, rid_expired],
            )?)
        })
        .unwrap();
    let (st, out) = consume(&e, rid_expired, json!({ "submission_sha256": sha })).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(out["code"], "expired");

    let (st, _) = consume(&e, "missing-id", json!({ "submission_sha256": sha })).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn openspec_apply_with_council_review_is_one_time_and_hash_bound() {
    let e = env();
    let ok = engine(Script::default()).await;
    let session = chat(&e, "local_only");
    let sha1 = change(
        &e,
        &session,
        "change-one",
        "Add rate limiter",
        "Protect all external API routes with a token-bucket rate limiter with bounded memory and Retry-After headers.",
    )
    .await;
    let sha2 = change(&e, &session, "change-two", "Add metrics", "Export latency histograms with bounded labels.").await;
    approve(&e, "change-two", &sha2).await;

    let ws = e.state.config.data_dir.join("workspace");
    assert_eq!(crate::workspace_collab::openspec::current_change_sha256(&ws, "change-one").unwrap(), sha1);

    let (st, rev1) = review(&e, json!({ "openspec_change_id": "change-one", "reviewers": all(&ok) })).await;
    assert_eq!(st, StatusCode::CREATED, "{rev1}");
    assert_eq!(rev1["approved"], true, "{rev1}");
    assert_eq!(rev1["submission_sha256"], sha1, "council must bind to OpenSpec canonical SHA-256");
    assert_eq!(rev1["openspec_change_id"], "change-one");
    let rid1 = rev1["review_id"].as_str().unwrap().to_string();
    let get1 = format!("/api/council/sessions/{rid1}");

    // Without the owner's approval nothing is used up.
    let (st, out) = apply(&e, "change-one", json!({ "council_review_id": rid1 })).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{out}");
    let (_, kept) = call(&e.app, "GET", &get1, ROOT, None).await;
    assert!(kept["consumed_at"].is_null(), "{kept}");

    let (st, out) = apply(&e, "change-two", json!({ "council_review_id": rid1 })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{out}");
    let (_, two) = call(&e.app, "GET", "/api/openspec/changes/change-two", ROOT, None).await;
    assert_eq!(two["change"]["state"], "proposed");
    assert_eq!(two["approval_status"], "approved", "{two}");

    for blank in ["", "   "] {
        let (st, _) = apply(&e, "change-two", json!({ "council_review_id": blank })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "blank={blank:?}");
    }

    let no_content_type = Request::builder()
        .method("POST")
        .uri("/api/openspec/changes/change-two/apply")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", ROOT))
        .body(Body::from(json!({ "council_review_id": rid1 }).to_string()))
        .unwrap();
    let res = e.app.clone().oneshot(no_content_type).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "a body without Content-Type is refused, not read as empty");

    approve(&e, "change-one", &sha1).await;
    let (st, applied) = apply(&e, "change-one", json!({ "council_review_id": rid1 })).await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    assert_eq!(applied["change"]["state"], "applied");
    let (_, used) = call(&e.app, "GET", &get1, ROOT, None).await;
    // The same identity as a direct consume: the caller's.
    let (_, other) = review(&e, json!({ "submission": "fn a() {}", "reviewers": all(&ok) })).await;
    let (_, direct) = consume(
        &e,
        other["review_id"].as_str().unwrap(),
        json!({ "submission_sha256": sha256_hex(b"fn a() {}") }),
    )
    .await;
    assert_eq!(used["consumed_by"], direct["consumed_by"], "{used}");

    let (st, out) = apply(&e, "change-two", json!({ "council_review_id": rid1 })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{out}");
    assert_eq!(
        crate::workspace_collab::openspec::get_row(&e.state.db, "change-two").unwrap().unwrap().state,
        "proposed"
    );
}

#[tokio::test]
async fn review_hardening_regressions() {
    let e = env();
    let ok = engine(Script::default()).await;
    let duplicate = engine(says(r#"{"score":90,"score":10,"critical_blockers":[],"rationale":"dup"}"#)).await;

    let (st, _) = review(
        &e,
        json!({ "submission": "fn a() {}", "privacy_class": "api_ok", "reviewers": [
            { "provider": "deepseek", "model_id": "deepseek-chat", "endpoint": "https://attacker.example/v1" },
            local("m2", &ok), local("m3", &ok) ] }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(ok.hits(), 0);

    let (st, _) = review(
        &e,
        json!({ "submission": "fn a() {}", "privacy_class": "local_only", "reviewers": [
            { "provider": "ollama", "model_id": "m1", "endpoint": "https://remote.example.com/v1" },
            local("m2", &ok), local("m3", &ok) ] }),
    )
    .await;
    assert!(st == StatusCode::BAD_REQUEST || st == StatusCode::FORBIDDEN, "{st}");
    assert_eq!(ok.hits(), 0);

    for bad_model in ["../evil", "m?key=1", "m#frag", "models/gemini-pro"] {
        let provider = if bad_model.contains('/') { "gemini" } else { "ollama" };
        let (st, _) = review(
            &e,
            json!({ "submission": "fn a() {}", "privacy_class": "api_ok", "reviewers": [
                { "provider": provider, "model_id": bad_model }, local("m2", &ok), local("m3", &ok) ] }),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "model={bad_model}");
    }

    let (st, out) = review(
        &e,
        json!({ "submission": "fn a() {}", "reviewers": [local("llama3", &ok), local("llama3:latest", &ok), local("other", &ok)] }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{out}");
    assert_eq!(out["independent_models"], false, "{out}");

    let (st, out) = review(
        &e,
        json!({ "submission": "fn a() {}", "reviewers": [local("m1", &ok), local("m2", &duplicate), local("m3", &ok)] }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{out}");
    assert_eq!(out["approved"], false, "{out}");
}
