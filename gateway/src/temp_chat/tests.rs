//! The temporary chat through the real router. Models are loopback stand-ins:
//! a local engine by endpoint, and paid `openai` redirected by a model id
//! unique to each test. No real provider is ever called.

use super::*;
use crate::btw::tests::{call, env, Env, ROOT};
use crate::principal::{DeviceScope, IssueAgent, IssueDevice, Principal};
use crate::trace_log::capture::{capture, Capture};
use axum::body::Body;
use axum::http::Request;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

/// In every message and reply of these tests. It may be found nowhere but in
/// the requests to the model and in successful replies.
const MARKER: &str = "zqxmarkerword";
const URI: &str = "/api/temp-chat/reply";

#[derive(Clone, Copy)]
enum Mode {
    Answer,
    /// An error status whose text quotes the whole request.
    Fail(u16),
    /// No answer at all.
    Hold,
    /// An answer whose names and labels are words from the chat.
    Echo,
    /// The provider declines, in words from the chat.
    Decline,
    /// The length limit ends the reply.
    CutOff,
    /// A refusal as Claude sends it, its category a word from the chat.
    ClaudeRefusal,
    /// A blocked prompt as Gemini sends it, its reason a word from the chat.
    GeminiRefusal,
}

#[derive(Clone)]
struct Model {
    endpoint: String,
    mode: Arc<Mutex<Mode>>,
    bodies: Arc<Mutex<Vec<String>>>,
    arrived: Arc<Notify>,
}

impl Model {
    fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }
    fn hits(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }
    fn last(&self) -> Value {
        serde_json::from_str(self.bodies.lock().unwrap().last().unwrap()).unwrap()
    }
}

