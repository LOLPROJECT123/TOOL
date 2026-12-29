//! `/v1` through the real router. Stand-in servers only.

use super::super::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ROOT: &str = "rootV1HONESTtoken0123456789abcdef012345";
/// Put into request values; no answer and no log line may carry it.
const MARK: &str = "v1mark7Qz";

struct Env {
    db: Database,
    vault: SecretVault,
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
    // A key is present, so only the checks decide whether a call is made.
    vault.set_key("openrouter", "sk-test-not-real".into());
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
    let (db, vault) = (state.db.clone(), state.vault.clone());
    Env { _dir: dir.into(), db, vault, app: build_router(state) }
}

async fn send(e: &Env, method: &str, uri: &str, content_type: &str, body: String) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", ROOT))
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn chat(e: &Env, body: &Value) -> (StatusCode, Value) {
    send(e, "POST", "/v1/chat/completions", "application/json", body.to_string()).await
}

/// A request for `model` at the stand-in, with `extra` fields on top.
fn request(model: &str, extra: Value) -> Value {
    let mut body = json!({ "model": model, "provider": "openrouter", "messages": [ { "role": "user", "content": "hi" } ] });
    for (name, value) in extra.as_object().unwrap() {
        body[name] = value.clone();
    }
    body
}

struct StandIn {
    connections: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl StandIn {
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn price(e: &Env, model: &str, output_per_m: f64) {
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openrouter".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
}

/// An OpenAI-style stand-in for OpenRouter that counts connections for
/// `model` and keeps what was sent. `model` is used by one test only.
async fn stand_in(e: &Env, model: &str) -> StandIn {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let (count, kept) = (connections.clone(), bodies.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            count.fetch_add(1, Ordering::SeqCst);
            let kept = kept.clone();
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
                            kept.lock().unwrap().push(serde_json::from_slice(&buf[split + 4..]).unwrap_or(Value::Null));
                            break;
                        }
                    }
                }
                let body = json!({
                    "choices": [ { "message": { "role": "assistant", "content": "hello" } } ],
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
    crate::providers::set_test_base_url(model, Some(format!("http://{}/v1", addr)));
    price(e, model, 2.0);
    StandIn { connections, bodies }
}

fn count(e: &Env, from: &str) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {from}"), [], |r| r.get(0))?))
        .unwrap()
}

/// Recorded turns. A background thread writes them, so it is waited for.
fn turns(e: &Env) -> i64 {
    crate::trace_log::store::Recorder::global().flush();
    count(e, "trace_spans WHERE kind = 'turn'")
}

/// Nothing was reserved or recorded about the request.
fn nothing_written(e: &Env, what: &str) {
    assert_eq!(count(e, "spend_ledger"), 0, "{what}: spend was reserved");
    assert_eq!(count(e, "usage_ledger"), 0, "{what}: usage was recorded");
    assert_eq!(turns(e), 0, "{what}: a turn was recorded");
}

/// Nothing left the gateway and nothing was written about the request.
fn untouched(e: &Env, to: &StandIn, what: &str) {
    assert_eq!(to.connections(), 0, "{what}: something was sent");
    nothing_written(e, what);
}

fn refusal(field: &str) -> Value {
    json!({ "error": {
        "message": format!("TOOL does not support `{field}` here yet. Leave it out and send the request again."),
        "type": "invalid_request_error",
        "param": field,
        "code": "unsupported_parameter"
    }})
}

#[tokio::test]
async fn a_field_tool_cannot_honour_is_refused_before_anything_happens() {
    let e = env();
    let model = "v1honest-refused";
    let to = stand_in(&e, model).await;
    let function = json!({ "name": MARK, "parameters": { "type": "object" } });
    let fields = [
        // `tools` is accepted now: see openai_v1_tool_tests.rs.
        ("functions", json!([ function ])),
        ("tool_choice", json!("required")),
        ("tool_choice", json!({ "type": "function", "function": { "name": MARK } })),
        ("function_call", json!({ "name": MARK })),
        ("response_format", json!({ "type": "json_object" })),
        ("response_format", json!({ "type": "json_schema", "json_schema": { "name": MARK } })),
        ("stream", json!(true)),
        ("stream", json!("true")),
        ("n", json!(2)),
        ("logprobs", json!(true)),
        ("top_logprobs", json!(3)),
        ("stop", json!(MARK)),
        ("stop", json!([ MARK ])),
        ("logit_bias", json!({ "50256": -100 })),
        ("modalities", json!([ "text", "audio" ])),
        ("audio", json!({ "voice": MARK })),
        ("prediction", json!({ "type": "content", "content": MARK })),
        ("web_search_options", json!({})),
    ];
    for (field, value) in fields {
        let mut extra = Map::new();
        extra.insert(field.to_string(), value.clone());
        let (st, body) = chat(&e, &request(model, Value::Object(extra))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{field} {value}: {body}");
        assert_eq!(body, refusal(field), "{field} {value}");
        untouched(&e, &to, field);
    }
}

#[tokio::test]
async fn a_message_tool_cannot_honour_is_refused_before_anything_happens() {
    let e = env();
    let model = "v1honest-messages";
    let to = stand_in(&e, model).await;
    let part = |kind: &str| json!({ "role": "user", "content": [ { "type": "text", "text": MARK }, { "type": kind, "url": MARK } ] });
    let call = json!({ "id": "c1", "type": "function", "function": { "name": MARK, "arguments": "{}" } });
    let messages = [
        ("messages.content.image_url", part("image_url")),
        ("messages.content.input_audio", part("input_audio")),
        ("messages.content.file", part("file")),
        ("messages.images", json!({ "role": "user", "content": "see", "images": [ MARK ] })),
        ("messages.audio", json!({ "role": "assistant", "content": "a", "audio": { "id": MARK } })),
        ("messages.role=function", json!({ "role": "function", "name": "f", "content": MARK })),
        ("messages.function_call", json!({ "role": "assistant", "content": MARK, "function_call": { "name": MARK } })),
    ];
    for (field, message) in messages {
        let mut body = request(model, json!({}));
        body["messages"] = json!([ { "role": "user", "content": "hi" }, message ]);
        let (st, answer) = chat(&e, &body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{field}: {answer}");
        assert_eq!(answer, refusal(field), "{field}");
        untouched(&e, &to, field);
    }

    // A result or a call is read now, and without `tools` asks for them.
    let without_tools = json!({ "error": {
        "message": "`messages` holds tool calls or results. Send the same `tools` again with them.",
        "type": "invalid_request_error",
        "param": "tools",
        "code": "invalid_value"
    }});
    for message in [
        json!({ "role": "tool", "content": MARK, "tool_call_id": "c1" }),
        json!({ "role": "assistant", "content": null, "tool_calls": [ call ] }),
    ] {
        let mut body = request(model, json!({}));
        body["messages"] = json!([ { "role": "user", "content": "hi" }, message ]);
        let (st, answer) = chat(&e, &body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{message}: {answer}");
        assert_eq!(answer, without_tools, "{message}");
        untouched(&e, &to, "history without tools");
    }

    let mut body = request(model, json!({}));
    body["messages"] = json!([ part(MARK) ]);
    let (st, answer) = chat(&e, &body).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    let expected = json!({ "error": {
        "message": "TOOL reads text parts only here. Send text parts and try again.",
        "type": "invalid_request_error",
        "param": "messages.content.type",
        "code": "unsupported_parameter"
    }});
    assert_eq!(answer, expected);
    untouched(&e, &to, "unknown part");
}

#[tokio::test]
async fn an_unknown_role_and_two_different_limits_are_refused() {
    let e = env();
    let model = "v1honest-values";
    let to = stand_in(&e, model).await;

    let mut body = request(model, json!({}));
    body["messages"] = json!([ { "role": MARK, "content": "hi" } ]);
    let (st, answer) = chat(&e, &body).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["param"], "messages.role");
    assert_eq!(answer["error"]["code"], "invalid_value");
    assert!(!answer.to_string().contains(MARK), "{answer}");

    let (st, answer) = chat(&e, &request(model, json!({ "max_tokens": 10, "max_completion_tokens": 11 }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["param"], "max_completion_tokens");
    assert_eq!(answer["error"]["code"], "invalid_value");

    untouched(&e, &to, "role and limits");
}

#[tokio::test]
async fn a_body_that_cannot_be_read_gets_one_fixed_answer() {
    let e = env();
    let model = "v1honest-unreadable";
    let to = stand_in(&e, model).await;
    let good = request(model, json!({})).to_string();
    let with = |messages: Value| {
        let mut body = request(model, json!({}));
        body["messages"] = messages;
        body.to_string()
    };
    let cases = [
        ("application/json", format!("{{ {MARK}")),
        ("application/json", json!({ "messages": [ { "role": "user", "content": MARK } ] }).to_string()),
        ("application/json", with(json!(MARK))),
        ("application/json", with(json!([ { "role": "user", "content": 5, "note": MARK } ]))),
        ("application/json", with(json!([ { "role": "user", "note": MARK } ]))),
        ("application/json", with(json!([ { "role": "user", "content": [ { "type": "text", "note": MARK } ] } ]))),
        ("application/json", request(model, json!({ "max_tokens": MARK })).to_string()),
    ];
    let expected = |message: &str, code: &str| json!({ "error": {
        "message": message,
        "type": "invalid_request_error",
        "param": null,
        "code": code
    }});
    let unreadable = expected("TOOL could not read this request. Send JSON with \"model\" and \"messages\".", "unreadable_body");
    for (content_type, body) in cases {
        let (st, answer) = send(&e, "POST", "/v1/chat/completions", content_type, body.clone()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(answer, unreadable, "{body}");
        untouched(&e, &to, &body);
    }

    let (st, answer) = send(&e, "POST", "/v1/chat/completions", "text/plain", good).await;
    assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{answer}");
    let message = "TOOL reads JSON only. Send the request with the content type application/json.";
    assert_eq!(answer, expected(message, "unsupported_content_type"));
    untouched(&e, &to, "content type");

    let large = with(json!([ { "role": "user", "content": MARK.repeat(400_000) } ]));
    let (st, answer) = send(&e, "POST", "/v1/chat/completions", "application/json", large).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{answer}");
    let message = "This request is too large for TOOL. Make it smaller and send it again.";
    assert_eq!(answer, expected(message, "request_too_large"));
    untouched(&e, &to, "size");
}

#[tokio::test]
async fn null_and_values_that_change_nothing_pass_and_are_not_named() {
    let e = env();
    let model = "v1honest-harmless";
    let to = stand_in(&e, model).await;
    let mut nulls = Map::new();
    for field in super::CHECKED {
        nulls.insert(field.to_string(), Value::Null);
    }
    nulls.insert("seed".into(), Value::Null);
    nulls.insert("max_completion_tokens".into(), Value::Null);
    let harmless = [
        Value::Object(nulls),
        json!({ "tools": [], "functions": [], "stop": [], "logit_bias": {}, "modalities": [ "text" ] }),
        json!({ "tool_choice": "auto", "function_call": "none", "response_format": { "type": "text" } }),
        json!({ "stream": false, "logprobs": false, "n": 1, "stop": "" }),
        json!({ "top_logprobs": 0, "response_format": { "type": "text", "json_schema": null } }),
        json!({ "tool_choice": "none", "presence_penalty": 0, "frequency_penalty": 0.0, "store": false }),
        json!({ "user": MARK, "metadata": { "k": MARK }, "parallel_tool_calls": true, "stream_options": { "include_usage": true } }),
    ];
    for (i, extra) in harmless.into_iter().enumerate() {
        let (st, answer) = chat(&e, &request(model, extra.clone())).await;
        assert_eq!(st, StatusCode::OK, "{extra}: {answer}");
        assert_eq!(answer["harness_telemetry"]["ignored_fields"], json!([]), "{extra}");
        assert!(answer["harness_telemetry"].get("diagnostic").is_none(), "{answer}");
        assert_eq!(to.connections(), i + 1);
    }
    // `top_p` is not passed on, so at 1 too it is named.
    let (st, answer) = chat(&e, &request(model, json!({ "top_p": 1 }))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(answer["harness_telemetry"]["ignored_fields"], json!(["top_p"]));
    // A reply sent back as it came, and empty or null values on a message.
    let before = turns(&e);
    let mut body = request(model, json!({}));
    body["messages"] = json!([
        { "role": "assistant", "content": "a", "tool_calls": [], "refusal": null, "annotations": [] },
        { "role": "user", "content": "q", "function_call": null, "images": [], "audio": null, "name": null, "tool_call_id": "c1" }
    ]);
    let (st, answer) = chat(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(answer["harness_telemetry"]["ignored_fields"], json!([]));
    assert_eq!(turns(&e), before + 1, "an accepted request makes one turn");
}

#[tokio::test]
async fn an_unused_field_is_named_in_the_reply_and_its_value_is_not() {
    let logs = crate::trace_log::capture::capture();

    let e = env();
    let model = "v1honest-ignored";
    let to = stand_in(&e, model).await;
    let mut body = request(model, json!({
        "top_p": 0.5, "seed": 7, "presence_penalty": 1, "frequency_penalty": -1, "store": true,
        "reasoning_effort": MARK, "made_up": { "deep": MARK }, "user": MARK, "bad\nname": MARK
    }));
    let message = json!({ "role": "user", "content": "hi", "name": MARK, "weight": MARK,
        "refusal": MARK, "annotations": [ MARK ], "tool_call_id": MARK });
    body["messages"] = json!([ message, message ]);
    let (st, answer) = chat(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["harness_telemetry"]["ignored_fields"],
        json!([
            "bad_name", "frequency_penalty", "made_up", "messages.name", "messages.weight",
            "presence_penalty", "reasoning_effort", "seed", "store", "top_p"
        ])
    );
    assert!(answer["harness_telemetry"].get("ignored_fields_more").is_none(), "{answer}");
    assert!(!answer.to_string().contains(MARK), "{answer}");
    assert!(!to.bodies.lock().unwrap()[0].to_string().contains(MARK), "an unused value was passed on");

    // Many long names: the list and each name are cut.
    let mut many = Map::new();
    for i in 0..30 {
        many.insert(format!("f{i:02}_{}", "é".repeat(80)), json!(MARK));
    }
    let (st, answer) = chat(&e, &request(model, Value::Object(many))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    let names: Vec<&str> = answer["harness_telemetry"]["ignored_fields"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
    let expected: Vec<String> = (0..20).map(|i| format!("f{i:02}_{}", "é".repeat(56))).collect();
    assert_eq!(names, expected);
    assert_eq!(answer["harness_telemetry"]["ignored_fields_more"], 10);
    assert!(!answer.to_string().contains(MARK), "{answer}");

    // Nor does a request that is turned away reach the log.
    let (st, answer) = send(&e, "POST", "/v1/chat/completions", "application/json", format!("{{ {MARK}")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    let (st, answer) = chat(&e, &request(model, json!({ "tools": [ MARK ] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    turns(&e);

    let logged = logs.text();
    assert!(logged.contains("connecting to 127.0.0.1"), "the call to the stand-in was not logged: {logged}");
    assert!(!logged.contains(MARK), "{logged}");
}

#[tokio::test]
async fn the_newer_spellings_are_understood() {
    let e = env();
    let model = "v1honest-understood";
    let to = stand_in(&e, model).await;
    // Above 512, the least that is ever asked of a provider.
    let mut body = request(model, json!({ "max_completion_tokens": 777 }));
    body["messages"] = json!([
        { "role": "developer", "content": "be brief" },
        { "role": "user", "content": [ { "type": "text", "text": "first line" }, { "type": "text", "text": "second line" } ] }
    ]);
    let (st, answer) = chat(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(answer["harness_telemetry"]["ignored_fields"], json!([]));

    let sent = to.bodies.lock().unwrap()[0].clone();
    assert_eq!(sent["max_tokens"], 777, "{sent}");
    // TOOL's own instruction comes first; `developer` went on as `system`.
    assert_eq!(sent["messages"][1], json!({ "role": "system", "content": "be brief" }), "{sent}");
    assert!(sent["messages"].to_string().contains("first line\\nsecond line"), "{sent}");

    let (st, answer) = chat(&e, &request(model, json!({ "max_tokens": 633, "max_completion_tokens": 633 }))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(to.bodies.lock().unwrap()[1]["max_tokens"], 633);
}

#[test]
fn the_providers_that_are_not_sent_a_setting_are_named() {
    for provider in ["claude", "gemini"] {
        assert_eq!(super::not_sent_to(provider), (true, false), "{provider}");
    }
    assert_eq!(super::not_sent_to("local_builtin"), (true, true));
    for provider in [
        "openai", "openrouter", "opencode", "deepseek", "minimax", "qwen", "bedrock", "azure_foundry", "databricks",
        "ollama", "llamacpp", "lmstudio", "vllm", "basalt", "magnitude",
    ] {
        assert_eq!(super::not_sent_to(provider), (false, false), "{provider}");
    }
    // Claude's body, as the provider layer builds it.
    let ask = crate::providers::GenerationRequest {
        provider: "claude".into(),
        model_id: "claude-x".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![crate::providers::ChatMessage { role: "user".into(), content: "hi".into() }],
        temperature: 0.7,
        max_tokens: 900,
        context_limit: 128_000,
    };
    let sent = crate::providers::anthropic_body(&ask, &crate::providers::replay::ReplayHistory::default()).0;
    assert!(sent.get("temperature").is_none(), "{sent}");
    assert_eq!(sent["max_tokens"], 900, "{sent}");
}

#[tokio::test]
async fn a_setting_the_provider_is_not_sent_is_named() {
    let e = env();
    // The built-in diagnostic reads neither setting. No network is used.
    let ask = |extra: Value| {
        let mut body = request("v1honest-unsent", extra);
        body["provider"] = json!("local_builtin");
        body
    };
    let cases = [
        (json!({ "temperature": 0.7 }), json!(["temperature"])),
        (json!({ "temperature": 0.7, "max_tokens": 900, "seed": 1 }), json!(["max_tokens", "seed", "temperature"])),
        (json!({ "max_completion_tokens": 900 }), json!(["max_completion_tokens"])),
        (json!({ "temperature": null, "max_tokens": null }), json!([])),
        (json!({}), json!([])),
    ];
    for (extra, named) in cases {
        let (st, answer) = chat(&e, &ask(extra.clone())).await;
        assert_eq!(st, StatusCode::OK, "{extra}: {answer}");
        assert_eq!(answer["harness_telemetry"]["ignored_fields"], named, "{extra}");
    }

    // An OpenAI-shaped call is sent it, so it is not named.
    let model = "v1honest-temperature";
    let to = stand_in(&e, model).await;
    let (st, answer) = chat(&e, &request(model, json!({ "temperature": 0.75 }))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(answer["harness_telemetry"]["ignored_fields"], json!([]));
    assert_eq!(to.bodies.lock().unwrap()[0]["temperature"], 0.75);
}

#[tokio::test]
async fn the_invented_local_names_are_gone_and_the_diagnostic_says_what_it_is() {
    let e = env();
    let invented = ["qwen3-4b-local", "qwen3-8b-local", "qwen3-30b-a3b-local"];
    for model in invented {
        let (st, body) = chat(&e, &json!({ "model": model, "messages": [ { "role": "user", "content": "hi" } ] })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{model}: {body}");
        assert_eq!(body["error"]["code"], "provider_required", "{model}");
    }
    nothing_written(&e, "invented names");

    let (st, list) = send(&e, "GET", "/v1/models", "application/json", String::new()).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    let ids: Vec<&str> = list["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(!ids.is_empty());
    for model in invented {
        assert!(!ids.contains(&model), "{model} is listed");
    }

    // Asked for by name, the built-in diagnostic still answers.
    let (st, body) = chat(&e, &json!({ "model": "qwen3-4b-local", "provider": "local_builtin", "messages": [ { "role": "user", "content": "hi" } ] })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["harness_telemetry"]["diagnostic"], true);
    assert_eq!(body["harness_telemetry"]["provider_used"], "local_builtin");
    // The answer and the usage row say the same about how the time was taken.
    let (st, rows) = send(&e, "GET", "/api/usage?session_id=external-v1-proxy", "application/json", String::new()).await;
    assert_eq!(st, StatusCode::OK, "{rows}");
    assert_eq!(body["harness_telemetry"]["ttft_source"], rows[0]["ttft_source"], "{body}\n{rows}");
    assert!(body["harness_telemetry"]["ttft_source"].is_string(), "{body}");
    // Its cost stays zero and known without a list entry.
    let cost = crate::pricing::PricingRegistry::new_with_defaults().estimate_cost("local_builtin", "qwen3-4b-local", 1000, 0, 0, 1000, 0);
    assert_eq!(cost, Some((0.0, "local_zero_cost".to_string())));
}

#[tokio::test]
async fn an_unknown_provider_is_refused_and_nothing_answers() {
    let e = env();
    let long = "x".repeat(500);
    let cut = "x".repeat(60);
    // `mlx` has no way to be called either.
    let names = [("nonsense", "nonsense"), ("Ollama", "Ollama"), ("mlx", "mlx"), ("no\nsense<b>", "no_sense_b_"), (long.as_str(), cut.as_str()), ("", "")];
    for (provider, shown) in names {
        let body = json!({ "model": "v1honest-nobody", "provider": provider, "messages": [ { "role": "user", "content": "hi" } ] });
        let (st, answer) = chat(&e, &body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{provider:?}: {answer}");
        let what = if shown.is_empty() {
            "The provider name is empty.".to_string()
        } else {
            format!("TOOL does not know the provider `{shown}`.")
        };
        let expected = json!({ "error": {
            "message": format!("{what} Provider names are lowercase, for example `ollama`."),
            "type": "invalid_request_error",
            "param": "provider",
            "code": "unknown_provider"
        }});
        assert_eq!(answer, expected, "{provider:?}");
        nothing_written(&e, provider);
    }
}

#[tokio::test]
async fn a_custom_server_is_refused_because_no_field_gives_its_address() {
    let e = env();
    let model = "v1honest-custom";
    // A price and a key, so nothing else stands in the way.
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai_compat".into(),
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
    e.vault.set_key("openai_compat", "sk-test-not-real".into());
    let body = json!({ "model": model, "provider": "openai_compat", "messages": [ { "role": "user", "content": "hi" } ] });
    let (st, answer) = chat(&e, &body).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    let expected = json!({ "error": {
        "message": "The provider `openai_compat` needs an address, and /v1 has no field for one. Use it in a chat in TOOL, or name another provider.",
        "type": "invalid_request_error",
        "param": "provider",
        "code": "unsupported_provider"
    }});
    assert_eq!(answer, expected);
    nothing_written(&e, "custom server");
}

#[tokio::test]
async fn local_only_and_the_spending_limit_still_refuse() {
    let e = env();
    let model = "v1honest-gates";
    let to = stand_in(&e, model).await;

    let refused_by_local_only = |st: StatusCode, body: &Value| {
        assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
        assert!(body["error"]["message"].as_str().unwrap().contains("Local Only"), "{body}");
        assert_eq!(to.connections(), 0);
    };
    let (st, body) = chat(&e, &request(model, json!({ "privacy_class": "local_only", "seed": 1 }))).await;
    refused_by_local_only(st, &body);

    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let (st, body) = chat(&e, &request(model, json!({}))).await;
    refused_by_local_only(st, &body);
    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": false }), true).unwrap();
    assert_eq!(crate::spend::provider_spent(&e.db, "openrouter").unwrap(), 0.0);

    // 4096 tokens out at this price is above the limit of one run.
    price(&e, model, 200.0);
    let (st, body) = chat(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(body["error"]["type"], "budget_cap_exceeded");
    // The newer spelling of the limit is what the reservation counts.
    let (st, body) = chat(&e, &request(model, json!({ "max_completion_tokens": 10 }))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(to.connections(), 1);
}
