//! `/v1/embeddings` through the real router. Stand-in servers only.

use crate::api::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ROOT: &str = "rootV1EMBEDtoken0123456789abcdef012345";
/// Put into the texts; nothing TOOL writes may hold it.
const MARK: &str = "embedmark7Qz";

struct Env {
    db: Database,
    app: Router,
    dir: crate::test_folders::Folder,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = GatewayConfig::default();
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
    Env { db, app: build_router(state), dir: dir.into() }
}

async fn send(e: &Env, token: &str, content_type: &str, body: String) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/embeddings")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn embed(e: &Env, body: &Value) -> (StatusCode, Value) {
    send(e, ROOT, "application/json", body.to_string()).await
}

/// The bodies of the requests for embeddings that reached the stand-in.
type Bodies = Arc<Mutex<Vec<Value>>>;

/// A stand-in engine for `model`. To a request for embeddings it gives the
/// vector `[i, -2]` for text `i`, or `fails` with an error that quotes it. It
/// gives no token count when the model's name ends in `-uncounted`.
async fn stand_in(model: &str, fails: bool) -> Bodies {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies: Bodies = Default::default();
    let kept = bodies.clone();
    let counted = !model.ends_with("-uncounted");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let kept = kept.clone();
            tokio::spawn(async move {
                let (mut got, mut part) = (Vec::new(), [0u8; 8192]);
                let body: Value = loop {
                    let n = sock.read(&mut part).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    got.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    let Some(head) = text.find("\r\n\r\n") else { continue };
                    if let Ok(body) = serde_json::from_slice(&got[head + 4..]) {
                        break body;
                    }
                };
                let count = body["input"].as_array().map_or(0, Vec::len);
                kept.lock().unwrap().push(body.clone());
                let data: Vec<Value> = (0..count).map(|i| json!({ "index": i, "embedding": [i as f64, -2.0] })).collect();
                let (status, answer) = if fails {
                    ("500 Internal Server Error", json!({ "error": body.to_string() }))
                } else if counted {
                    ("200 OK", json!({ "data": data, "usage": { "prompt_tokens": 9 } }))
                } else {
                    ("200 OK", json!({ "data": data }))
                };
                let answer = answer.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = sock.write_all(response.as_bytes()).await;
            });
        }
    });
    crate::providers::set_test_base_url(model, Some(format!("http://{addr}/v1")));
    bodies
}

fn asking(model: &str, input: Value) -> Value {
    json!({ "model": model, "provider": "ollama", "input": input })
}

fn count(e: &Env, from: &str) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {from}"), [], |r| r.get(0))?)).unwrap()
}

/// Recorded turns. A background thread writes them, so it is waited for.
fn turns(e: &Env) -> i64 {
    crate::trace_log::store::Recorder::global().flush();
    count(e, "trace_spans WHERE kind = 'turn'")
}

fn untouched(e: &Env, to: &Bodies, what: &str) {
    assert!(to.lock().unwrap().is_empty(), "{what}: something was sent");
    assert_eq!(count(e, "spend_ledger"), 0, "{what}: spend was reserved");
    assert_eq!(count(e, "usage_ledger"), 0, "{what}: usage was recorded");
    assert_eq!(turns(e), 0, "{what}: a turn was recorded");
}

