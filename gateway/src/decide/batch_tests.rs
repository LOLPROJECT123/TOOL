//! Tests for the owner-only batch decision lane and empirical calibration (#28).

use super::batch::{
    empirical_calibration, parse_batch_request, MAX_BATCH_BODY_BYTES, MAX_BATCH_ITEMS,
    MIN_BIN_SAMPLES,
};
use super::{calibrate, routes, MIN_CALIBRATION_N, MODEL_FAILED_MSG};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{
    AgentPrincipal, DevicePrincipal, DeviceScope, Lineage, OwnerPrincipal, Principal,
};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootBATCHtoken0123456789abcdef0123456789";

struct Env {
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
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
    let app = with_principal(
        Router::new().nest("/api", routes()).with_state(state.clone()),
        Principal::Owner(OwnerPrincipal { session_id: None }),
    );
    Env {
        _dir: dir,
        state,
        app,
    }
}

fn with_principal(router: Router, p: Principal) -> Router {
    router.layer(axum::middleware::from_fn(
        move |mut req: axum::extract::Request, next: axum::middleware::Next| {
            let p = p.clone();
            async move {
                req.extensions_mut().insert(p);
                next.run(req).await
            }
        },
    ))
}

fn agent(agent_id: &str) -> Principal {
    Principal::Agent(AgentPrincipal {
        id: format!("p_{}", agent_id),
        agent_id: agent_id.into(),
        session_id: "s1".into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Lineage::default(),
    })
}

