//! Spend gate through the real router (#71). Paid providers are redirected
//! to loopback mocks (`providers::set_test_base_url`), keyed by a model id
//! unique to each test, so no real provider is ever called.

use super::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

const ROOT: &str = "rootSPENDtoken0123456789abcdef0123456789";

struct Env {
    db: Database,
    app: Router,
    _dir: crate::test_folders::Folder,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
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
        warm_pool: WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: FleetState::default(),
        agents: AgentState::default(),
        messaging: MessagingState::default(),
        blackboard: BlackboardState::default(),
        offline: OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    let db = state.db.clone();
    Env { _dir: dir.into(), db, app: build_router(state) }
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

/// OpenAI-style mock that counts requests and answers `reply`.
async fn mock(reply: &'static str) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let hits = hits_bg.clone();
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
                let body = json!({
                    "choices": [ { "message": { "role": "assistant", "content": reply } } ],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{}/v1", addr), hits)
}

/// Redirect paid `openai` calls for `model` to a counting mock, with a price
/// row so only the cap decides.
async fn paid_model(e: &Env, model: &str) -> Arc<AtomicUsize> {
    let (base, hits) = mock("hello from the mock").await;
    crate::providers::set_test_base_url(model, Some(base));
    crate::spend::prices::upsert(
        &e.db,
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
    hits
}

/// Put `openai` at its default $5 cap.
fn spend_to_cap(e: &Env) {
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, created_at)
             VALUES ('at-cap', 'old', 'owner', 'openai', 'x', 1, 5.0, 5.0, 'settled', 'now')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
}

fn session(e: &Env) -> String {
    e.db.create_session("c", "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

fn ledger_rows(e: &Env) -> Vec<(String, String)> {
    e.db.with_conn(|c| {
        let mut st = c.prepare("SELECT model_id, status FROM spend_ledger WHERE id != 'at-cap' ORDER BY created_at")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[tokio::test]
async fn under_cap_the_mock_is_reached_and_settled() {
    // Positive control: proves the redirect works, so the zero counts below mean something.
    let e = env();
    let model = "spendtest-ok";
    let hits = paid_model(&e, model).await;
    let sid = session(&e);
    let (st, body) = call(
        &e.app,
        "POST",
        &format!("/api/sessions/{}/messages", sid),
        ROOT,
        Some(json!({ "text": "hi", "provider": "openai", "model_id": model, "privacy_class": "api_ok" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(ledger_rows(&e), vec![(model.to_string(), "settled".to_string())]);
    // 20 in at $1/M + 10 out at $2/M = $0.00004.
    let spent = crate::spend::provider_spent(&e.db, "openai").unwrap();
    assert!((spent - 0.00004).abs() < 1e-9, "{spent}");
}

#[tokio::test]
async fn every_caller_at_cap_sends_nothing() {
    let e = env();
    let model = "spendtest-cap";
    let hits = paid_model(&e, model).await;
    spend_to_cap(&e);
    let sid = session(&e);
    let msg = json!({ "text": "hi", "provider": "openai", "model_id": model, "privacy_class": "api_ok" });

    let (st, body) = call(&e.app, "POST", &format!("/api/sessions/{}/messages", sid), ROOT, Some(msg.clone())).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "chat: {body}");
    assert_eq!(body["spend_refused"], "provider_cap");

    let (st, body) = call(&e.app, "POST", &format!("/api/sessions/{}/messages/stream", sid), ROOT, Some(msg.clone())).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "stream: {body}");

    let (st, body) = call(
        &e.app,
        "POST",
        "/v1/chat/completions",
        ROOT,
        Some(json!({ "model": model, "provider": "openai", "messages": [ { "role": "user", "content": "hi" } ] })),
    )
    .await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "/v1: {body}");
    assert_eq!(body["error"]["code"], "provider_cap");

    let (st, body) = call(
        &e.app,
        "POST",
        "/api/cascade/solve",
        ROOT,
        Some(json!({ "prompt": "p", "test_code": "assert True", "fast_provider": "openai", "fast_model": model })),
    )
    .await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "cascade draft: {body}");

    let (st, bot) = call(
        &e.app,
        "POST",
        "/api/bots",
        ROOT,
        Some(json!({ "name": "Spendy", "job": "test", "provider": "openai", "model": model })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{bot}");
    let bot_id = bot["id"].as_str().unwrap();
    let (st, body) = call(
        &e.app,
        "POST",
        &format!("/api/bots/{}/messages", bot_id),
        ROOT,
        Some(json!({ "content": "hi", "simulate_only": false })),
    )
    .await;
    assert!(!st.is_success() || body.to_string().contains("cap"), "bot: {st} {body}");

    let (st, body) = call(
        &e.app,
        "POST",
        "/api/teams/run",
        ROOT,
        Some(json!({
            "task": "t", "strategy": "solo", "privacy_class": "api_ok", "max_rounds": 1,
            "participants": [ { "id": "p", "display_name": "P", "provider": "openai", "model_id": model, "endpoint": null, "role": "implementer", "muted": false, "max_cost_usd": null } ]
        })),
    )
    .await;
    assert!(!st.is_success(), "teams: {st} {body}");

    let (st, body) = call(
        &e.app,
        "POST",
        "/api/benchmark/run",
        ROOT,
        Some(json!({ "provider": "openai", "model_id": model, "privacy_class": "api_ok",
                     "a": {}, "b": { "temperature": 0.9 }, "trials": 1, "budget_usd": 1.0 })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "benchmark: {body}");
    let run = body["run_id"].as_str().unwrap().to_string();
    let mut ended = Value::Null;
    for _ in 0..600 {
        ended = call(&e.app, "GET", &format!("/api/benchmark/runs/{run}/status"), ROOT, None).await.1;
        if ended["status"] != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(ended["status"], "stopped_spend", "benchmark: {ended}");

    assert_eq!(hits.load(Ordering::SeqCst), 0, "a capped provider received a request");
    assert!(ledger_rows(&e).iter().all(|(m, _)| m != model), "refused calls reserve nothing");
}

#[tokio::test]
async fn json_cannot_raise_run_caps() {
    let e = env();
    let model = "spendtest-json";
    let hits = paid_model(&e, model).await;
    // max_budget_usd far above the server's $0.50 per run, and 0 steps
    // lowering works: the run refuses its first call.
    let (st, body) = call(
        &e.app,
        "POST",
        "/api/cascade/solve",
        ROOT,
        Some(json!({ "prompt": "p", "test_code": "assert True", "fast_provider": "openai", "fast_model": model, "max_budget_usd": 1000.0, "max_steps": 0 })),
    )
    .await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(body["spend_refused"], "step_cap");
    // A draft whose estimate is above $0.50 is refused even when the
    // request asks for $1000.
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 200.0, // 4096 out = $0.82
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    let (st, body) = call(
        &e.app,
        "POST",
        "/api/cascade/solve",
        ROOT,
        Some(json!({ "prompt": "p", "test_code": "assert True", "fast_provider": "openai", "fast_model": model, "max_budget_usd": 1000.0 })),
    )
    .await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(body["spend_refused"], "run_cap");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn local_only_sends_nothing_and_reserves_nothing() {
    let e = env();
    let model = "spendtest-local-only";
    let hits = paid_model(&e, model).await;
    let (st, _body) = call(
        &e.app,
        "POST",
        "/v1/chat/completions",
        ROOT,
        Some(json!({ "model": model, "provider": "openai", "privacy_class": "local_only", "messages": [ { "role": "user", "content": "hi" } ] })),
    )
    .await;
    assert!(!st.is_success());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    // The reservation is released as not sent, so it costs nothing.
    assert_eq!(crate::spend::provider_spent(&e.db, "openai").unwrap(), 0.0);
}

#[tokio::test]
async fn cascade_escalates_to_paid_only_when_chosen() {
    let e = env();
    let (draft_base, draft_hits) = mock("```python\ndef f():\n    return 1\n```").await;
    // The draft slot points at the local mock (request leaves fast_* unset).
    crate::spend::slots::set(&e.db, "draft", "ollama", "qwen3", Some(&draft_base), "owner").unwrap();
    let model = "spendtest-strong";
    let strong_hits = paid_model(&e, model).await;
    let run = |extra: Value| {
        let mut body = json!({
            "prompt": "Write f() returning 1.",
            "test_code": "assert f() == 2",
            "strong_provider": "openai",
            "strong_model": model,
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };

    // Not chosen: whatever the sandbox says (failed, or not verified when
    // no sandbox/python), the paid model is not called.
    let (st, body) = call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(run(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        ["paid_escalation_not_chosen", "not_verified"].contains(&body["stopped_reason"].as_str().unwrap()),
        "{body}"
    );
    assert_eq!(body["escalated"], false);
    assert_eq!(strong_hits.load(Ordering::SeqCst), 0);

    // Chosen but Local Only: still nothing.
    let (st, body) =
        call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(run(json!({ "allow_paid_escalation": true, "privacy_class": "local_only" })))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["escalated"], false, "{body}");
    assert_eq!(strong_hits.load(Ordering::SeqCst), 0);

    // Chosen, at a level that does not allow the internet: still nothing.
    for class in ["fleet", "self_hosted"] {
        let (st, body) =
            call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(run(json!({ "allow_paid_escalation": true, "privacy_class": class })))).await;
        assert_eq!(st, StatusCode::OK, "{class}: {body}");
        assert!(
            ["privacy_blocks_paid_escalation", "not_verified"].contains(&body["stopped_reason"].as_str().unwrap()),
            "{class}: {body}"
        );
        assert_eq!(strong_hits.load(Ordering::SeqCst), 0, "{class}");
    }

    // Chosen but the run cap is spent: escalation is refused and reported.
    let (st, body) =
        call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(run(json!({ "allow_paid_escalation": true, "max_budget_usd": 0.0 })))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["stopped_reason"], "spend_refused", "{body}");
    assert_eq!(body["spend_refused"], "run_cap");
    assert!(body["escalation_error"].as_str().unwrap().contains("cap"));
    assert_eq!(strong_hits.load(Ordering::SeqCst), 0);

    // Chosen, Local Only off, within caps: escalates once.
    let (st, body) = call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(run(json!({ "allow_paid_escalation": true })))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["escalated"], true, "{body}");
    assert_eq!(strong_hits.load(Ordering::SeqCst), 1);
    assert!(draft_hits.load(Ordering::SeqCst) >= 4);
}

#[tokio::test]
async fn cascade_has_no_paid_default() {
    let e = env();
    let (st, body) = call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(json!({ "prompt": "p", "test_code": "assert True" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("No draft model"));
}

#[tokio::test]
async fn owner_routes_refuse_agent_tokens() {
    let e = env();
    let sid = session(&e);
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
    let routes: &[(&str, &str, Option<Value>)] = &[
        ("GET", "/api/utility-slots", None),
        ("PUT", "/api/utility-slots/draft", Some(json!({ "provider": "openai", "model_id": "gpt-4.1" }))),
        ("GET", "/api/spend/prices", None),
        ("PUT", "/api/spend/prices", Some(json!({ "provider": "openai", "model_pattern": "x", "match_kind": "exact", "input_per_m": 0.0, "output_per_m": 0.0, "source": "s", "effective_from": "2026-01-01", "expires_on": "2099-01-01" }))),
        ("GET", "/api/spend/summary", None),
        ("GET", "/api/router/pareto", None),
        ("POST", "/api/prompt/improve", Some(json!({ "text": "hi" }))),
    ];
    for (m, uri, body) in routes {
        let (st, v) = call(&e.app, m, uri, &agent, body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {v}");
    }
    // The owner gets through (or a plain validation error), never 403.
    for (m, uri, body) in routes {
        let (st, v) = call(&e.app, m, uri, ROOT, body.clone()).await;
        assert_ne!(st, StatusCode::FORBIDDEN, "{m} {uri}: {v}");
    }
    // Nothing the agent sent was stored.
    assert!(crate::spend::slots::get(&e.db, "draft").unwrap().map_or(true, |s| s.updated_by != "agent"));
}

/// Phone tokens (#99 `Device`) can only list and decide approvals: every
/// #71 route refuses them, even with both phone scopes, and nothing is sent
/// to a model or stored.
#[tokio::test]
async fn every_spend_route_refuses_phone_tokens() {
    let e = env();
    let (draft_base, draft_hits) = mock("```python\ndef f():\n    return 1\n```").await;
    crate::spend::slots::set(&e.db, "draft", "ollama", "qwen3", Some(&draft_base), "owner").unwrap();
    crate::spend::slots::set(&e.db, "improve", "ollama", "qwen3", Some(&draft_base), "owner").unwrap();
    let model = "spendtest-phone";
    let strong_hits = paid_model(&e, model).await;
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        ROOT,
        Some(json!({ "name": "Test phone", "scopes": ["read_approvals", "decide_approvals"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let phone = v["token"].as_str().unwrap().to_string();
    let prices_before = crate::spend::prices::list(&e.db).unwrap().len();
    let routes: &[(&str, &str, Option<Value>)] = &[
        ("GET", "/api/utility-slots", None),
        ("PUT", "/api/utility-slots/draft", Some(json!({ "provider": "openai", "model_id": model }))),
        ("GET", "/api/spend/prices", None),
        ("PUT", "/api/spend/prices", Some(json!({ "provider": "openai", "model_pattern": "phone", "match_kind": "exact", "input_per_m": 0.0, "output_per_m": 0.0, "source": "s", "effective_from": "2026-01-01", "expires_on": "2099-01-01" }))),
        ("GET", "/api/spend/summary", None),
        ("GET", "/api/router/pareto", None),
        ("POST", "/api/prompt/improve", Some(json!({ "text": "hi" }))),
        (
            "POST",
            "/api/cascade/solve",
            Some(json!({ "prompt": "p", "test_code": "assert True", "strong_provider": "openai", "strong_model": model, "allow_paid_escalation": true })),
        ),
    ];
    for (m, uri, body) in routes {
        let (st, v) = call(&e.app, m, uri, &phone, body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {v}");
    }
    assert_eq!(draft_hits.load(Ordering::SeqCst), 0, "a phone reached the draft model");
    assert_eq!(strong_hits.load(Ordering::SeqCst), 0, "a phone reached the paid model");
    assert!(ledger_rows(&e).is_empty(), "a phone reserved spend");
    assert_eq!(crate::spend::slots::get(&e.db, "draft").unwrap().unwrap().provider, "ollama");
    assert_eq!(crate::spend::prices::list(&e.db).unwrap().len(), prices_before);
}

#[tokio::test]
async fn improve_prompt_uses_the_local_slot_and_keeps_tokens() {
    let e = env();
    // Not set: refused, nothing sent.
    let (st, _) = call(&e.app, "POST", "/api/prompt/improve", ROOT, Some(json!({ "text": "fix it @bob" }))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // A paid model cannot be put in the improve slot.
    let (st, _) = call(&e.app, "PUT", "/api/utility-slots/improve", ROOT, Some(json!({ "provider": "openai", "model_id": "gpt-4.1" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (good, hits) = mock("Please fix the failing test that \u{27E6}T0\u{27E7} reported.").await;
    let (st, v) = call(
        &e.app,
        "PUT",
        "/api/utility-slots/improve",
        ROOT,
        Some(json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": good })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, v) = call(&e.app, "POST", "/api/prompt/improve", ROOT, Some(json!({ "text": "fix the test @bob saw" }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["improved"], "Please fix the failing test that @bob reported.");
    assert_eq!(v["label"], "suggestion");
    assert_eq!(v["context_used"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // A reply that drops the token is not used.
    let (bad, _) = mock("Please fix the failing test.").await;
    call(&e.app, "PUT", "/api/utility-slots/improve", ROOT, Some(json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": bad }))).await;
    let (st, v) = call(&e.app, "POST", "/api/prompt/improve", ROOT, Some(json!({ "text": "fix the test @bob saw" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("unchanged"));
}