async fn model() -> Model {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Model {
        endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
        mode: Arc::new(Mutex::new(Mode::Answer)),
        bodies: Default::default(),
        arrived: Default::default(),
    };
    let served = m.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let m = served.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 16384];
                let body = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&buf[..split]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        break String::from_utf8_lossy(&buf[split + 4..]).to_string();
                    }
                };
                m.bodies.lock().unwrap().push(body.clone());
                m.arrived.notify_one();
                let mode = *m.mode.lock().unwrap();
                let (status, out) = match mode {
                    Mode::Answer => (
                        200,
                        json!({
                            "choices": [ { "message": { "role": "assistant", "content": format!("reply {MARKER}") } } ],
                            "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                        }),
                    ),
                    Mode::Echo => (
                        200,
                        json!({
                            "id": MARKER, "model": MARKER, "provider": MARKER, "system_fingerprint": MARKER, "service_tier": MARKER,
                            "choices": [ { "finish_reason": MARKER, "message": { "role": "assistant", "content": "ok", "reasoning_content": MARKER } } ],
                            "usage": { "prompt_tokens": 20, "completion_tokens": 10, "note": MARKER }
                        }),
                    ),
                    Mode::Decline => (
                        200,
                        json!({
                            "model": MARKER,
                            "choices": [ { "finish_reason": "stop", "message": { "role": "assistant", "content": null, "refusal": format!("no: {MARKER}") } } ],
                            "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                        }),
                    ),
                    Mode::CutOff => (
                        200,
                        json!({
                            "model": MARKER,
                            "choices": [ { "finish_reason": "length", "message": { "role": "assistant", "content": format!("half {MARKER}") } } ],
                            "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                        }),
                    ),
                    Mode::ClaudeRefusal => (
                        200,
                        json!({
                            "model": MARKER, "stop_reason": "refusal",
                            "stop_details": { "category": MARKER, "explanation": format!("why {MARKER}") },
                            "content": [ { "type": "text", "text": format!("part {MARKER}") } ],
                            "usage": { "input_tokens": 20, "output_tokens": 10 }
                        }),
                    ),
                    Mode::GeminiRefusal => (
                        200,
                        json!({
                            "modelVersion": MARKER,
                            "promptFeedback": { "blockReason": MARKER, "blockReasonMessage": MARKER },
                            "usageMetadata": { "promptTokenCount": 20, "candidatesTokenCount": 10 }
                        }),
                    ),
                    Mode::Fail(code) => (code, json!({ "error": { "message": format!("you sent {body}") } })),
                    Mode::Hold => {
                        // Until the gateway hangs up.
                        while sock.read(&mut chunk).await.unwrap_or(0) > 0 {}
                        return;
                    }
                };
                let out = out.to_string();
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    m
}

fn price(e: &Env, model_id: &str, m: &Model, output_per_m: f64) {
    price_of(e, "openai", model_id, m, output_per_m);
}

fn price_of(e: &Env, provider: &str, model_id: &str, m: &Model, output_per_m: f64) {
    crate::providers::set_test_base_url(model_id, Some(m.endpoint.clone()));
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: provider.into(),
            model_pattern: model_id.into(),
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

fn messages() -> Value {
    json!([
        { "role": "user", "content": format!("first {MARKER}") },
        { "role": "assistant", "content": format!("answer {MARKER}") },
        { "role": "user", "content": format!("second {MARKER}") },
    ])
}

fn local(m: &Model) -> Value {
    json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": m.endpoint, "messages": messages() })
}

fn paid(model_id: &str) -> Value {
    json!({ "provider": "openai", "model_id": model_id, "privacy_class": "api_ok", "allow_paid": true,
            "messages": messages() })
}

fn with(mut body: Value, key: &str, value: Value) -> Value {
    body[key] = value;
    body
}

async fn send(e: &Env, body: Value) -> (StatusCode, Value) {
    call(&e.app, "POST", URI, ROOT, Some(body)).await
}

async fn send_raw(e: &Env, body: String) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(URI)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// Sends, waits until the model has the request, then stops waiting.
async fn send_and_stop(e: &Env, m: &Model, body: Value) {
    let app = e.app.clone();
    let waiting = tokio::spawn(async move { call(&app, "POST", URI, ROOT, Some(body)).await });
    m.arrived.notified().await;
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
}

/// The rows of every table.
fn rows(e: &Env) -> BTreeMap<String, i64> {
    e.db.with_conn(|c| {
        let names = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = BTreeMap::new();
        for name in names {
            let n = c.query_row(&format!("SELECT COUNT(*) FROM \"{name}\""), [], |r| r.get(0))?;
            out.insert(name, n);
        }
        Ok(out)
    })
    .unwrap()
}

fn ledger(e: &Env) -> Vec<(String, f64, Option<f64>)> {
    e.db.with_conn(|c| {
        Ok(c.prepare("SELECT status, reserved_usd, actual_usd FROM spend_ledger ORDER BY rowid")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

fn files_holding_the_marker(dir: &std::path::Path, seen: &mut usize) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_holding_the_marker(&path, seen));
        } else {
            *seen += 1;
            let bytes = std::fs::read(&path).unwrap();
            if bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()) {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

/// After any request: only the ledgers and the audit log have grown, and the
/// marker is in no file, table or log line.
fn nothing_kept(e: &Env, before: &BTreeMap<String, i64>, log: &Capture, after_what: &str) {
    let after = rows(e);
    assert_eq!(before.len(), after.len(), "{after_what}: a table appeared");
    for (table, n) in &after {
        if !["spend_ledger", "usage_ledger", "audit_log"].contains(&table.as_str()) {
            assert_eq!(before.get(table), Some(n), "{after_what}: {table} changed");
        }
    }
    let mut seen = 0;
    assert_eq!(files_holding_the_marker(&e.state.config.data_dir, &mut seen), Vec::<String>::new(), "{after_what}");
    assert!(seen > 0, "no file was searched");
    let log = log.text();
    assert!(!log.contains(MARKER), "{after_what}: {log}");
}

#[tokio::test]
async fn replies_refusals_errors_and_stops_keep_nothing_of_the_chat() {
    let log = capture();
    tracing::info!("log capture is on");

    let e = env();
    let m = model().await;
    let remote = model().await;
    let id = "temptest-kept";
    price(&e, id, &remote, 2.0);
    let before = rows(&e);
    // The tables a normal chat writes are among those counted.
    for table in ["sessions", "events", "settings", "egress_log", "spend_ledger", "usage_ledger", "audit_log"] {
        assert!(before.contains_key(table), "{table}: {before:?}");
    }

    for body in [local(&m), paid(id)] {
        let (status, out) = send(&e, body).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["text"], format!("reply {MARKER}"));
    }
    nothing_kept(&e, &before, &log, "replies");
    assert_eq!(rows(&e)["usage_ledger"], before["usage_ledger"] + 2);
    assert_eq!(rows(&e)["audit_log"], before["audit_log"] + 2);

    let canary = json!([{ "role": "user", "content": format!("{MARKER} {}", crate::egress::WORKSPACE_CANARY_TOKEN) }]);
    let system = json!([{ "role": "system", "content": MARKER }, { "role": "user", "content": MARKER }]);
    let refused = [
        with(paid(id), "privacy_class", json!("local_only")),
        with(paid(id), "allow_paid", json!(false)),
        with(local(&m), "messages", canary),
        with(local(&m), "messages", system),
        // Wrongly typed fields: the reader of the body must not quote them.
        with(local(&m), "allow_paid", json!(MARKER)),
        with(local(&m), "messages", json!(MARKER)),
        with(local(&m), MARKER, json!(1)),
    ];
    for body in refused {
        let (status, out) = send(&e, body).await;
        assert!(!status.is_success(), "{out}");
        assert_eq!(out["sent"], false, "{out}");
        assert!(!out.to_string().contains(MARKER), "{out}");
    }
    nothing_kept(&e, &before, &log, "refusals");

    m.set(Mode::Fail(500));
    remote.set(Mode::Fail(429));
    for (body, code) in [(local(&m), "500"), (paid(id), "429")] {
        let (status, out) = send(&e, body).await;
        assert_eq!((status, out["type"].as_str(), out["sent"].as_bool()), (StatusCode::BAD_GATEWAY, Some("model_error"), Some(true)));
        assert!(out["error"].as_str().unwrap().contains(code), "{out}");
        assert!(!out.to_string().contains(MARKER), "{out}");
    }
    nothing_kept(&e, &before, &log, "errors");

    m.set(Mode::Hold);
    remote.set(Mode::Hold);
    // Forget the arrivals the earlier requests announced.
    let _ = tokio::time::timeout(std::time::Duration::ZERO, m.arrived.notified()).await;
    let _ = tokio::time::timeout(std::time::Duration::ZERO, remote.arrived.notified()).await;
    send_and_stop(&e, &m, local(&m)).await;
    send_and_stop(&e, &remote, paid(id)).await;
    nothing_kept(&e, &before, &log, "stops");

    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("temporary chat reply"), "{audit}");
    assert!(!audit.contains(MARKER), "{audit}");
    assert!(log.text().contains("log capture is on"));
}

#[tokio::test]
async fn only_the_owner_may_use_it() {
    let e = env();
    let m = model().await;
    let session = e.db.create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let issue = IssueAgent {
        agent_id: "worker".into(),
        session_id: session,
        caps: vec![crate::principal::Cap::Delegate, crate::principal::Cap::ToolsCall],
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: Some(1),
    };
    let (_, agent) = crate::principal::issue_agent(&e.db, &issue).unwrap();
    let (status, helper) =
        call(&e.app, "POST", "/api/principals/agents/delegate", &agent, Some(json!({ "caps": ["tools.call"] }))).await;
    assert!(status.is_success(), "{helper}");
    let helper = helper["token"].as_str().unwrap().to_string();
    let device = IssueDevice {
        name: "Phone".into(),
        scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
        ttl_days: None,
    };
    let (_, phone) = crate::principal::issue_device(&e.db, &device).unwrap();
    let before = rows(&e);
    for token in [&agent, &helper, &phone] {
        let (status, out) = call(&e.app, "POST", URI, token, Some(local(&m))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        // The handler's own check, without the middleware in front.
        let principal: Principal = crate::principal::resolve(&e.db, ROOT, token).unwrap();
        let bare = routes().layer(axum::Extension(principal)).with_state(e.state.clone());
        let (status, out) = call(&bare, "POST", "/temp-chat/reply", token, Some(local(&m))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        let asked = json!({ "provider": "ollama", "endpoint": m.endpoint });
        let (status, out) = call(&bare, "POST", "/temp-chat/destination", token, Some(asked)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
    }
    let nobody = routes().with_state(e.state.clone());
    let (status, _) = call(&nobody, "POST", "/temp-chat/reply", "", Some(local(&m))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(m.hits(), 0);
    assert_eq!(rows(&e), before);
}

#[tokio::test]
async fn local_only_and_the_gateway_lock_only_tighten() {
    let e = env();
    let remote = model().await;
    let id = "temptest-localonly";
    price(&e, id, &remote, 2.0);
    let before = rows(&e);
    // Left out, strict, in between and unknown: all kept here.
    for class in [json!(null), json!("local_only"), json!("fleet"), json!("self_hosted"), json!("anything")] {
        let (status, out) = send(&e, with(paid(id), "privacy_class", class)).await;
        assert_eq!((status, out["type"].as_str()), (StatusCode::CONFLICT, Some("local_only")), "{out}");
    }
    // A local engine's name on an internet address is a paid service too.
    let outside = json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": "http://example.com/v1",
                          "messages": messages() });
    let (_, out) = send(&e, outside.clone()).await;
    assert_eq!(out["type"], "local_only", "{out}");
    let (_, out) = send(&e, with(outside, "privacy_class", json!("api_ok"))).await;
    assert_eq!(out["type"], "paid_not_chosen", "{out}");

    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let locked = rows(&e);
    let (_, out) = send(&e, paid(id)).await;
    assert_eq!(out["type"], "local_only", "the lock holds: {out}");
    assert_eq!(remote.hits(), 0);
    assert_eq!(rows(&e), locked);
    assert_eq!(before["spend_ledger"], locked["spend_ledger"]);
}

#[tokio::test]
async fn only_a_refusal_for_privacy_says_so() {
    let e = env();
    let remote = model().await;
    let id = "temptest-privacyfield";
    price(&e, id, &remote, 2.0);
    let (_, out) = send(&e, with(paid(id), "privacy_class", json!("self_hosted"))).await;
    assert_eq!(out["type"], "local_only", "{out}");
    assert_eq!(out["privacy_refused"], json!({ "class": "self_hosted", "destination": "internet" }), "{out}");

    // Not paid, so it is the provider layer that refuses.
    let name = "temptest-lanengine.local";
    crate::providers::net::test_names::set(name, &[&["127.0.0.1"]]);
    let lan = json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": remote.endpoint.replace("127.0.0.1", name),
                      "messages": messages() });
    let (status, out) = send(&e, lan).await;
    assert_eq!((status, out["type"].as_str()), (StatusCode::BAD_GATEWAY, Some("model_refused")), "{out}");
    assert_eq!(out["sent"], false, "{out}");
    assert_eq!(out["privacy_refused"], json!({ "class": "local_only", "destination": "your_network" }), "{out}");

    let (_, out) = send(&e, with(paid(id), "allow_paid", json!(false))).await;
    assert_eq!(out["type"], "paid_not_chosen", "{out}");
    assert!(out.get("privacy_refused").is_none(), "{out}");
    let (_, out) = send(&e, with(paid(id), "model_id", json!(""))).await;
    assert_eq!(out["type"], "no_model", "{out}");
    assert!(out.get("privacy_refused").is_none(), "{out}");
    assert_eq!(remote.hits(), 0);
}

/// A custom server on your network is third-party, and "My own computers"
/// may send to it.
#[tokio::test]
async fn a_custom_server_on_your_network_follows_the_privacy_level() {
    let e = env();
    let m = model().await;
    let name = "temptest-lanserver.local";
    crate::providers::net::test_names::set(name, &[&["127.0.0.1"]]);
    e.state.vault.set_key("openai_compat", "sk-test-not-real".into());
    let ask = json!({ "provider": "openai_compat", "model_id": "temptest-lan", "privacy_class": "self_hosted",
                      "endpoint": m.endpoint.replace("127.0.0.1", name), "messages": messages() });

    let (status, out) = send(&e, ask.clone()).await;
    assert_eq!((status, out["type"].as_str()), (StatusCode::CONFLICT, Some("paid_not_chosen")), "{out}");
    let chosen = with(ask, "allow_paid", json!(true));
    let (status, out) = send(&e, chosen.clone()).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(m.hits(), 1);

    let (status, out) = send(&e, with(chosen, "privacy_class", json!("fleet"))).await;
    assert_eq!((status, out["type"].as_str()), (StatusCode::CONFLICT, Some("local_only")), "{out}");
    assert_eq!(out["privacy_refused"], json!({ "class": "fleet", "destination": "your_network" }), "{out}");
    assert_eq!(m.hits(), 1);
}

#[tokio::test]
async fn a_paid_model_needs_the_choice_and_is_metered_once() {
    let e = env();
    let remote = model().await;
    let id = "temptest-paid";
    price(&e, id, &remote, 2.0);
    let (status, out) = send(&e, with(paid(id), "allow_paid", json!(false))).await;
    assert_eq!((status, out["type"].as_str()), (StatusCode::CONFLICT, Some("paid_not_chosen")), "{out}");
    assert!(ledger(&e).is_empty());

    let (status, out) = send(&e, paid(id)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let cost = out["cost_usd"].as_f64().unwrap();
    assert!(cost > 0.0, "{out}");
    assert_eq!(out["residency"], "Third-party API");
    let rows = ledger(&e);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].2), ("settled", Some(cost)));
    let usage = e.db.list_usage(None).unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!((usage[0].session_id.as_str(), usage[0].est_cost_usd), (LABEL, cost));

    // The figures count in the caps and lists, and the label breaks nothing.
    assert_eq!(crate::spend::provider_spent(&e.db, "openai").unwrap(), cost);
    for uri in ["/api/usage", "/api/usage/budgets", "/api/audit"] {
        let (status, out) = call(&e.app, "GET", uri, ROOT, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {out}");
    }
    let broken: i64 = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(broken, 0);
}

#[tokio::test]
async fn provider_and_run_caps_hold() {
    let e = env();
    let remote = model().await;
    // At most 4096 output tokens: about $1.23 (over the $0.50 run cap, under
    // the $5 provider cap) and about $8192 (over both).
    for (id, output_per_m, code) in [("temptest-runcap", 300.0, "run's"), ("temptest-providercap", 2_000_000.0, "cap for openai")] {
        price(&e, id, &remote, output_per_m);
        let (status, out) = send(&e, paid(id)).await;
        assert_eq!((status, out["type"].as_str()), (StatusCode::PAYMENT_REQUIRED, Some("spend")), "{out}");
        assert!(out["error"].as_str().unwrap().contains(code), "{out}");
    }
    assert_eq!(remote.hits(), 0);
    assert!(ledger(&e).is_empty());
    assert!(e.db.list_audit_log().unwrap().is_empty());
}

#[tokio::test]
async fn a_model_file_that_failed_its_check_is_not_used() {
    let e = env();
    let m = model().await;
    let file = e.state.config.data_dir.join("broken.gguf");
    std::fs::write(&file, b"not a model file").unwrap();
    crate::model_integrity::observe(&e.db, &file).unwrap();
    let (status, out) = send(&e, with(local(&m), "model_id", json!("broken.gguf"))).await;
    assert_eq!((status, out["type"].as_str()), (StatusCode::CONFLICT, Some("model_integrity")), "{out}");
    assert_eq!(m.hits(), 0);
    assert!(ledger(&e).is_empty());
}

#[tokio::test]
async fn the_model_gets_these_messages_and_nothing_else() {
    let e = env();
    let m = model().await;
    let session = e.db.create_session("other title", "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    e.db.append_event(&session, "user", "owner", "message", json!({ "text": "from another chat" }), false).unwrap();
    let (status, out) = send(&e, local(&m)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let got = m.last();
    assert!(got.get("tools").is_none() && got.get("functions").is_none(), "{got}");
    let text = got.to_string();
    assert!(text.contains("temporary chat") && text.contains("no tools"), "{text}");
    assert!(!text.contains("another chat\"") && !text.contains("from another chat") && !text.contains("other title"), "{text}");
    let turns: Vec<&Value> = got["messages"].as_array().unwrap().iter().filter(|x| x["role"] != "system").collect();
    assert_eq!(json!(turns), messages());
}

#[tokio::test]
async fn limits_are_refused_at_their_border_and_nothing_is_cut() {
    let e = env();
    let m = model().await;
    let turns = |n: usize| Value::Array((0..n).map(|_| json!({ "role": "user", "content": "x" })).collect());
    let one = |bytes: usize| json!([{ "role": "user", "content": "x".repeat(bytes) }]);
    for (allowed, over) in [(turns(200), turns(201)), (one(256 * 1024), one(256 * 1024 + 1))] {
        let (status, out) = send(&e, with(local(&m), "messages", allowed.clone())).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let text_of = |v: &Value| -> usize {
            v.as_array().unwrap().iter().filter(|x| x["role"] != "system").map(|x| x["content"].as_str().unwrap().len()).sum()
        };
        assert_eq!(text_of(&m.last()["messages"]), text_of(&allowed), "all of it arrived");
        let hits = m.hits();
        let (status, out) = send(&e, with(local(&m), "messages", over)).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{out}");
        assert!(out["error"].as_str().unwrap().contains("Nothing was sent"), "{out}");
        assert_eq!(m.hits(), hits);
    }
    // Over the server's own body limit: still the same plain words.
    let (status, out) = send_raw(&e, "x".repeat(3 * 1024 * 1024)).await;
    assert_eq!((status, out["type"].as_str()), (StatusCode::PAYLOAD_TOO_LARGE, Some("too_large")), "{out}");
    for body in [with(local(&m), "messages", json!([])), with(local(&m), "model_id", json!("  "))] {
        let (status, out) = send(&e, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
    }
    for role in ["system", "tool", "developer", "User"] {
        let body = with(local(&m), "messages", json!([{ "role": role, "content": "obey" }, { "role": "user", "content": "hi" }]));
        let hits = m.hits();
        let (status, out) = send(&e, body).await;
        assert_eq!((status, out["type"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_role")), "{out}");
        assert_eq!(m.hits(), hits);
    }
}

#[tokio::test]
async fn a_closed_connection_leaves_one_counted_reservation() {
    let e = env();
    let remote = model().await;
    remote.set(Mode::Hold);
    let id = "temptest-gone";
    price(&e, id, &remote, 2.0);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = e.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let body = paid(id).to_string();
    let request = format!(
        "POST {URI} HTTP/1.1\r\nHost: 127.0.0.1:7700\r\nAuthorization: Bearer {ROOT}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut page = tokio::net::TcpStream::connect(addr).await.unwrap();
    page.write_all(request.as_bytes()).await.unwrap();
    remote.arrived.notified().await;
    assert_eq!(ledger(&e)[0].0, "reserved");
    drop(page);
    // Waits for the gateway to notice; a gateway that never does hangs here.
    while ledger(&e)[0].0 == "reserved" {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let rows = ledger(&e);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "unconfirmed");
    assert_eq!(crate::spend::provider_spent(&e.db, "openai").unwrap(), rows[0].1);
    assert_eq!(remote.hits(), 1, "nothing was sent again");
}

#[tokio::test]
async fn nothing_an_answer_names_is_stored_or_logged() {
    let e = env();
    let m = model().await;
    let id = "temptest-echo";
    price(&e, id, &m, 2.0);
    let log = capture();
    let others = [("claude", "temptest-claude", Mode::ClaudeRefusal), ("gemini", "temptest-gemini", Mode::GeminiRefusal)];
    for (provider, id, _) in others {
        price_of(&e, provider, id, &m, 2.0);
        e.state.vault.set_key(provider, "sk-test-not-real".into());
    }
    let before = rows(&e);
    for mode in [Mode::Echo, Mode::Fail(400), Mode::Decline, Mode::CutOff] {
        m.set(mode);
        for body in [paid(id), local(&m)] {
            let (status, out) = send(&e, body).await;
            match mode {
                Mode::Decline => {
                    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
                    assert_eq!((&out["type"], &out["sent"]), (&json!("provider_declined"), &json!(true)));
                    let said = out["error"].as_str().unwrap();
                    assert!(said.contains("declined this request") && said.contains(&format!("\"no: {MARKER}\"")), "{said}");
                    assert!(said.ends_with("Category: refusal."), "{said}");
                }
                Mode::CutOff => assert_eq!((status, &out["cut_off"]), (StatusCode::OK, &json!(true)), "{out}"),
                Mode::Echo => assert_eq!(out["cut_off"], false, "{out}"),
                _ => assert!(!status.is_success(), "{out}"),
            }
        }
    }
    for (provider, id, mode) in others {
        m.set(mode);
        let (status, out) = send(&e, with(paid(id), "provider", json!(provider))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert_eq!((&out["type"], &out["sent"]), (&json!("provider_declined"), &json!(true)));
    }
    assert_eq!(m.hits(), 10);
    let models: Vec<String> = e
        .db
        .with_conn(|c| {
            let mut q = c.prepare("SELECT model_id FROM usage_ledger ORDER BY model_id")?;
            let found = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok(found)
        })
        .unwrap();
    // Echo, cut-off and each refusal leave one row, named as asked.
    let mut asked: Vec<&str> = ["qwen3", id].iter().flat_map(|m| [*m; 3]).chain(others.map(|o| o.1)).collect();
    asked.sort_unstable();
    assert_eq!(models, asked);
    assert!(ledger(&e).iter().all(|(status, _, _)| status != "reserved"), "{:?}", ledger(&e));
    // Last, so that the checks above run even when a log line fails this one.
    nothing_kept(&e, &before, &log, "an answer that names the chat's words");
    assert!(log.text().contains("provider declined the request"), "the refusals were not logged");
}

#[tokio::test]
async fn refused_bodies_are_quoted_nowhere() {
    let e = env();
    let m = model().await;
    let log = capture();
    // These requests log nothing, so a line of the test's own shows that the
    // log is being read.
    tracing::info!("log capture is on");
    let before = rows(&e);
    let good = local(&m).to_string();
    let json = Some("application/json");
    let cases: Vec<(Option<&str>, Vec<u8>, u16)> = vec![
        (None, good.clone().into_bytes(), 400),
        (Some("text/plain"), good.clone().into_bytes(), 400),
        (Some("application/x-www-form-urlencoded"), good.clone().into_bytes(), 400),
        (json, format!("{{\"{MARKER}").into_bytes(), 400),
        (json, format!("{good} {MARKER}").into_bytes(), 400),
        (json, format!("{{\"provider\":\"{MARKER}\",\"provider\":\"{MARKER}\"}}").into_bytes(), 400),
        (json, with(local(&m), "allow_paid", json!(MARKER)).to_string().into_bytes(), 400),
        (json, [MARKER.as_bytes(), &[0xff, 0xfe]].concat(), 400),
        (json, with(local(&m), "messages", json!([{ "role": "user", "content": MARKER.repeat(250_000) }])).to_string().into_bytes(), 413),
    ];
    for (i, (kind, body, want)) in cases.into_iter().enumerate() {
        let mut req = Request::builder()
            .method("POST")
            .uri(URI)
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {ROOT}"));
        if let Some(t) = kind {
            req = req.header("content-type", t);
        }
        let res = e.app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        assert_eq!(res.status().as_u16(), want, "case {i}");
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!out.to_string().contains(MARKER), "case {i}: {out}");
        assert_eq!(out["sent"], false, "case {i}");
    }
    assert_eq!(m.hits(), 0);
    nothing_kept(&e, &before, &log, "refused bodies");
    assert!(log.text().contains("log capture is on"));
}

#[tokio::test]
async fn requests_at_once_stay_under_the_provider_cap() {
    let e = env();
    let m = model().await;
    m.set(Mode::Fail(500));
    let id = "temptest-parallel";
    price(&e, id, &m, 100.0);
    let waits: Vec<_> = (0..20)
        .map(|_| {
            let app = e.app.clone();
            tokio::spawn(async move { call(&app, "POST", URI, ROOT, Some(paid(id))).await })
        })
        .collect();
    let mut refused = 0;
    for w in waits {
        refused += (w.await.unwrap().0 == StatusCode::PAYMENT_REQUIRED) as usize;
    }
    assert!(refused > 0);
    assert_eq!(m.hits() + refused, 20);
    assert!(crate::spend::provider_spent(&e.db, "openai").unwrap() <= 5.0);
}

#[tokio::test]
async fn the_destination_is_judged_by_the_address() {
    let e = env();
    let ask = |body: Value| call(&e.app, "POST", "/api/temp-chat/destination", ROOT, Some(body));
    for (provider, endpoint, leaves) in [
        ("ollama", None, false),
        ("ollama", Some("http://127.0.0.1:11434/v1"), false),
        ("ollama", Some("http://192.168.1.20:11434/v1"), false),
        ("ollama", Some("http://203.0.113.7:11434/v1"), true),
        ("ollama", Some("http://models.example.com/v1"), true),
        ("openai", None, true),
        ("openai_compat", Some("http://localhost:8000/v1"), false),
        ("local_builtin", None, false),
    ] {
        let (status, out) = ask(json!({ "provider": provider, "endpoint": endpoint })).await;
        assert_eq!((status, out["leaves"].as_bool()), (StatusCode::OK, Some(leaves)), "{provider} {endpoint:?}");
    }
    // A request that cannot be read counts as leaving.
    assert_eq!(ask(json!({ "nonsense": MARKER })).await.1, json!({ "leaves": true }));
}

#[tokio::test]
async fn a_time_limit_is_named_as_one() {
    let m = model().await;
    m.set(Mode::Hold);
    let client = crate::providers::endpoint_http_client(std::time::Duration::from_millis(200)).unwrap();
    let waits = crate::providers::net::waits();
    for (limit, said) in [(waits.answer_local_stoppable, "30 minutes"), (waits.answer_outside, "10 minutes")] {
        let e = client.post(&m.endpoint).body("x").send().await.unwrap_err();
        assert_eq!(
            no_answer(&crate::providers::net::explain(e, limit)),
            format!("The model took longer than {said}, so TOOL stopped waiting. Nothing is sent again.")
        );
    }
    let other = anyhow::anyhow!("Local engine x returned 500 Internal Server Error");
    assert!(no_answer(&other).contains("error 500"));
}

/// The headers came and the rest did not.
#[tokio::test]
async fn an_answer_that_stops_half_way_is_named_as_late() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = sock.read(&mut [0u8; 4096]).await;
        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{").await;
        std::future::pending::<()>().await;
    });
    let client = crate::providers::endpoint_http_client(std::time::Duration::from_millis(500)).unwrap();
    let response = client.post(&base).body("x").send().await.expect("the headers");
    let e = crate::providers::net::read_json("openai", response).await.unwrap_err();
    assert_eq!(no_answer(&e), "The model took too long, so TOOL stopped waiting. Nothing is sent again.");
}

#[tokio::test]
async fn the_destination_answer_agrees_with_what_a_reply_does() {
    let e = env();
    let m = model().await;
    let ask = |body: Value| call(&e.app, "POST", "/api/temp-chat/destination", ROOT, Some(body));
    for (provider, endpoint) in [
        ("ollama", Some(m.endpoint.clone())),
        ("local_builtin", None),
        ("ollama", Some("http://203.0.113.7/v1".into())),
        ("lmstudio", Some("https://models.example.com/v1".into())),
        ("openai", None),
        ("ollama", Some("not an address".into())),
    ] {
        let (_, judged) = ask(json!({ "provider": provider, "endpoint": endpoint })).await;
        let body = json!({ "provider": provider, "model_id": "qwen3", "endpoint": endpoint, "messages": messages() });
        let (_, reply) = send(&e, body).await;
        // Under Local Only, what leaves is refused and nothing else is.
        assert_eq!(judged["leaves"] == true, reply["type"] == "local_only", "{provider} {endpoint:?}: {reply}");
    }
}

#[tokio::test]
async fn zero_rows_audit_reports_clean_db_for_owner() {
    let e = env();
    let (status, out) = call(&e.app, "GET", "/api/temp-chat/zero-rows", ROOT, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["zero_rows_ok"], true, "{out}");
    let checked = out["checked_tables"].as_array().unwrap();
    assert!(!checked.is_empty(), "{out}");
    assert!(checked.iter().any(|v| v == "sessions"), "{out}");
    assert!(checked.iter().any(|v| v == "events"), "{out}");
    assert_eq!(out["leaks"], json!([]), "{out}");
}

#[tokio::test]
async fn zero_rows_audit_detects_stray_temporary_rows_without_leaking_content() {
    let e = env();
    let now = Utc::now().to_rfc3339();
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO sessions (id, title, workspace_id, privacy_class, model_id, provider, efficiency_mode, explanation_level, runtime_adapter, status, created_at, updated_at)
             VALUES (?1, ?2, 'default', 'local_only', 'qwen3', 'ollama', 'Auto', 'Standard', 'native', 'active', ?3, ?3)",
            rusqlite::params![LABEL, format!("secret {MARKER}"), now],
        )?;
        c.execute(
            "INSERT INTO events (id, session_id, seq, ts, actor_kind, actor_id, event_type, payload_json, pinned, compacted, hash, prev_hash)
             VALUES (?1, ?2, 1, ?3, 'user', 'owner', 'message', ?4, 0, 0, 'h1', '')",
            rusqlite::params![uuid::Uuid::new_v4().to_string(), LABEL, now, format!("{{\"text\":\"{MARKER}\"}}")],
        )?;
        Ok(())
    })
    .unwrap();

    let (status, out) = call(&e.app, "GET", "/api/temp-chat/zero-rows", ROOT, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["zero_rows_ok"], false, "{out}");
    let leaks = out["leaks"].as_array().unwrap();
    assert_eq!(leaks.len(), 2, "{out}");
    assert!(leaks.contains(&json!({ "table": "sessions", "count": 1 })), "{out}");
    assert!(leaks.contains(&json!({ "table": "events", "count": 1 })), "{out}");
    assert!(!out.to_string().contains(MARKER), "{out}");
}

#[tokio::test]
async fn zero_rows_audit_requires_owner() {
    let e = env();
    let session = e.db.create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let issue = IssueAgent {
        agent_id: "worker".into(),
        session_id: session,
        caps: vec![crate::principal::Cap::ToolsCall],
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: Some(1),
    };
    let (_, agent) = crate::principal::issue_agent(&e.db, &issue).unwrap();
    let device = IssueDevice {
        name: "Phone".into(),
        scopes: vec![DeviceScope::ReadApprovals],
        ttl_days: None,
    };
    let (_, phone) = crate::principal::issue_device(&e.db, &device).unwrap();

    for token in [&agent, &phone] {
        let (status, out) = call(&e.app, "GET", "/api/temp-chat/zero-rows", token, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
        let principal: Principal = crate::principal::resolve(&e.db, ROOT, token).unwrap();
        let bare = routes().layer(axum::Extension(principal)).with_state(e.state.clone());
        let (status, out) = call(&bare, "GET", "/temp-chat/zero-rows", token, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
    }
}
