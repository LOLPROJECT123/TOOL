//! `/v1/messages` through the real router. Stand-in servers only.

use crate::api::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ROOT: &str = "rootV1MESSAGEStoken0123456789abcdef012345";
/// Put into request values; no refusal may carry it.
const MARK: &str = "v1msgmark7Qz";

pub(super) struct Env {
    pub(super) db: Database,
    app: Router,
    _dir: crate::test_folders::Folder,
}

pub(super) fn env() -> Env {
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
    let db = state.db.clone();
    Env { db, app: build_router(state), _dir: dir.into() }
}

async fn send(e: &Env, token: &str, content_type: &str, body: String) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

pub(super) async fn ask(e: &Env, body: &Value) -> (StatusCode, Value) {
    send(e, ROOT, "application/json", body.to_string()).await
}

/// A request for `model` at the stand-in, with `extra` fields on top.
fn request(model: &str, extra: Value) -> Value {
    let mut body = json!({ "model": model, "provider": "openrouter", "max_tokens": 50,
                           "messages": [ { "role": "user", "content": "hi" } ] });
    for (name, value) in extra.as_object().unwrap() {
        body[name] = value.clone();
    }
    body
}

/// The bodies of the requests that reached the stand-in.
pub(super) type Bodies = Arc<Mutex<Vec<Value>>>;

/// An OpenAI-style stand-in for OpenRouter. Its reply stops for `finish`, and
/// has no token count when the model's name ends in `-uncounted`. `model` is
/// used by one test only.
async fn stand_in(e: &Env, model: &str, finish: &'static str) -> Bodies {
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
                kept.lock().unwrap().push(body);
                let mut answer = json!({
                    "choices": [ { "message": { "role": "assistant", "content": "hello" }, "finish_reason": finish } ]
                });
                if counted {
                    answer["usage"] = json!({ "prompt_tokens": 20, "completion_tokens": 10 });
                }
                let answer = answer.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = sock.write_all(response.as_bytes()).await;
            });
        }
    });
    crate::providers::set_test_base_url(model, Some(format!("http://{addr}/v1")));
    price(e, model, 2.0);
    bodies
}

pub(super) fn price(e: &Env, model: &str, output_per_m: f64) {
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

pub(super) fn count(e: &Env, from: &str) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {from}"), [], |r| r.get(0))?)).unwrap()
}

/// Recorded turns. A background thread writes them, so it is waited for.
pub(super) fn turns(e: &Env) -> i64 {
    crate::trace_log::store::Recorder::global().flush();
    count(e, "trace_spans WHERE kind = 'turn'")
}

/// Nothing left the gateway and nothing was written about the request.
pub(super) fn untouched(e: &Env, to: &Bodies, what: &str) {
    assert!(to.lock().unwrap().is_empty(), "{what}: something was sent");
    assert_eq!(count(e, "spend_ledger"), 0, "{what}: spend was reserved");
    assert_eq!(count(e, "usage_ledger"), 0, "{what}: usage was recorded");
    assert_eq!(turns(e), 0, "{what}: a turn was recorded");
}