#[tokio::test]
async fn texts_get_vectors_and_are_counted_but_not_kept() {
    let e = env();
    let model = "v1embed-reply";
    let to = stand_in(model, false).await;
    // Made here, so that no file holds something shaped like a token.
    let token = format!("ghp_{}", "A1b2".repeat(9));
    let mut body = asking(model, json!([format!("{MARK} one"), format!("{MARK} {token}")]));
    body["top_p"] = json!(1);
    body["user"] = json!("someone");
    let (st, reply) = embed(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["object"], "list");
    assert_eq!(reply["model"], model);
    assert_eq!(
        reply["data"],
        json!([
            { "object": "embedding", "index": 0, "embedding": [0.0, -2.0] },
            { "object": "embedding", "index": 1, "embedding": [1.0, -2.0] }
        ])
    );
    assert_eq!(reply["usage"]["prompt_tokens"], 9);
    assert_eq!(reply["usage"]["total_tokens"], 9);
    let telemetry = &reply["harness_telemetry"];
    assert_eq!(telemetry["provider_used"], "ollama");
    assert_eq!(telemetry["dimensions"], 2);
    assert_eq!(telemetry["ignored_fields"], json!(["top_p"]));
    assert_eq!(telemetry["redacted_inputs"], json!([1]));
    assert!(telemetry.get("tokens_estimated").is_none());
    assert!(!to.lock().unwrap()[0].to_string().contains(&token), "the token was sent");

    let rows = e.db.list_usage(Some("external-v1-proxy")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].input_tokens, rows[0].output_tokens, rows[0].residency.as_str()), (9, 0, "Local"));
    assert_eq!(rows[0].cache.ttft_source.as_deref(), Some("estimated"), "shown as not measured");
    assert_eq!(count(&e, "spend_ledger"), 1);
    assert_eq!(turns(&e), 1);
    // Neither the database nor a file beside it holds the texts.
    for file in std::fs::read_dir(e.dir.path()).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            assert!(!bytes.windows(MARK.len()).any(|w| w == MARK.as_bytes()), "{}", path.display());
        }
    }
}

