//! Tools on `/v1`, through the real router. Stand-in servers only, on ports of
//! their own, with made-up keys in memory.

use super::super::*;
use super::{check_tools, ToolChoice, ToolContext, ToolDef};
use crate::providers::keychain::KeychainBackend;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ROOT: &str = "rootV1TOOLStoken0123456789abcdef0123456";
/// Put into names and values; no refusal may carry it.
const MARK: &str = "v1toolmark7Qz";

struct Env {
    db: Database,
    app: Router,
    _dir: crate::test_folders::Folder,
}

/// A key store in memory that counts its reads. It holds `key` for OpenRouter;
/// without one every read fails.
struct Counting {
    reads: Arc<AtomicUsize>,
    key: Option<String>,
}

impl KeychainBackend for Counting {
    fn label(&self) -> &'static str {
        "counting_test_store"
    }

    fn is_persistent(&self) -> bool {
        false
    }

    fn set_secret(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn get_secret(&self, _: &str, account: &str) -> anyhow::Result<Option<String>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        match &self.key {
            Some(key) => Ok((account == "openrouter").then(|| key.clone())),
            None => Err(anyhow::anyhow!("the store did not answer")),
        }
    }

    fn delete_secret(&self, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

fn env() -> Env {
    let vault = SecretVault::with_backend(Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    vault.set_key("openrouter", "sk-test-not-real".into());
    env_with(vault)
}

/// An `Env` whose only key is in the store, if anywhere, and the reads of it.
fn counting_env(key: Option<&str>) -> (Env, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let store = Counting {
        reads: reads.clone(),
        key: key.map(str::to_string),
    };
    (env_with(SecretVault::with_backend(Arc::new(store))), reads)
}

fn env_with(vault: SecretVault) -> Env {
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
    Env {
        _dir: dir.into(),
        db,
        app: build_router(state),
    }
}

async fn call(e: &Env, method: &str, uri: &str, body: &Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn chat(e: &Env, body: &Value) -> (StatusCode, Value) {
    call(e, "POST", "/v1/chat/completions", body).await
}

fn tool() -> Value {
    json!({ "type": "function", "function": { "name": "read", "description": "Reads a file.",
        "parameters": { "type": "object", "properties": { "path": { "type": "string" } } } } })
}

/// A request with one tool for `model`, with `extra` fields on top.
fn request(model: &str, extra: Value) -> Value {
    let mut body = json!({ "model": model, "provider": "openrouter", "tools": [tool()],
        "messages": [ { "role": "user", "content": "hi" } ] });
    for (name, value) in extra.as_object().unwrap() {
        body[name] = value.clone();
    }
    body
}

/// An OpenAI-shaped stand-in for OpenRouter. It answers the n-th request with
/// the n-th reply, then repeats the last, and keeps what it received. `model`
/// is used by one test only.
async fn stand_in(e: &Env, model: &str, replies: Vec<Value>) -> Arc<Mutex<Vec<Value>>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) =
                crate::providers::model_origin::tests::accept_chat(&listener).await
            else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let request = loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break Value::Null;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                let Some(split) = text.find("\r\n\r\n") else {
                    continue;
                };
                let len = text[..split]
                    .lines()
                    .find_map(|l| {
                        let l = l.to_ascii_lowercase();
                        l.strip_prefix("content-length:")?.trim().parse().ok()
                    })
                    .unwrap_or(0usize);
                if buf.len() >= split + 4 + len {
                    break serde_json::from_slice(&buf[split + 4..]).unwrap_or(Value::Null);
                }
            };
            let at = {
                let mut kept = kept.lock().unwrap();
                kept.push(request);
                kept.len() - 1
            };
            let body = replies[at.min(replies.len() - 1)].to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    crate::providers::set_test_base_url(model, Some(format!("http://{addr}/v1")));
    price(e, model, 1.0);
    seen
}