#[tokio::test]
async fn a_message_is_answered_in_the_messages_shape_and_recorded() {
    let e = env();
    let model = "v1msg-reply";
    let to = stand_in(&e, model, "stop").await;
    let body = request(
        model,
        json!({
            "system": [ { "type": "text", "text": "Be brief." }, { "type": "text", "text": "Be kind." } ],
            "messages": [
                { "role": "user", "content": [ { "type": "text", "text": "one" }, { "type": "text", "text": "two" } ] },
                { "role": "assistant", "content": "three" },
                { "role": "user", "content": "four" }
            ],
            "max_tokens": 777,
            "top_k": 5,
            "metadata": { "user_id": "x" }
        }),
    );
    let (st, reply) = ask(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(reply["id"].as_str().is_some_and(|id| id.starts_with("msg_")), "{reply}");
    assert_eq!(reply["type"], "message");
    assert_eq!(reply["role"], "assistant");
    assert_eq!(reply["model"], model);
    assert_eq!(reply["content"], json!([ { "type": "text", "text": "hello" } ]));
    assert_eq!(reply["stop_reason"], "end_turn");
    assert_eq!(reply["stop_sequence"], Value::Null);
    assert_eq!(reply["usage"], json!({ "input_tokens": 20, "output_tokens": 10 }));
    assert_eq!(reply["harness_telemetry"]["ignored_fields"], json!(["top_k"]));
    assert_eq!(reply["harness_telemetry"]["provider_used"], "openrouter");
    assert!(reply["harness_telemetry"]["cost_source"].is_string(), "{reply}");

    let sent = to.lock().unwrap()[0].clone();
    // TOOL's own instruction goes first, as for chat.
    let own = crate::providers::explanation_system_prompt("Standard");
    assert_eq!(sent["messages"][0], json!({ "role": "system", "content": own }));
    assert_eq!(
        json!(sent["messages"].as_array().unwrap()[1..]),
        json!([
            { "role": "system", "content": "Be brief.\nBe kind." },
            { "role": "user", "content": "one\ntwo" },
            { "role": "assistant", "content": "three" },
            { "role": "user", "content": "four" }
        ])
    );
    assert_eq!(sent["max_tokens"], 777);
    assert_eq!(count(&e, "usage_ledger"), 1);
    assert_eq!(count(&e, "spend_ledger"), 1);
    assert_eq!(turns(&e), 1);
}

#[tokio::test]
async fn a_reply_cut_off_by_the_limit_says_so() {
    let e = env();
    let model = "v1msg-cut";
    let _to = stand_in(&e, model, "length").await;
    let (st, reply) = ask(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["stop_reason"], "max_tokens");
}

#[tokio::test]
async fn what_tool_cannot_honour_is_refused_by_name_before_anything_happens() {
    let e = env();
    let model = "v1msg-refused";
    let to = stand_in(&e, model, "stop").await;
    let content = |block: Value| json!({ "messages": [ { "role": "user", "content": [block] } ] });
    let wrong = [
        (json!({ "stream": true }), "stream"),
        (json!({ "tools": [ { "type": "web_search_20250305", "name": MARK } ] }), "tools.type"),
        (json!({ "tool_choice": { "type": "any" } }), "tool_choice"),
        (json!({ "thinking": { "type": "enabled", "budget_tokens": 1024 } }), "thinking"),
        (json!({ "stop_sequences": [MARK] }), "stop_sequences"),
        (json!({ "mcp_servers": [ { "url": MARK } ] }), "mcp_servers"),
        (json!({ "container": MARK }), "container"),
        (json!({ "output_format": { "type": "json_schema" } }), "output_format"),
        (json!({ "output_config": { "format": { "type": "json_schema" } } }), "output_config.format"),
        (content(json!({ "type": "image", "source": {} })), "messages.content.image"),
        (content(json!({ "type": "tool_result", "content": MARK })), "messages.content.tool_result.tool_use_id"),
        (content(json!({ "type": MARK })), "messages.content.type"),
        (json!({ "system": [ { "type": "image" } ] }), "system.image"),
        (json!({ "messages": [ { "role": "system", "content": MARK } ] }), "system"),
        (json!({ "messages": [] }), "messages"),
        (json!({ "messages": [ { "role": "user", "content": "hi" }, { "role": "assistant", "content": MARK } ] }), "assistant"),
        (json!({ "max_tokens": null }), "max_tokens"),
        (json!({ "max_tokens": 0 }), "max_tokens"),
        (json!({ "model": "" }), "model"),
        // Checked by the chat handler's own rules.
        (json!({ "response_format": { "type": "json_object" } }), "response_format"),
    ];
    for (extra, named) in wrong {
        let (st, reply) = ask(&e, &request(model, extra)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{named}: {reply}");
        assert_eq!(reply["type"], "error", "{named}: {reply}");
        assert_eq!(reply["error"]["type"], "invalid_request_error", "{named}: {reply}");
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(&format!("`{named}`")), "{named}: {message}");
        assert!(!reply.to_string().contains(MARK), "{named}: {reply}");
        untouched(&e, &to, named);
    }
}

#[tokio::test]
async fn values_that_ask_for_nothing_pass_and_are_not_named() {
    let e = env();
    let model = "v1msg-harmless";
    let _to = stand_in(&e, model, "stop").await;
    let body = request(
        model,
        json!({ "stream": false, "tools": [], "tool_choice": { "type": "auto" }, "thinking": { "type": "disabled" },
                "stop_sequences": [], "mcp_servers": [], "container": null, "system": [] }),
    );
    let (st, reply) = ask(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["harness_telemetry"]["ignored_fields"], json!([]));
}

#[tokio::test]
async fn other_keys_of_a_text_block_are_named() {
    let e = env();
    let model = "v1msg-blocks";
    let _to = stand_in(&e, model, "stop").await;
    let block = json!({ "type": "text", "text": "hi", "cache_control": { "type": "ephemeral" }, "citations": null });
    let body = request(model, json!({ "system": [block], "messages": [ { "role": "user", "content": [block] } ] }));
    let (st, reply) = ask(&e, &body).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["harness_telemetry"]["ignored_fields"],
        json!(["messages.content.cache_control", "system.cache_control"])
    );
}

