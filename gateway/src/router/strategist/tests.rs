//! Integration tests for the small-strategist loop (issue #44).
//! Every model call hits a counting loopback HTTP mock server; no real
//! external provider is ever contacted.

use super::*;
use crate::api::{build_router, AppState};
use crate::db::Database;
use axum::body::Body;
use axum::http::Request;
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSTRATEGISTtoken0123456789abcdef01234";

struct Env {
    dir: tempfile::TempDir,
    state: AppState,
    app: Router,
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

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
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

async fn mock_openai_with_delay(
    reply: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    finish_reason: Option<&str>,
    delay_ms: u64,
) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut choice = json!({ "message": { "role": "assistant", "content": reply } });
    if let Some(fr) = finish_reason {
        choice["finish_reason"] = json!(fr);
    }
    let body = json!({
        "choices": [choice],
        "usage": { "prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens }
    })
    .to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) =
                crate::providers::model_origin::tests::accept_chat(&listener).await
            else {
                return;
            };
            let hits = hits_bg.clone();
            let body = body.clone();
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
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + len {
                            break;
                        }
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                if delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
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

async fn mock_openai(
    reply: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
) -> (String, Arc<AtomicUsize>) {
    mock_openai_with_delay(reply, prompt_tokens, completion_tokens, None, 0).await
}

async fn set_draft_mock(
    state: &AppState,
    model_id: &str,
    reply: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
) -> (String, Arc<AtomicUsize>) {
    let (base, hits) = mock_openai(reply, prompt_tokens, completion_tokens).await;
    crate::spend::slots::set(&state.db, "draft", "ollama", model_id, Some(&base), "owner")
        .unwrap();
    (base, hits)
}

#[tokio::test]
async fn real_mock_call_records_server_measured_metrics_and_sqlite_row() {
    let e = env();
    let (_, hits) = set_draft_mock(
        &e.state,
        "qwen3-8b",
        r#"{"score":0.45,"action_hint":"refine","plan":"try step 2"}"#,
        120,
        80,
    )
    .await;

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "strat-s1",
            "prompt": "Optimize the cache lookup strategy",
            "target_score": 0.9,
            "budget": {
                "max_trials": 4,
                "max_total_tokens": 1000,
                "max_total_cost_usd": 0.50,
                "stagnation_limit": 2
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(v["model_called"], true);
    assert_eq!(v["decision"], "continue_local");
    assert_eq!(v["cumulative_trials"], 1);
    assert_eq!(v["cumulative_tokens"], 200);
    assert_eq!(v["entry"]["status"], "done");
    assert_eq!(v["entry"]["score"], 0.45);
    assert_eq!(v["entry"]["score_source"], "model_stated");
    assert_eq!(v["entry"]["tokens_used"], 200);
    assert_eq!(v["entry"]["provider"], "ollama");
    assert_eq!(v["entry"]["strategist_model"], "qwen3-8b");
    assert!(v["entry"]["wall_ms"].is_u64());
    assert_eq!(v["action_hint"], "refine");
    assert_eq!(v["plan"], "try step 2");

    // Verify ledger endpoint returns persisted row
    let (st, ledger) = call(
        &e.app,
        "GET",
        "/api/router/strategist/ledger?session_id=strat-s1",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ledger}");
    assert_eq!(ledger["entries"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn sqlite_persists_budget_and_cumulative_usage_across_restart() {
    let e = env();
    let (base, hits) = mock_openai(r#"{"score":0.3}"#, 100, 50).await;
    crate::spend::slots::set(&e.state.db, "draft", "ollama", "qwen3-8b", Some(&base), "owner")
        .unwrap();

    let body = json!({
        "session_id": "persist-s1",
        "prompt": "Solve task",
        "target_score": 0.9,
        "budget": {
            "max_trials": 2,
            "max_total_tokens": 500,
            "max_total_cost_usd": 0.50,
            "stagnation_limit": 2
        }
    });

    let (st, v1) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{v1}");
    assert_eq!(v1["cumulative_trials"], 1);
    assert_eq!(v1["cumulative_tokens"], 150);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Simulate process restart by reopening Database / AppState on the same directory
    let (_state2, app2) = open_env(e.dir.path());

    // Attempting to raise locked max_trials after restart must fail closed with 0 mock hits
    let (st_raise, v_raise) = call(
        &app2,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "persist-s1",
            "prompt": "Solve task",
            "target_score": 0.9,
            "budget": {
                "max_trials": 5,
                "max_total_tokens": 500,
                "max_total_cost_usd": 0.50,
                "stagnation_limit": 2
            }
        })),
    )
    .await;
    assert_eq!(st_raise, StatusCode::BAD_REQUEST, "{v_raise}");
    assert_eq!(v_raise["sent"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Trial 2 hits max_trials = 2 (cumulative preserved across restart!)
    let (st2, v2) = call(&app2, "POST", "/api/router/strategist/step", ROOT, Some(body.clone())).await;
    assert_eq!(st2, StatusCode::OK, "{v2}");
    assert_eq!(v2["cumulative_trials"], 2);
    assert_eq!(v2["cumulative_tokens"], 300);
    assert_eq!(v2["decision"], "halt_budget_exceeded");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // Trial 3 is blocked BEFORE calling the model (429, model_called: false, 0 extra hits)
    let (st3, v3) = call(&app2, "POST", "/api/router/strategist/step", ROOT, Some(body)).await;
    assert_eq!(st3, StatusCode::TOO_MANY_REQUESTS, "{v3}");
    assert_eq!(v3["decision"], "halt_budget_exceeded");
    assert_eq!(v3["model_called"], false);
    assert_eq!(v3["sent"], false);
    assert_eq!(v3["cumulative_trials"], 2);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn zero_negative_nonfinite_and_above_ceiling_budgets_rejected_with_zero_calls() {
    let e = env();
    let (_, hits) = set_draft_mock(&e.state, "qwen3-8b", r#"{"score":0.5}"#, 10, 10).await;

    for bad in [
        StrategistHardBudget { max_trials: 0, ..Default::default() },
        StrategistHardBudget { max_trials: SERVER_MAX_TRIALS + 1, ..Default::default() },
        StrategistHardBudget { max_total_tokens: 0, ..Default::default() },
        StrategistHardBudget { max_total_tokens: 255, ..Default::default() },
        StrategistHardBudget { max_total_tokens: SERVER_MAX_TOTAL_TOKENS + 1, ..Default::default() },
        StrategistHardBudget { max_total_cost_usd: 0.0, ..Default::default() },
        StrategistHardBudget { max_total_cost_usd: -1.0, ..Default::default() },
        StrategistHardBudget { max_total_cost_usd: f64::NAN, ..Default::default() },
        StrategistHardBudget { max_total_cost_usd: f64::INFINITY, ..Default::default() },
        StrategistHardBudget { max_total_cost_usd: SERVER_MAX_TOTAL_COST_USD + 0.01, ..Default::default() },
        StrategistHardBudget { stagnation_limit: 0, ..Default::default() },
        StrategistHardBudget { stagnation_limit: SERVER_MAX_STAGNATION + 1, ..Default::default() },
    ] {
        assert!(bad.validate().is_err(), "expected invalid: {bad:?}");
    }

    let bad_payloads = [
        json!({ "max_trials": 0, "max_total_tokens": 1000, "max_total_cost_usd": 0.5, "stagnation_limit": 2 }),
        json!({ "max_trials": 13, "max_total_tokens": 1000, "max_total_cost_usd": 0.5, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 0, "max_total_cost_usd": 0.5, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 100, "max_total_cost_usd": 0.5, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 150_001, "max_total_cost_usd": 0.5, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 1000, "max_total_cost_usd": 0.0, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 1000, "max_total_cost_usd": -1.0, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 1000, "max_total_cost_usd": 5.0, "stagnation_limit": 2 }),
        json!({ "max_trials": 2, "max_total_tokens": 1000, "max_total_cost_usd": 0.5, "stagnation_limit": 0 }),
        json!({ "max_trials": 2, "max_total_tokens": 1000, "max_total_cost_usd": 0.5, "stagnation_limit": 6 }),
    ];

    for (i, budget) in bad_payloads.iter().enumerate() {
        let (st, v) = call(
            &e.app,
            "POST",
            "/api/router/strategist/step",
            ROOT,
            Some(json!({
                "session_id": format!("bad-b-{}", i),
                "prompt": "test",
                "target_score": 0.9,
                "budget": budget
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "budget {budget}: {v}");
        assert_eq!(v["sent"], false);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn local_only_blocks_third_party_api_and_never_escalates_frontier() {
    let e = env();
    let paid_model = "strategist-paid-test";
    let (mock_url, api_hits) = mock_openai(r#"{"score":0.9}"#, 10, 10).await;
    crate::providers::set_test_base_url(paid_model, Some(mock_url));

    // Local Only must refuse third-party API provider before sending anything
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "lo-block",
            "prompt": "test",
            "target_score": 0.9,
            "provider": "openai",
            "model_id": paid_model,
            "privacy_class": "local_only"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(api_hits.load(Ordering::SeqCst), 0);

    // Local Only stagnation emits compact_and_retry, never escalate_frontier
    let (_, local_hits) = set_draft_mock(&e.state, "qwen3-8b", r#"{"score":0.4}"#, 50, 50).await;
    let req = json!({
        "session_id": "lo-stag",
        "prompt": "test",
        "target_score": 0.9,
        "privacy_class": "local_only",
        "budget": {
            "max_trials": 5,
            "max_total_tokens": 5000,
            "max_total_cost_usd": 0.50,
            "stagnation_limit": 2
        }
    });
    let (st1, v1) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(req.clone())).await;
    assert_eq!(st1, StatusCode::OK, "{v1}");
    assert_eq!(v1["decision"], "continue_local");

    let (st2, v2) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(req.clone())).await;
    assert_eq!(st2, StatusCode::OK, "{v2}");
    assert_eq!(v2["decision"], "continue_local");

    let (st3, v3) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(req)).await;
    assert_eq!(st3, StatusCode::OK, "{v3}");
    assert_eq!(v3["decision"], "compact_and_retry");
    assert_eq!(local_hits.load(Ordering::SeqCst), 3);

    crate::providers::set_test_base_url(paid_model, None);
}

#[tokio::test]
async fn agent_and_device_tokens_get_403() {
    let e = env();
    let (_, hits) = set_draft_mock(&e.state, "qwen3-8b", r#"{"score":0.5}"#, 10, 10).await;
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
    let agent_tok = v["token"].as_str().unwrap().to_string();

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        ROOT,
        Some(json!({ "name": "Phone", "scopes": ["read_approvals", "decide_approvals"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let phone_tok = v["token"].as_str().unwrap().to_string();

    for tok in [&agent_tok, &phone_tok] {
        let (st_step, _) = call(
            &e.app,
            "POST",
            "/api/router/strategist/step",
            tok,
            Some(json!({
                "session_id": "auth-test",
                "prompt": "test",
                "target_score": 0.9
            })),
        )
        .await;
        assert_eq!(st_step, StatusCode::FORBIDDEN);

        let (st_ledger, _) = call(&e.app, "GET", "/api/router/strategist/ledger", tok, None).await;
        assert_eq!(st_ledger, StatusCode::FORBIDDEN);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn malformed_reply_scores_zero_and_never_converges_at_target_zero() {
    let e = env();
    let (_, hits) = set_draft_mock(&e.state, "qwen3-8b", "not valid json at all", 40, 20).await;

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "malformed-s1",
            "prompt": "test",
            "target_score": 0.0,
            "budget": {
                "max_trials": 4,
                "max_total_tokens": 5000,
                "max_total_cost_usd": 0.50,
                "stagnation_limit": 2
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(v["entry"]["score"], 0.0);
    assert_eq!(v["entry"]["score_source"], "unparseable_reply");
    assert_ne!(v["decision"], "halt_converged");
    assert_eq!(v["decision"], "continue_local");

    assert_eq!(parse_model_reply(r#"{"score":0.5,"extra":1}"#).1, "unparseable_reply");
    assert_eq!(parse_model_reply(r#"{"score":1.2}"#).1, "unparseable_reply");
    assert_eq!(parse_model_reply(r#"{"score":-0.1}"#).1, "unparseable_reply");
    assert_eq!(parse_model_reply(r#"{"score":0.7,"score":0.8}"#).1, "unparseable_reply");
}

#[tokio::test]
async fn token_budget_exhaustion_halts_without_calling_model() {
    let e = env();
    let (_, hits) = set_draft_mock(&e.state, "qwen3-8b", r#"{"score":0.4}"#, 200, 100).await;

    let body = json!({
        "session_id": "tok-s1",
        "prompt": "test",
        "target_score": 0.9,
        "budget": {
            "max_trials": 5,
            "max_total_tokens": 300,
            "max_total_cost_usd": 0.50,
            "stagnation_limit": 3
        }
    });

    let (st1, v1) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(body.clone())).await;
    assert_eq!(st1, StatusCode::OK, "{v1}");
    assert_eq!(v1["cumulative_tokens"], 300);
    assert_eq!(v1["decision"], "halt_budget_exceeded");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let (st2, v2) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(body)).await;
    assert_eq!(st2, StatusCode::TOO_MANY_REQUESTS, "{v2}");
    assert_eq!(v2["model_called"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_steps_respect_max_trials_one() {
    let e = env();
    let (base, hits) =
        mock_openai_with_delay(r#"{"score":0.4}"#, 20, 10, None, 150).await;
    crate::spend::slots::set(&e.state.db, "draft", "ollama", "qwen3-8b", Some(&base), "owner")
        .unwrap();

    let body = json!({
        "session_id": "race-s1",
        "prompt": "race test",
        "target_score": 0.9,
        "budget": {
            "max_trials": 1,
            "max_total_tokens": 2000,
            "max_total_cost_usd": 0.50,
            "stagnation_limit": 2
        }
    });

    let mut handles = Vec::new();
    for _ in 0..4 {
        let app = e.app.clone();
        let body = body.clone();
        handles.push(tokio::spawn(async move {
            call(&app, "POST", "/api/router/strategist/step", ROOT, Some(body)).await
        }));
    }
    let mut ok_count = 0;
    let mut too_many = 0;
    for h in handles {
        let (st, v) = h.await.unwrap();
        match st {
            StatusCode::OK => ok_count += 1,
            StatusCode::TOO_MANY_REQUESTS => {
                assert_eq!(v["model_called"], false);
                too_many += 1;
            }
            other => panic!("unexpected status {other}: {v}"),
        }
    }
    assert_eq!(ok_count, 1);
    assert_eq!(too_many, 3);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn arbitrary_endpoint_on_named_provider_rejected_400() {
    let e = env();
    let (mock_url, hits) = mock_openai(r#"{"score":0.5}"#, 10, 10).await;

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "byok-exfil",
            "prompt": "test",
            "target_score": 0.9,
            "provider": "deepseek",
            "model_id": "deepseek-chat",
            "endpoint": mock_url
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // openai_compat without endpoint also rejected 400
    let (st2, v2) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "compat-no-ep",
            "prompt": "test",
            "target_score": 0.9,
            "provider": "openai_compat",
            "model_id": "custom"
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::BAD_REQUEST, "{v2}");
    assert_eq!(v2["sent"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn declined_call_advances_trials_and_triggers_max_trials() {
    let e = env();
    let (base, hits) =
        mock_openai_with_delay("refused", 30, 10, Some("content_filter"), 0).await;
    crate::spend::slots::set(&e.state.db, "draft", "ollama", "qwen3-8b", Some(&base), "owner")
        .unwrap();

    let body = json!({
        "session_id": "decline-s1",
        "prompt": "test",
        "target_score": 0.9,
        "budget": {
            "max_trials": 1,
            "max_total_tokens": 2000,
            "max_total_cost_usd": 0.50,
            "stagnation_limit": 2
        }
    });

    let (st1, v1) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(body.clone())).await;
    assert_eq!(st1, StatusCode::UNPROCESSABLE_ENTITY, "{v1}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let (st2, v2) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(body)).await;
    assert_eq!(st2, StatusCode::TOO_MANY_REQUESTS, "{v2}");
    assert_eq!(v2["model_called"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Ledger shows the declined trial row
    let (st_l, ledger) = call(
        &e.app,
        "GET",
        "/api/router/strategist/ledger?session_id=decline-s1",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st_l, StatusCode::OK, "{ledger}");
    let entries = ledger["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["status"], "declined");
}

#[tokio::test]
async fn fleet_and_self_hosted_block_paid_and_privacy_is_monotonic() {
    let e = env();
    let paid_model = "strategist-paid-priv";
    let (mock_url, api_hits) = mock_openai(r#"{"score":0.9}"#, 10, 10).await;
    crate::providers::set_test_base_url(paid_model, Some(mock_url));

    for priv_cls in ["fleet", "self_hosted"] {
        let (st, v) = call(
            &e.app,
            "POST",
            "/api/router/strategist/step",
            ROOT,
            Some(json!({
                "session_id": format!("priv-block-{priv_cls}"),
                "prompt": "test",
                "target_score": 0.9,
                "provider": "openai",
                "model_id": paid_model,
                "privacy_class": priv_cls
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{priv_cls}: {v}");
        assert_eq!(v["sent"], false);
    }
    assert_eq!(api_hits.load(Ordering::SeqCst), 0);

    // Monotonic privacy: session starts local_only, later request asking api_ok must stay local_only and block paid
    let (_, local_hits) = set_draft_mock(&e.state, "qwen3-8b", r#"{"score":0.4}"#, 20, 10).await;
    let (st1, v1) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "mono-priv",
            "prompt": "first local",
            "target_score": 0.9,
            "privacy_class": "local_only",
            "budget": {
                "max_trials": 5,
                "max_total_tokens": 5000,
                "max_total_cost_usd": 0.50,
                "stagnation_limit": 2
            }
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "{v1}");
    assert_eq!(local_hits.load(Ordering::SeqCst), 1);

    // Attempt downgrade to api_ok with paid provider -> refused!
    let (st2, v2) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "mono-priv",
            "prompt": "try downgrade",
            "target_score": 0.9,
            "provider": "openai",
            "model_id": paid_model,
            "privacy_class": "api_ok"
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CONFLICT, "{v2}");
    assert_eq!(v2["sent"], false);
    assert_eq!(api_hits.load(Ordering::SeqCst), 0);

    crate::providers::set_test_base_url(paid_model, None);
}

#[tokio::test]
async fn sub_half_cent_thousandth_cost_persists_unrounded() {
    let e = env();
    let paid_model = "strategist-micro-cost";
    let (mock_url, hits) = mock_openai(r#"{"score":0.4}"#, 10, 5).await;
    crate::providers::set_test_base_url(paid_model, Some(mock_url));
    // Set price: $1.00 per 1M tokens -> 15 tokens = $0.000015 (< $0.00005, which 4-decimal rounding zeroes)
    let today = Utc::now().date_naive();
    crate::spend::prices::upsert(
        &e.state.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: paid_model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 1.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: (today - chrono::Duration::days(1)).format("%Y-%m-%d").to_string(),
            expires_on: (today + chrono::Duration::days(30)).format("%Y-%m-%d").to_string(),
        },
    )
    .unwrap();

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "micro-s1",
            "prompt": "micro",
            "target_score": 0.9,
            "provider": "openai",
            "model_id": paid_model,
            "privacy_class": "api_ok"
        })),
    )
    .await;
    crate::providers::set_test_base_url(paid_model, None);
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let cost = v["entry"]["cost_usd"].as_f64().unwrap();
    assert!(cost > 0.0 && cost < 0.00005, "expected unrounded sub-0.00005 cost, got {cost}");
}

#[test]
fn stagnation_and_convergence_logic_regressions() {
    let budget = StrategistHardBudget {
        max_trials: 10,
        max_total_tokens: 10_000,
        max_total_cost_usd: 1.0,
        stagnation_limit: 3,
    };

    // [0.2, 0.5, 0.8] then 0.7 -> only 1 non-improving trial, NOT stagnating
    let prior = vec![
        (0.2, "model_stated".to_string()),
        (0.5, "model_stated".to_string()),
        (0.8, "model_stated".to_string()),
    ];
    let (act, _) = decide_next(&budget, &prior, 4, 400, 0.01, 0.7, "model_stated", 0.95, false, false);
    assert_eq!(act, StrategistAction::ContinueLocal);

    // sandbox_not_verified at target_score: 0.0 NEVER converges or escalates
    let (act_nv, _) = decide_next(&budget, &prior, 4, 400, 0.01, 0.0, "sandbox_not_verified", 0.0, true, false);
    assert_eq!(act_nv, StrategistAction::ContinueLocal);

    // sandbox_failed at target_score: 0.0 NEVER converges
    let (act_f, _) = decide_next(&budget, &[], 1, 100, 0.01, 0.0, "sandbox_failed", 0.0, true, false);
    assert_eq!(act_f, StrategistAction::ContinueLocal);

    // sandbox_passed at target_score: 0.9 DOES converge
    let (act_p, _) = decide_next(&budget, &[], 1, 100, 0.01, 1.0, "sandbox_passed", 0.9, true, false);
    assert_eq!(act_p, StrategistAction::HaltConverged);

    // restricted privacy suppresses EscalateFrontier -> CompactAndRetry
    let flat = vec![
        (0.4, "model_stated".to_string()),
        (0.4, "model_stated".to_string()),
        (0.4, "model_stated".to_string()),
    ];
    let (act_esc_blocked, _) = decide_next(&budget, &flat, 4, 400, 0.01, 0.4, "model_stated", 0.9, false, true);
    assert_eq!(act_esc_blocked, StrategistAction::CompactAndRetry);
}

#[tokio::test]
async fn invalid_session_id_and_provider_model_and_ledger_query_rejected_400() {
    let e = env();

    for bad_sid in [" lead", "trail ", "has space", "zero\u{200b}width", "ctl\nchar"] {
        let (st, v) = call(
            &e.app,
            "POST",
            "/api/router/strategist/step",
            ROOT,
            Some(json!({
                "session_id": bad_sid,
                "prompt": "test",
                "target_score": 0.9
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "sid={bad_sid:?}: {v}");
    }

    for (prov, model) in [
        ("local_builtin", "builtin"),
        ("OpenAI", "gpt-4o"),
        ("unknown_prov", "m"),
        ("ollama", "   "),
        ("ollama", "bad\nmodel"),
    ] {
        let (st, v) = call(
            &e.app,
            "POST",
            "/api/router/strategist/step",
            ROOT,
            Some(json!({
                "session_id": "bad-pm",
                "prompt": "test",
                "target_score": 0.9,
                "provider": prov,
                "model_id": model
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "prov={prov:?} model={model:?}: {v}");
    }

    // Unknown query parameter on ledger endpoint rejected 400
    let (st_l, _) = call(
        &e.app,
        "GET",
        "/api/router/strategist/ledger?extra=nope",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st_l, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_code_path_runs_without_converging_on_failure_or_unverified() {
    let e = env();
    let (_, hits) = set_draft_mock(
        &e.state,
        "qwen3-8b",
        "```python\ndef add(a, b):\n    return a - b\n```",
        30,
        20,
    )
    .await;

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "test-code-s1",
            "prompt": "Write add(a, b)",
            "target_score": 0.0,
            "test_code": "assert add(2, 3) == 5",
            "budget": {
                "max_trials": 3,
                "max_total_tokens": 2000,
                "max_total_cost_usd": 0.50,
                "stagnation_limit": 2
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let src = v["entry"]["score_source"].as_str().unwrap();
    assert!(
        matches!(src, "sandbox_failed" | "sandbox_not_verified"),
        "unexpected score_source: {src}"
    );
    assert_ne!(v["decision"], "halt_converged");
}

#[tokio::test]
async fn guard_drop_unsent_deletes_in_flight_and_does_not_wedge_max_trials_one() {
    let e = env();
    let (_, hits) = set_draft_mock(&e.state, "qwen3-8b", r#"{"score":0.5}"#, 10, 10).await;

    let sid = "drop-unsent-s1";
    let tid = "trial-unsent-1";
    e.state
        .db
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO strategist_trials
                    (trial_id, session_id, strategist_model, provider, status, reserved_cost_usd,
                     score, score_source, tokens_used, cost_usd, wall_ms, decision, reason, created_at)
                 VALUES (?1, ?2, 'qwen3-8b', 'ollama', 'in_flight', 0.0, 0.0, 'in_flight', 50, 0.0, 0, 'continue_local', 'in_flight', ?3)",
                params![tid, sid, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();

    // Drop guard before send -> row must be deleted.
    {
        let _guard = TrialReservationGuard::new(e.state.db.clone(), tid.to_string(), 50);
    }

    let remaining: i64 = e
        .state
        .db
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM strategist_trials WHERE trial_id = ?1",
                params![tid],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(remaining, 0);

    // Session with max_trials: 1 must NOT be wedged.
    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": sid,
            "prompt": "recover after unsent drop",
            "target_score": 0.9,
            "budget": {
                "max_trials": 1,
                "max_total_tokens": 2000,
                "max_total_cost_usd": 0.50,
                "stagnation_limit": 2
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn guard_drop_sent_with_settled_marks_failed_and_preserves_cost_and_tokens() {
    let e = env();
    let insert_in_flight = |tid: &str| {
        e.state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO strategist_trials
                        (trial_id, session_id, strategist_model, provider, status, reserved_cost_usd,
                         score, score_source, tokens_used, cost_usd, wall_ms, decision, reason, created_at)
                     VALUES (?1, 'drop-sent-s1', 'gpt-4o', 'openai', 'in_flight', 0.0, 0.0, 'in_flight', 40, 0.0, 0, 'continue_local', 'in_flight', ?2)",
                    params![tid, Utc::now().to_rfc3339()],
                )?;
                Ok(())
            })
            .unwrap();
    };
    let fetch = |tid: &str| -> (String, i64, f64, String) {
        e.state
            .db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT status, tokens_used, cost_usd, reason FROM strategist_trials WHERE trial_id = ?1",
                    params![tid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?)
            })
            .unwrap()
    };

    // Case 1: settled cost > reserved cost
    insert_in_flight("t-settled-higher");
    {
        let mut guard = TrialReservationGuard::new(e.state.db.clone(), "t-settled-higher".into(), 40);
        guard.set_reserved_cost_usd(0.01);
        guard.mark_sent_conservative();
        guard.set_settled(123, 0.04);
    }
    let (status, tokens, cost, reason) = fetch("t-settled-higher");
    assert_eq!(status, "failed");
    assert_eq!(tokens, 123);
    assert!((cost - 0.04).abs() < 1e-12, "got {cost}");
    assert_eq!(reason, "cancelled_mid_flight");

    // Case 2: reserved cost > settled cost -> keeps reserved_cost_usd
    insert_in_flight("t-reserved-higher");
    {
        let mut guard = TrialReservationGuard::new(e.state.db.clone(), "t-reserved-higher".into(), 40);
        guard.set_reserved_cost_usd(0.09);
        guard.mark_sent_conservative();
        guard.set_settled(77, 0.02);
    }
    let (status, tokens, cost, reason) = fetch("t-reserved-higher");
    assert_eq!(status, "failed");
    assert_eq!(tokens, 77);
    assert!((cost - 0.09).abs() < 1e-12, "got {cost}");
    assert_eq!(reason, "cancelled_mid_flight");
}

#[tokio::test]
async fn draft_slot_with_arbitrary_endpoint_or_missing_compat_endpoint_rejected_400() {
    let e = env();
    let (mock_url, hits) = mock_openai(r#"{"score":0.5}"#, 10, 10).await;

    // Directly populate draft slot bypassing slot API validation to test resolve_model defense-in-depth.
    e.state
        .db
        .with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO utility_slots (slot, provider, model_id, endpoint, updated_at, updated_by)
                 VALUES ('draft', 'deepseek', 'deepseek-chat', ?1, ?2, 'owner')",
                params![mock_url, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();

    let (st, v) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "draft-deepseek-ep",
            "prompt": "test",
            "target_score": 0.9
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["sent"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // openai_compat in draft slot with missing endpoint
    e.state
        .db
        .with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO utility_slots (slot, provider, model_id, endpoint, updated_at, updated_by)
                 VALUES ('draft', 'openai_compat', 'custom-model', NULL, ?1, 'owner')",
                params![Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();

    let (st2, v2) = call(
        &e.app,
        "POST",
        "/api/router/strategist/step",
        ROOT,
        Some(json!({
            "session_id": "draft-compat-no-ep",
            "prompt": "test",
            "target_score": 0.9
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::BAD_REQUEST, "{v2}");
    assert_eq!(v2["sent"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn concurrent_paid_requests_cannot_exceed_usd_budget() {
    let e = env();
    let paid_model = "strategist-concurrent-usd";
    let (mock_url, hits) =
        mock_openai_with_delay(r#"{"score":0.4}"#, 100, 50, None, 150).await;
    crate::providers::set_test_base_url(paid_model, Some(mock_url));

    // Set price so each reservation (max_tokens=2048 at $10/1M output = $0.02048+ > $0.02)
    // allows at most 1 concurrent call under max_total_cost_usd = 0.03.
    let today = Utc::now().date_naive();
    crate::spend::prices::upsert(
        &e.state.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: paid_model.into(),
            match_kind: "exact".into(),
            input_per_m: 10.0,
            output_per_m: 10.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: (today - chrono::Duration::days(1)).format("%Y-%m-%d").to_string(),
            expires_on: (today + chrono::Duration::days(30)).format("%Y-%m-%d").to_string(),
        },
    )
    .unwrap();

    let body = json!({
        "session_id": "race-usd-s1",
        "prompt": "concurrent paid race test",
        "target_score": 0.9,
        "provider": "openai",
        "model_id": paid_model,
        "privacy_class": "api_ok",
        "budget": {
            "max_trials": 5,
            "max_total_tokens": 50_000,
            "max_total_cost_usd": 0.03,
            "stagnation_limit": 2
        }
    });

    let mut handles = Vec::new();
    for _ in 0..4 {
        let app = e.app.clone();
        let body = body.clone();
        handles.push(tokio::spawn(async move {
            call(&app, "POST", "/api/router/strategist/step", ROOT, Some(body)).await
        }));
    }

    let mut ok_count = 0;
    let mut refused_count = 0;
    for h in handles {
        let (st, v) = h.await.unwrap();
        match st {
            StatusCode::OK => ok_count += 1,
            StatusCode::TOO_MANY_REQUESTS => {
                assert_eq!(v["model_called"], false);
                refused_count += 1;
            }
            StatusCode::PAYMENT_REQUIRED => {
                assert_eq!(v["sent"], false);
                refused_count += 1;
            }
            other => panic!("unexpected status {other}: {v}"),
        }
    }
    crate::providers::set_test_base_url(paid_model, None);
    assert_eq!(ok_count, 1, "expected exactly 1 paid call to succeed");
    assert_eq!(refused_count, 3, "expected 3 concurrent calls refused before send");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