fn price(e: &Env, model: &str, input_per_m: f64) {
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openrouter".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m,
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

fn reply(finish: &str, content: Value, calls: Value) -> Value {
    let mut message = json!({ "role": "assistant", "content": content });
    if !calls.is_null() {
        message["tool_calls"] = calls;
    }
    json!({ "choices": [ { "finish_reason": finish, "message": message } ],
        "usage": { "prompt_tokens": 20, "completion_tokens": 10 } })
}

fn made(id: &str, name: &str, arguments: &str) -> Value {
    json!({ "id": id, "type": "function", "function": { "name": name, "arguments": arguments } })
}

fn rows(e: &Env, table: &str) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?))
        .unwrap()
}

/// Nothing was sent, reserved or recorded.
fn untouched(e: &Env, seen: &Mutex<Vec<Value>>, what: &str) {
    assert_eq!(seen.lock().unwrap().len(), 0, "{what}: something was sent");
    assert_eq!(rows(e, "spend_ledger"), 0, "{what}: spend was reserved");
    assert_eq!(rows(e, "usage_ledger"), 0, "{what}: usage was recorded");
}

#[tokio::test]
async fn a_full_round_hands_the_calls_back_and_takes_their_results() {
    let e = env();
    let model = "v1tools-round";
    let call = made("c9", "read", "{\"path\":\"a\"}");
    let replies = vec![
        reply("tool_calls", Value::Null, json!([call])),
        reply("stop", json!("done"), Value::Null),
    ];
    let seen = stand_in(&e, model, replies).await;

    let (st, first) = chat(&e, &request(model, json!({ "tool_choice": "required" }))).await;
    assert_eq!(st, StatusCode::OK, "{first}");
    let choice = &first["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls", "{first}");
    assert_eq!(choice["message"]["content"], Value::Null, "{first}");
    assert_eq!(choice["message"]["tool_calls"], json!([call]), "{first}");
    assert!(
        first["harness_telemetry"]
            .get("tool_calls_flagged")
            .is_none(),
        "{first}"
    );

    let messages = json!([
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": null, "tool_calls": [call] },
        { "role": "tool", "tool_call_id": "c9", "content": [ { "type": "text", "text": "the file" } ] }
    ]);
    let (st, second) = chat(&e, &request(model, json!({ "messages": messages }))).await;
    assert_eq!(st, StatusCode::OK, "{second}");
    assert_eq!(second["choices"][0]["finish_reason"], "stop", "{second}");
    assert_eq!(second["choices"][0]["message"]["content"], "done");
    assert!(second["choices"][0]["message"].get("tool_calls").is_none());

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0]["tools"][0]["function"]["name"], "read");
    assert_eq!(seen[0]["tool_choice"], "required");
    let sent = seen[1]["messages"].as_array().unwrap();
    let result = sent.last().unwrap();
    assert_eq!(
        (&result["role"], &result["tool_call_id"], &result["content"]),
        (&json!("tool"), &json!("c9"), &json!("the file"))
    );
    assert_eq!(sent[sent.len() - 2]["tool_calls"], json!([call]));
    assert_eq!(rows(&e, "usage_ledger"), 2);
}