#[tokio::test]
async fn both_routes_say_when_the_token_counts_are_tools_own() {
    let e = env();
    for (model, estimated) in [("v1msg-uncounted", json!(true)), ("v1msg-counted", Value::Null)] {
        let _to = stand_in(&e, model, "stop").await;
        let (st, reply) = ask(&e, &request(model, json!({}))).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert_eq!(reply["harness_telemetry"]["tokens_estimated"], estimated, "{reply}");

        let chat = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {ROOT}"))
            .header("content-type", "application/json")
            .body(Body::from(request(model, json!({})).to_string()))
            .unwrap();
        let res = e.app.clone().oneshot(chat).await.unwrap();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["harness_telemetry"]["tokens_estimated"], estimated, "{reply}");
    }
}

#[tokio::test]
async fn a_declined_request_keeps_its_code_and_the_providers_label() {
    let e = env();
    let model = "v1msg-declined";
    let _to = stand_in(&e, model, "content_filter").await;
    let (st, reply) = ask(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["error"]["code"], "provider_declined", "{reply}");
    assert_eq!(reply["error"]["category"], "content_filter", "{reply}");
}

#[tokio::test]
async fn local_only_and_the_spending_limit_refuse_in_the_messages_shape() {
    let e = env();
    let model = "v1msg-gates";
    let to = stand_in(&e, model, "stop").await;

    let refused_by_local_only = |st: StatusCode, body: &Value| {
        assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
        assert_eq!(body["error"]["type"], "api_error", "{body}");
        assert!(body["error"]["message"].as_str().unwrap().contains("Local Only"), "{body}");
        assert!(to.lock().unwrap().is_empty(), "something was sent");
    };
    let (st, body) = ask(&e, &request(model, json!({ "privacy_class": "local_only" }))).await;
    refused_by_local_only(st, &body);

    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let (st, body) = ask(&e, &request(model, json!({}))).await;
    refused_by_local_only(st, &body);
    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": false }), true).unwrap();

    // 4096 tokens out at this price is above the limit of one run.
    price(&e, model, 200.0);
    let (st, body) = ask(&e, &request(model, json!({ "max_tokens": 4096 }))).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(body["error"]["type"], "billing_error", "{body}");
    assert!(to.lock().unwrap().is_empty(), "something was sent");
    // `max_tokens` is what the reservation counts.
    let (st, body) = ask(&e, &request(model, json!({ "max_tokens": 10 }))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_body_that_is_not_taken_is_not_quoted() {
    let e = env();
    let to = stand_in(&e, "v1msg-body", "stop").await;
    let large = request("v1msg-body", json!({ "system": "a".repeat(3 << 20) })).to_string();
    for (content_type, body, status) in [
        ("application/json", format!("{{ {MARK}"), StatusCode::BAD_REQUEST),
        ("application/json", json!([MARK]).to_string(), StatusCode::BAD_REQUEST),
        ("text/plain", MARK.to_string(), StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ("application/json", large, StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let (st, reply) = send(&e, ROOT, content_type, body).await;
        assert_eq!(st, status, "{reply}");
        assert_eq!(reply["type"], "error", "{reply}");
        assert!(!reply.to_string().contains(MARK), "{reply}");
        untouched(&e, &to, "a body not taken");
    }
}

#[tokio::test]
async fn a_token_in_x_api_key_alone_or_of_a_phone_is_not_let_in() {
    let e = env();
    let model = "v1msg-other";
    let to = stand_in(&e, model, "stop").await;
    let body = request(model, json!({})).to_string();
    let only_key = Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("host", "127.0.0.1:7700")
        .header("x-api-key", ROOT)
        .header("content-type", "application/json")
        .body(Body::from(body.clone()))
        .unwrap();
    assert_eq!(e.app.clone().oneshot(only_key).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let phone = serde_json::from_value(json!({ "name": "phone", "scopes": ["read_approvals", "decide_approvals"] }));
    let (_, phone) = crate::principal::issue_device(&e.db, &phone.unwrap()).unwrap();
    let (st, reply) = send(&e, &phone, "application/json", body).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{reply}");
    untouched(&e, &to, "another sign-in");
}

#[tokio::test]
async fn an_agent_token_is_not_let_in() {
    let e = env();
    let model = "v1msg-who";
    let to = stand_in(&e, model, "stop").await;
    let agent = serde_json::from_value(json!({ "agent_id": "coder", "session_id": "s1", "caps": ["tools.call"] }));
    let (_, agent) = crate::principal::issue_agent(&e.db, &agent.unwrap()).unwrap();
    let (st, reply) = send(&e, &agent, "application/json", request(model, json!({})).to_string()).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{reply}");
    untouched(&e, &to, "an agent");
}