#[tokio::test]
async fn one_text_in_base64_also_for_a_local_only_request() {
    let e = env();
    let model = "v1embed-base64";
    let to = stand_in(model, false).await;
    let mut body = asking(model, json!("one"));
    body["encoding_format"] = json!("base64");
    body["privacy_class"] = json!("local_only");
    let (st, reply) = embed(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    // 0.0 and -2.0 as little-endian 32-bit floats.
    assert_eq!(reply["data"][0]["embedding"], "AAAAAAAAAMA=");
    assert_eq!(to.lock().unwrap()[0]["input"], json!(["one"]));
}

#[tokio::test]
async fn the_level_asked_for_is_the_one_recorded() {
    let model = "v1embed-level";
    let _to = stand_in(model, false).await;
    // An unknown word counts as Local Only.
    for (asked, recorded) in [(None, "api_ok"), (Some("local_only"), "local_only"), (Some("Secret"), "local_only")] {
        let e = env();
        let mut body = asking(model, json!("one"));
        body["privacy_class"] = json!(asked);
        let (st, reply) = embed(&e, &body).await;
        assert_eq!(st, StatusCode::OK, "{asked:?}: {reply}");
        assert_eq!(turns(&e), 1);
        let level: String = e
            .db
            .with_conn(|c| Ok(c.query_row("SELECT privacy_class FROM trace_spans WHERE kind = 'turn'", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(level, recorded, "{asked:?}");
    }
}

#[tokio::test]
async fn a_field_set_to_null_is_not_named() {
    let e = env();
    let model = "v1embed-null";
    let _to = stand_in(model, false).await;
    let mut body = asking(model, json!("hi"));
    for field in ["top_p", "seed", "encoding_format", "dimensions"] {
        body[field] = Value::Null;
    }
    let (st, reply) = embed(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["harness_telemetry"]["ignored_fields"], json!([]));
    assert!(reply["harness_telemetry"].get("ignored_fields_more").is_none());
}

#[tokio::test]
async fn names_past_the_most_listed_are_counted() {
    let e = env();
    let model = "v1embed-names";
    let _to = stand_in(model, false).await;
    let mut body = asking(model, json!("hi"));
    for i in 0..super::super::MAX_IGNORED + 3 {
        body[format!("field_{i:02}")] = json!(1);
    }
    let (st, reply) = embed(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    let telemetry = &reply["harness_telemetry"];
    assert_eq!(telemetry["ignored_fields"].as_array().map(Vec::len), Some(super::super::MAX_IGNORED));
    assert_eq!(telemetry["ignored_fields_more"], 3);
}

#[tokio::test]
async fn an_engine_with_no_token_count_gets_an_estimate_said_to_be_one() {
    let e = env();
    let model = "v1embed-uncounted";
    let _to = stand_in(model, false).await;
    let (st, reply) = embed(&e, &asking(model, json!("some words to count"))).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["harness_telemetry"]["tokens_estimated"], true);
    assert!(reply["usage"]["prompt_tokens"].as_u64().is_some_and(|n| n > 0), "{reply}");
}

#[test]
fn base64_gives_the_known_forms() {
    for (vector, packed_as) in [(vec![1.0, -2.0], "AACAPwAAAMA="), (vec![1.0], "AACAPw=="), (vec![0.0, 0.0, 0.0], "AAAAAAAAAAAAAAAA")] {
        assert_eq!(super::packed(&vector), packed_as);
    }
}

#[tokio::test]
async fn as_many_as_256_texts_are_taken() {
    let e = env();
    let model = "v1embed-many";
    let _to = stand_in(model, false).await;
    let (st, reply) = embed(&e, &asking(model, json!(vec!["a"; 256]))).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["data"].as_array().map(Vec::len), Some(256));
}

#[tokio::test]
async fn what_tool_does_not_do_is_refused_before_anything_happens() {
    let e = env();
    let model = "v1embed-refused";
    let to = stand_in(model, false).await;
    let with = |field: &str, value: Value| {
        let mut body = asking(model, json!("hi"));
        body[field] = value;
        body
    };
    let wrong = [
        (with("input", json!([1, 2, 3])), "unsupported_parameter"),
        (with("input", json!([[1, 2], [3]])), "unsupported_parameter"),
        (with("input", json!(7)), "unsupported_parameter"),
        (with("input", json!(["hi", 7])), "unsupported_parameter"),
        (with("input", json!("")), "invalid_value"),
        (with("input", json!([])), "invalid_value"),
        (with("input", json!(["hi", ""])), "invalid_value"),
        (with("input", json!(vec!["a"; 257])), "invalid_value"),
        (with("input", json!({ "text": "hi" })), "invalid_value"),
        (with("input", Value::Null), "invalid_value"),
        (with("dimensions", json!(8)), "unsupported_parameter"),
        (with("encoding_format", json!("int8")), "invalid_value"),
        (with("provider", json!("openai")), "unsupported_provider"),
        (with("provider", json!("openrouter")), "unsupported_provider"),
        (with("provider", json!("openai_compat")), "unsupported_provider"),
        (with("provider", json!("basalt")), "unsupported_provider"),
        (with("provider", json!("local_builtin")), "unsupported_provider"),
        (with("provider", json!("Ollama")), "unknown_provider"),
        // A hosted model by its name.
        (json!({ "model": "gpt-4o-mini", "input": "hi" }), "unsupported_provider"),
        (json!({ "model": model, "input": "hi" }), "provider_required"),
        (json!({ "input": "hi" }), "unreadable_body"),
    ];
    for (body, code) in wrong {
        let (st, reply) = embed(&e, &body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}: {reply}");
        assert_eq!(reply["error"]["code"], code, "{body}: {reply}");
        untouched(&e, &to, code);
    }
    let (st, reply) = send(&e, ROOT, "text/plain", "hi".into()).await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{reply}");
    let large = asking(model, json!("a".repeat(3 << 20))).to_string();
    let (st, reply) = send(&e, ROOT, "application/json", large).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{}", reply["error"]);
    untouched(&e, &to, "a body not taken");
}

#[tokio::test]
async fn an_agent_or_a_phone_token_is_not_let_in() {
    let e = env();
    let model = "v1embed-who";
    let to = stand_in(model, false).await;
    let agent = serde_json::from_value(json!({ "agent_id": "coder", "session_id": "s1", "caps": ["tools.call", "sandbox.exec", "inbox.cards"] }));
    let (_, agent) = crate::principal::issue_agent(&e.db, &agent.unwrap()).unwrap();
    let phone = serde_json::from_value(json!({ "name": "phone", "scopes": ["read_approvals", "decide_approvals"] }));
    let (_, phone) = crate::principal::issue_device(&e.db, &phone.unwrap()).unwrap();
    for token in [agent, phone] {
        let (st, reply) = send(&e, &token, "application/json", asking(model, json!("hi")).to_string()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{reply}");
        untouched(&e, &to, "another caller");
    }
}

/// A bot has no token of its own; a helper an agent made has one.
#[tokio::test]
async fn a_helpers_token_is_not_let_in() {
    let e = env();
    let model = "v1embed-helper";
    let to = stand_in(model, false).await;
    let parent = serde_json::from_value(json!({ "agent_id": "lead", "session_id": "s1", "caps": ["tools.call", "agents.delegate"], "max_depth": 1 }));
    let (parent, _) = crate::principal::issue_agent(&e.db, &parent.unwrap()).unwrap();
    let asked = serde_json::from_value(json!({ "caps": ["tools.call"] })).unwrap();
    let Ok((_, helper)) = crate::principal::delegation::delegate(&e.db, &parent, &asked) else { panic!("no helper was made") };
    let (st, reply) = send(&e, &helper, "application/json", asking(model, json!("hi")).to_string()).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{reply}");
    untouched(&e, &to, "a helper");
}

#[tokio::test]
async fn an_engines_error_does_not_carry_the_texts_back() {
    let e = env();
    let model = "v1embed-fails";
    let to = stand_in(model, true).await;
    let (st, reply) = embed(&e, &asking(model, json!(MARK))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["error"]["type"], "upstream_error");
    assert!(!reply.to_string().contains(MARK), "{reply}");
    assert_eq!(to.lock().unwrap().len(), 1);
    assert_eq!(count(&e, "usage_ledger"), 0);
}

/// Child half of `a_spending_limit_with_no_steps_left_refuses`: the limit is
/// read from the environment, so it is set for a process of its own.
#[tokio::test]
#[ignore]
async fn no_steps_left_child() {
    if std::env::var("HARNESS_RUN_MAX_STEPS").as_deref() != Ok("0") {
        return;
    }
    let e = env();
    let model = "v1embed-no-steps";
    let to = stand_in(model, false).await;
    let (st, reply) = embed(&e, &asking(model, json!("hi"))).await;
    assert!(!st.is_success(), "{st} {reply}");
    assert_eq!(reply["error"]["type"], "budget_cap_exceeded", "{reply}");
    assert!(to.lock().unwrap().is_empty(), "something was sent");
    assert_eq!(count(&e, "spend_ledger"), 0);
    assert_eq!(count(&e, "usage_ledger"), 0);
    println!("NO_STEPS_CHILD_OK");
}

#[test]
fn a_spending_limit_with_no_steps_left_refuses() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "api::openai_v1::embeddings::tests::no_steps_left_child", "--ignored", "--nocapture", "--test-threads=1"])
        .env("HARNESS_RUN_MAX_STEPS", "0")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.contains("NO_STEPS_CHILD_OK"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn a_model_file_that_changed_is_refused() {
    let e = env();
    let file = tempfile::Builder::new().suffix(".gguf").tempfile().unwrap();
    std::fs::write(file.path(), b"GGUF1234").unwrap();
    let name = file.path().file_name().unwrap().to_string_lossy().to_string();
    let meta = std::fs::metadata(file.path()).unwrap();
    let changed = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    e.db.upsert_model_file(&crate::db::model_files::ModelFileRecord {
        path: file.path().to_string_lossy().to_string(),
        file_name: name.clone(),
        size: meta.len() as i64,
        mtime_unix: changed,
        sha256: "x".into(),
        gguf_version: Some(3),
        status: "unverified".into(),
        expected_sha256: None,
        first_seen: "2026-01-01T00:00:00Z".into(),
        last_checked: "2026-01-01T00:00:00Z".into(),
        detail: String::new(),
    })
    .unwrap();
    std::fs::write(file.path(), b"GGUF1234 and more").unwrap();
    let to = stand_in(&name, false).await;
    let (st, reply) = embed(&e, &asking(&name, json!("hi"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["error"]["type"], "model_integrity");
    untouched(&e, &to, "a changed model file");
}