#[tokio::test]
async fn calls_that_are_not_good_come_back_as_written_and_are_listed() {
    let e = env();
    let model = "v1tools-broken";
    let calls = json!([
        made("a", "read", "{\"path\":\"x\",\"path\":\"y\"}"),
        made("b", "other", "{}"),
        made("c", "read", "{\"path\":\"cut")
    ]);
    stand_in(&e, model, vec![reply("length", Value::Null, calls.clone())]).await;
    let (st, answer) = chat(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(answer["choices"][0]["finish_reason"], "length");
    assert_eq!(answer["choices"][0]["message"]["tool_calls"], calls);
    assert_eq!(
        answer["harness_telemetry"]["tool_calls_flagged"],
        json!([
            { "index": 0, "reason": "repeated_key" },
            { "index": 1, "reason": "unknown_name" },
            { "index": 2, "reason": "not_json" }
        ])
    );
}

#[tokio::test]
async fn what_cannot_be_done_with_tools_is_refused_before_anything_happens() {
    let e = env();
    let model = "v1tools-refused";
    let seen = stand_in(&e, model, vec![reply("stop", json!("no"), Value::Null)]).await;
    let named = |name: &str| json!({ "type": "function", "function": { "name": name } });
    let mut strict = tool();
    strict["function"]["strict"] = json!(true);
    let user = json!({ "role": "user", "content": "hi" });
    let asked =
        json!({ "role": "assistant", "content": null, "tool_calls": [made(MARK, MARK, "{}")] });
    let cases = [
        ("tools", json!({ "provider": "gemini" })),
        ("tools", json!({ "provider": "claude" })),
        ("tools", json!({ "tools": [strict] })),
        ("tools", json!({ "tools": [ { "type": MARK } ] })),
        ("tools", json!({ "tools": [MARK] })),
        ("tools", json!({ "tools": [tool(), tool()] })),
        ("tools", json!({ "tools": null, "messages": [user, asked] })),
        ("tool_choice", json!({ "tool_choice": MARK })),
        ("tools", json!({ "tool_choice": named(MARK) })),
        (
            "tool_choice",
            json!({ "tools": [], "tool_choice": "required" }),
        ),
        ("tools", json!({ "provider": "deepseek" })),
        (
            "function_call",
            json!({ "function_call": { "name": MARK } }),
        ),
        ("functions", json!({ "functions": [ { "name": MARK } ] })),
        ("stream", json!({ "stream": true })),
        ("n", json!({ "n": 2 })),
        ("messages", json!({ "messages": [user, asked] })),
        (
            "messages",
            json!({ "messages": [user, { "role": "tool", "tool_call_id": MARK, "content": "r" }] }),
        ),
        (
            "messages.tool_call_id",
            json!({ "messages": [user, { "role": "tool", "content": MARK }] }),
        ),
        (
            "messages.tool_calls",
            json!({ "messages": [ { "role": "user", "content": "q", "tool_calls": [made("a", "read", "{}")] } ] }),
        ),
        (
            "messages.tool_calls",
            json!({ "messages": [user, { "role": "assistant", "tool_calls": [ { "id": MARK, "type": "custom" } ] }] }),
        ),
    ];
    for (param, extra) in cases {
        let (st, answer) = chat(&e, &request(model, extra.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{extra}: {answer}");
        assert_eq!(answer["error"]["param"], param, "{extra}: {answer}");
        assert!(!answer.to_string().contains(MARK), "{extra}: {answer}");
        untouched(&e, &seen, param);
    }
}

#[tokio::test]
async fn a_hidden_value_where_nothing_can_be_cleaned_is_refused_before_anything_happens() {
    let e = env();
    let model = "v1tools-hidden";
    let seen = stand_in(&e, model, vec![reply("stop", json!("no"), Value::Null)]).await;
    let value = ["zzmade-up-", "value-as-a-tool-name"].concat();
    crate::sandbox::register_secret_value(&value);

    let mut named = tool();
    named["function"]["name"] = json!(value);
    let mut schema = tool();
    schema["function"]["parameters"] = json!({ "type": "object", "title": value });
    let history = |id: &str, name: &str| {
        json!({ "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": null, "tool_calls": [made(id, name, "{}")] },
            { "role": "tool", "tool_call_id": id, "content": "r" }
        ] })
    };
    let cases = [
        ("tools", json!({ "tools": [named] })),
        ("tools", json!({ "tools": [schema] })),
        ("messages", history(&value, "read")),
        ("messages", history("c1", &value)),
    ];
    for (param, extra) in cases {
        let (st, answer) = chat(&e, &request(model, extra.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{extra}: {answer}");
        assert_eq!(answer["error"]["param"], param, "{extra}: {answer}");
        assert!(!answer.to_string().contains(&value), "{answer}");
        untouched(&e, &seen, param);
    }
}

#[tokio::test]
async fn a_call_although_none_was_asked_for_is_listed() {
    let e = env();
    let model = "v1tools-none";
    let call = made("c9", "read", "{}");
    let replies = vec![reply("tool_calls", Value::Null, json!([call]))];
    let seen = stand_in(&e, model, replies).await;
    let (st, answer) = chat(&e, &request(model, json!({ "tool_choice": "none" }))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(seen.lock().unwrap()[0]["tool_choice"], "none");
    assert_eq!(answer["choices"][0]["message"]["tool_calls"], json!([call]));
    assert_eq!(
        answer["harness_telemetry"]["tool_calls_flagged"],
        json!([{ "index": 0, "reason": "not_asked_for" }])
    );
}

/// As some libraries send it.
#[tokio::test]
async fn one_call_at_a_time_the_old_field_and_a_call_without_a_type_are_taken() {
    let e = env();
    let model = "v1tools-loose";
    let seen = stand_in(&e, model, vec![reply("stop", json!("ok"), Value::Null)]).await;
    let mut call = made("c1", "read", "{}");
    call.as_object_mut().unwrap().remove("type");
    let extra = json!({ "parallel_tool_calls": false, "function_call": "auto", "messages": [
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": null, "tool_calls": [call] },
        { "role": "tool", "tool_call_id": "c1", "content": "r" }
    ] });
    let (st, answer) = chat(&e, &request(model, extra)).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["harness_telemetry"]["ignored_fields"],
        json!(["parallel_tool_calls"])
    );
    let seen = seen.lock().unwrap();
    assert!(seen[0].get("parallel_tool_calls").is_none());
    let sent = seen[0]["messages"].as_array().unwrap();
    assert_eq!(sent[sent.len() - 2]["tool_calls"][0]["type"], "function");
}

#[tokio::test]
async fn a_request_that_is_refused_anyway_reads_no_key() {
    let (e, reads) = counting_env(Some("zzmade-up-key-nobody-reads-3306"));
    let model = "v1tools-noread";
    let seen = stand_in(&e, model, vec![reply("stop", json!("no"), Value::Null)]).await;
    let refused = |extra: Value| {
        let body = request(model, extra);
        let (e, reads) = (&e, &reads);
        async move {
            let (st, answer) = chat(e, &body).await;
            assert_ne!(st, StatusCode::OK, "{body}: {answer}");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "{body}: a key was read");
        }
    };
    refused(json!({ "provider": "gemini" })).await;
    refused(json!({ "tools": [tool(), tool()] })).await;
    refused(json!({ "privacy_class": "local_only" })).await;

    let lock = |on: bool| {
        e.db.set_setting(
            crate::privacy::LOCK_SETTING_KEY,
            &json!({ "enabled": on }),
            true,
        )
        .unwrap();
    };
    lock(true);
    refused(json!({})).await;
    lock(false);

    let airplane = "/api/settings/airplane-mode";
    let (st, answer) = call(&e, "PUT", airplane, &json!({ "enabled": true })).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    let before = reads.load(Ordering::SeqCst);
    let (st, answer) = chat(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{answer}");
    assert_eq!(reads.load(Ordering::SeqCst), before, "a key was read");
    assert_eq!(seen.lock().unwrap().len(), 0, "something was sent");
}

/// Without the read ahead of the check, the gate would learn the key only in
/// the call path, after a reservation.
#[tokio::test]
async fn a_key_that_is_only_in_the_store_is_refused_as_a_tool_name() {
    let key = ["zzmade-up-", "key-in-the-store-only-7719"].concat();
    let (e, reads) = counting_env(Some(&key));
    let model = "v1tools-storekey";
    let seen = stand_in(&e, model, vec![reply("stop", json!("no"), Value::Null)]).await;
    let mut named = tool();
    named["function"]["name"] = json!(key);
    let (st, answer) = chat(&e, &request(model, json!({ "tools": [named] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["param"], "tools", "{answer}");
    assert!(!answer.to_string().contains(&key), "{answer}");
    untouched(&e, &seen, "a key as a tool name");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_key_read_that_fails_is_not_tried_again() {
    let (e, reads) = counting_env(None);
    // The environment's key would stand in for the store's.
    if std::env::var_os("OPENROUTER_API_KEY").is_some() {
        return;
    }
    let model = "v1tools-noanswer";
    let seen = stand_in(&e, model, vec![reply("stop", json!("no"), Value::Null)]).await;
    let (st, answer) = chat(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{answer}");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    untouched(&e, &seen, "no key");
}

/// Through the check by itself: a route test would name a local engine's own
/// address if the check were lost.
#[test]
fn a_local_engine_is_not_asked_to_follow_a_choice() {
    let tools = ToolContext {
        tools: vec![ToolDef {
            name: "read".into(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
        }],
        choice: Some(ToolChoice::Required),
        ..ToolContext::default()
    };
    let refused = check_tools("ollama", &tools, &[]).err().unwrap();
    assert_eq!(refused.param, Some("tool_choice"));
}

#[tokio::test]
async fn what_is_not_read_inside_tools_is_named() {
    let e = env();
    let model = "v1tools-unread";
    stand_in(&e, model, vec![reply("stop", json!("ok"), Value::Null)]).await;
    let mut entry = tool();
    entry["cache"] = json!(MARK);
    entry["function"]["extra"] = json!(MARK);
    let extra = json!({ "tools": [entry], "parallel_tool_calls": true });
    let (st, answer) = chat(&e, &request(model, extra)).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["harness_telemetry"]["ignored_fields"],
        json!(["tools.cache", "tools.function.extra"])
    );
    assert_eq!(answer["choices"][0]["message"]["content"], "ok");
}

#[tokio::test]
async fn top_p_of_one_is_named_as_unused() {
    let e = env();
    let model = "v1tools-top-p";
    stand_in(&e, model, vec![reply("stop", json!("ok"), Value::Null)]).await;
    let (st, answer) = chat(&e, &request(model, json!({ "top_p": 1, "tools": [] }))).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["harness_telemetry"]["ignored_fields"],
        json!(["top_p"])
    );
}

#[tokio::test]
async fn local_only_airplane_mode_and_the_spending_limit_still_refuse_with_tools() {
    let e = env();
    let model = "v1tools-gates";
    let seen = stand_in(&e, model, vec![reply("stop", json!("ok"), Value::Null)]).await;
    let lock = |on: bool| {
        e.db.set_setting(
            crate::privacy::LOCK_SETTING_KEY,
            &json!({ "enabled": on }),
            true,
        )
        .unwrap();
    };

    let own = json!({ "privacy_class": "local_only" });
    let (st, answer) = chat(&e, &request(model, own)).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{answer}");
    assert!(answer.to_string().contains("Local Only"), "{answer}");

    lock(true);
    let (st, answer) = chat(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{answer}");
    lock(false);

    let airplane = "/api/settings/airplane-mode";
    let (st, answer) = call(&e, "PUT", airplane, &json!({ "enabled": true })).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
    let (st, answer) = chat(&e, &request(model, json!({}))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{answer}");
    assert!(answer.to_string().contains("Airplane Mode"), "{answer}");
    let (st, answer) = call(&e, "PUT", airplane, &json!({ "enabled": false })).await;
    assert_eq!(st, StatusCode::OK, "{answer}");

    // With a description this long the request costs more than one run may.
    let mut large = tool();
    large["function"]["description"] = json!("word ".repeat(12_000));
    price(&e, model, 1_000.0);
    let (st, answer) = chat(&e, &request(model, json!({ "tools": [large] }))).await;
    assert_eq!(st, StatusCode::PAYMENT_REQUIRED, "{answer}");
    assert_eq!(seen.lock().unwrap().len(), 0, "something was sent");
}