async fn send_json(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn mock_seq(responses: Vec<(&'static str, String)>) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let responses = Arc::new(responses);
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
            let responses = responses.clone();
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
                let idx = hits.fetch_add(1, Ordering::SeqCst);
                let (status, body) = responses
                    .get(idx)
                    .or_else(|| responses.last())
                    .cloned()
                    .unwrap();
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

async fn mock(reply: &str) -> (String, Arc<AtomicUsize>) {
    let body = json!({
        "choices": [ { "message": { "role": "assistant", "content": reply } } ],
        "usage": { "prompt_tokens": 12, "completion_tokens": 6 }
    })
    .to_string();
    mock_seq(vec![("200 OK", body)]).await
}

async fn set_decide(e: &Env, reply: &str) -> Arc<AtomicUsize> {
    let (base, hits) = mock(reply).await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&base), "owner")
        .unwrap();
    hits
}

fn choice(input: &str, labels: &[&str]) -> Value {
    json!({ "input": input, "choice": { "labels": labels } })
}

#[test]
fn parse_batch_request_rejects_bad_shapes() {
    assert!(parse_batch_request(&json!("not an object")).is_err());
    assert!(parse_batch_request(&json!([])).is_err());
    assert!(parse_batch_request(&json!({ "items": [], "extra": true })).is_err());
    assert!(parse_batch_request(&json!({ "items": [choice("a", &["x", "y"])], "extra": 1 })).is_err());
    assert!(parse_batch_request(&json!({ "items": [] })).is_err());
    let too_many: Vec<Value> = (0..=MAX_BATCH_ITEMS)
        .map(|i| choice(&format!("item {}", i), &["x", "y"]))
        .collect();
    assert!(parse_batch_request(&json!({ "items": too_many })).is_err());

    let ok_batch: Vec<Value> = (0..MAX_BATCH_ITEMS)
        .map(|i| choice(&format!("item {}", i), &["x", "y"]))
        .collect();
    assert_eq!(
        parse_batch_request(&json!({ "items": ok_batch }))
            .unwrap()
            .len(),
        MAX_BATCH_ITEMS
    );
}

#[tokio::test]
async fn invalid_second_item_rejects_entire_batch_before_calling_model() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"a","p_null":0.1}"#).await;
    let body = json!({
        "items": [
            choice("first valid", &["a", "b"]),
            { "input": "", "choice": { "labels": ["a", "b"] } },
            choice("third valid", &["a", "b"])
        ]
    });
    let (st, v) = send_json(&e.app, "/api/decide/batch", body).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let err = v["error"].as_str().unwrap_or("");
    assert!(err.contains("Item 1"), "expected index in error: {err}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn batch_is_owner_only_for_agents_and_devices() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"a","p_null":0.1}"#).await;
    let body = json!({ "items": [choice("hello", &["a", "b"])] });
    let callers = [
        agent("coder"),
        Principal::Device(DevicePrincipal {
            id: "d1".into(),
            name: "phone".into(),
            scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
            expires_at: i64::MAX,
        }),
    ];
    for caller in callers {
        let app = with_principal(
            Router::new().nest("/api", routes()).with_state(e.state.clone()),
            caller.clone(),
        );
        let (st, _) = send_json(&app, "/api/decide/batch", body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{caller:?}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Positive control: owner succeeds.
    let (st, v) = send_json(&e.app, "/api/decide/batch", body).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["total"], 1);
    assert_eq!(v["completed"], 1);
    assert_eq!(v["stopped_early"], false);
    assert_eq!(v["results"][0]["ok"], true);
    assert_eq!(v["results"][0]["decision"]["value"], "a");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn refusal_on_item_zero_returns_409_immediately() {
    let e = env();
    // decide slot intentionally unset.
    let body = json!({
        "items": [
            choice("first", &["a", "b"]),
            choice("second", &["a", "b"])
        ]
    });
    let (st, v) = send_json(&e.app, "/api/decide/batch", body).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["sent"], false);
}

#[tokio::test]
async fn batch_stops_early_on_later_gate_refusal() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":"a","p_null":0.1}"#).await;
    let canary = crate::egress::WORKSPACE_CANARY_TOKEN;
    let body = json!({
        "items": [
            choice("safe item", &["a", "b"]),
            choice(&format!("leak {}", canary), &["a", "b"]),
            choice("never reached", &["a", "b"])
        ]
    });
    let (st, v) = send_json(&e.app, "/api/decide/batch", body).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["total"], 3);
    assert_eq!(v["completed"], 1);
    assert_eq!(v["failed"], 0);
    assert_eq!(v["not_run"], 2);
    assert_eq!(v["stopped_early"], true);
    assert_eq!(v["stop_status"], 409);
    assert_eq!(
        v["stop_reason"],
        "A safety check stopped the call before anything was sent."
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_item_and_an_early_stop_are_counted_apart() {
    let e = env();
    let reply = json!({ "choices": [ { "message": { "role": "assistant", "content": r#"{"value":"a","p_null":0.9}"# } } ] });
    let (base, _hits) = mock_seq(vec![
        ("200 OK", reply.to_string()),
        ("500 Internal Server Error", "{}".to_string()),
    ])
    .await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&base), "owner").unwrap();
    let leak = format!("leak {}", crate::egress::WORKSPACE_CANARY_TOKEN);
    let items: Vec<Value> = ["unsure one", "fails", &leak, "never reached"].iter().map(|t| choice(t, &["a", "b"])).collect();
    let (st, v) = send_json(&e.app, "/api/decide/batch", json!({ "items": items })).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // The abstention got a reply, so it counts as completed.
    assert_eq!(v["results"][0]["abstained"], true);
    let counts = ["completed", "failed", "not_run", "total"].map(|k| v[k].as_u64().unwrap());
    assert_eq!(counts, [1, 1, 2, 4], "{v}");
}

#[tokio::test]
async fn batch_body_limit_is_enforced() {
    let e = env();
    let big = "x".repeat(MAX_BATCH_BODY_BYTES + 1024);
    let req = Request::builder()
        .method("POST")
        .uri("/api/decide/batch")
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"items":[{{"input":"{}","choice":{{"labels":["a","b"]}}}}]}}"#, big)))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn empirical_calibration_handles_invalid_sparse_and_laplace_smoothing() {
    let mut pts = Vec::new();
    // Put 25 points in bin 8 (stated 0.85, p_null 0.15): 20 right, 5 wrong.
    pts.extend(std::iter::repeat((0.15, true)).take(20));
    pts.extend(std::iter::repeat((0.15, false)).take(5));
    // Put 3 points in bin 3 (stated 0.35, p_null 0.65): fewer than MIN_BIN_SAMPLES.
    pts.extend(std::iter::repeat((0.65, true)).take(3));
    // Put 5 points in bin 9 (stated 1.0, p_null 0.0): all right.
    pts.extend(std::iter::repeat((0.0, true)).take(5));
    // Put 5 points in bin 0 (stated 0.0, p_null 1.0): all wrong.
    pts.extend(std::iter::repeat((1.0, false)).take(5));
    assert!(pts.len() >= MIN_CALIBRATION_N);
    let cal = calibrate(&pts);
    assert!(cal.enough);

    // Invalid p_null values.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 1.1] {
        let est = empirical_calibration(&cal, bad);
        assert_eq!(est.p_source, "invalid", "{bad}");
        assert_eq!(
            est.p_null_stated,
            bad.is_finite().then_some(bad),
            "p_null_stated mismatch for {bad}"
        );
        assert_eq!(est.calibrated_p_right, None);
        assert_eq!(est.calibrated_p_null, None);
        assert!(est.note.is_some());
    }

    // Hand-constructed NaN in bin.observed falls back to model-stated.
    let mut nan_cal = cal.clone();
    nan_cal.bins[8].observed = Some(f64::NAN);
    let est_nan_obs = empirical_calibration(&nan_cal, 0.15);
    assert_eq!(est_nan_obs.p_source, "model-stated");
    assert_eq!(est_nan_obs.p_null_stated, Some(0.15));
    assert_eq!(est_nan_obs.calibrated_p_right, None);
    assert_eq!(est_nan_obs.calibrated_p_null, None);

    // Not enough total samples.
    let small_cal = calibrate(&pts[..MIN_CALIBRATION_N - 1]);
    let est = empirical_calibration(&small_cal, 0.15);
    assert_eq!(est.p_source, "model-stated");
    assert_eq!(est.calibrated_p_right, None);
    assert_eq!(est.calibrated_p_null, None);

    // Bin with fewer than MIN_BIN_SAMPLES.
    let sparse = empirical_calibration(&cal, 0.65);
    assert_eq!(sparse.p_source, "model-stated");
    assert_eq!(sparse.bin_n, 3);
    assert!(sparse.bin_n < MIN_BIN_SAMPLES);
    assert_eq!(sparse.calibrated_p_right, None);

    // Valid bin 8: (20 + 1) / (25 + 2) = 21 / 27.
    let est8 = empirical_calibration(&cal, 0.15);
    assert_eq!(est8.p_source, "empirical-bin-laplace");
    assert_eq!(est8.bin_n, 25);
    assert_eq!(est8.brier, cal.brier);
    assert!(est8.note.is_none());
    let expected8 = 21.0 / 27.0;
    assert!((est8.calibrated_p_right.unwrap() - expected8).abs() < 1e-12);
    assert!((est8.calibrated_p_null.unwrap() - (1.0 - expected8)).abs() < 1e-12);

    // Boundary p_null = 0.0 -> bin 9: (5 + 1) / (5 + 2) = 6 / 7.
    let est_top = empirical_calibration(&cal, 0.0);
    assert_eq!(est_top.p_source, "empirical-bin-laplace");
    assert_eq!(est_top.bin_n, 5);
    assert!((est_top.calibrated_p_right.unwrap() - 6.0 / 7.0).abs() < 1e-12);

    // Boundary p_null = 1.0 -> bin 0: (0 + 1) / (5 + 2) = 1 / 7.
    let est_bot = empirical_calibration(&cal, 1.0);
    assert_eq!(est_bot.p_source, "empirical-bin-laplace");
    assert_eq!(est_bot.bin_n, 5);
    assert_eq!(est_bot.p_null_stated, Some(1.0));
    assert!((est_bot.calibrated_p_right.unwrap() - 1.0 / 7.0).abs() < 1e-12);
}

#[tokio::test]
async fn batch_supports_extract_schema_item() {
    let e = env();
    let hits = set_decide(&e, r#"{"value":{"name":"Ann","age":41},"p_null":0.1}"#).await;
    let body = json!({
        "items": [
            {
                "input": "Ann is 41 years old.",
                "extract": { "fields": { "name": "string", "age": "number" } }
            }
        ]
    });
    let (st, v) = send_json(&e.app, "/api/decide/batch", body).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["total"], 1);
    assert_eq!(v["completed"], 1);
    assert_eq!(v["stopped_early"], false);
    assert_eq!(v["results"][0]["ok"], true);
    assert_eq!(v["results"][0]["abstained"], false);
    assert_eq!(
        v["results"][0]["decision"]["value"],
        json!({ "name": "Ann", "age": 41 })
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn batch_continues_after_model_failed_and_scrubs_error() {
    let e = env();
    let ok_body = json!({
        "choices": [ { "message": { "role": "assistant", "content": r#"{"value":"b","p_null":0.1}"# } } ],
        "usage": { "prompt_tokens": 12, "completion_tokens": 6 }
    })
    .to_string();
    let (base, hits) = mock_seq(vec![
        (
            "500 Internal Server Error",
            r#"{"error":"LEAKY_INTERNAL_MODEL_TEXT"}"#.to_string(),
        ),
        ("200 OK", ok_body),
    ])
    .await;
    crate::spend::slots::set(&e.state.db, "decide", "ollama", "qwen3", Some(&base), "owner")
        .unwrap();

    let body = json!({
        "items": [
            choice("first fails", &["a", "b"]),
            choice("second succeeds", &["a", "b"])
        ]
    });
    let (st, v) = send_json(&e.app, "/api/decide/batch", body).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["total"], 2);
    assert_eq!(v["completed"], 1);
    assert_eq!(v["failed"], 1);
    assert_eq!(v["not_run"], 0);
    assert_eq!(v["stopped_early"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    assert_eq!(v["results"][0]["ok"], false);
    assert_eq!(v["results"][0]["abstained"], false);
    assert!(v["results"][0]["decision"].is_null());
    assert_eq!(v["results"][0]["error"], MODEL_FAILED_MSG);
    assert!(
        !v.to_string().contains("LEAKY_INTERNAL_MODEL_TEXT"),
        "leaked upstream error text: {v}"
    );

    assert_eq!(v["results"][1]["ok"], true);
    assert_eq!(v["results"][1]["abstained"], false);
    assert_eq!(v["results"][1]["decision"]["value"], "b");
}
