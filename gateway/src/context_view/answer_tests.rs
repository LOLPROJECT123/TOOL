//! Which model answered, and what happens when a provider declines (#48).
//! Every provider here is a loopback stand-in; no real service is called.

use crate::api::AppState;
use crate::db::Database;
use crate::providers::replay::{self, Stop};
use crate::providers::{
    generate_completion, generate_completion_with_replay, set_test_base_url, ChatMessage, Declined, GenerationRequest,
    SecretVault,
};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
/// The provider's explanation. It must not reach a trace, a log or the audit.
const WHY: &str = "PLANTEDEXPLANATION";
/// Text produced before a refusal. It must not be kept anywhere.
const PARTIAL: &str = "PLANTEDPARTIALTEXT";

struct Env {
    _dir: tempfile::TempDir,
    db: Database,
    state: AppState,
    app: Router,
}

fn vault() -> SecretVault {
    let v = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    for p in ["claude", "gemini", "openai", "openai_compat"] {
        v.set_key(p, "sk-test-not-real".into());
    }
    v
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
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
        vault: vault(),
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
    Env { _dir: dir, db: state.db.clone(), app: crate::api::build_router(state.clone()), state }
}

async fn call_text(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, String) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn call(e: &Env, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (status, text) = call_text(&e.app, method, uri, ROOT, body).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

// ---- the stand-in ----

#[derive(Clone)]
struct StandIn {
    url: String,
    /// Bodies of the chat requests received.
    seen: Arc<Mutex<Vec<Value>>>,
}

impl StandIn {
    fn hits(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

/// Answers the n-th request with the n-th `(status, content type, body)`; the
/// last one repeats.
async fn serve(replies: Vec<(u16, &'static str, String)>) -> StandIn {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s = StandIn { url: format!("http://{}", listener.local_addr().unwrap()), seen: Arc::default() };
    let seen = s.seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let (seen, replies) = (seen.clone(), replies.clone());
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                let body = loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                    let Some(h) = req.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let len = String::from_utf8_lossy(&req[..h])
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    if req.len() >= h + 4 + len {
                        break serde_json::from_slice::<Value>(&req[h + 4..]).unwrap_or(Value::Null);
                    }
                };
                let n = {
                    let mut all = seen.lock().unwrap();
                    all.push(body);
                    all.len() - 1
                };
                let (status, kind, out) = replies[n.min(replies.len() - 1)].clone();
                // A kind ending "; dropped" closes before the promised length.
                let missing = if kind.ends_with("; dropped") { 100 } else { 0 };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len() + missing
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    s
}

fn json_reply(v: Value) -> (u16, &'static str, String) {
    (200, "application/json", v.to_string())
}

// ---- provider replies ----

fn claude(model: Option<&str>, content: Value, stop: &str, details: Value, usage: Value) -> Value {
    let mut v = json!({ "content": content, "stop_reason": stop, "stop_details": details, "usage": usage });
    if let Some(m) = model {
        v["model"] = json!(m);
    }
    v
}

fn said(text: &str) -> Value {
    json!([{ "type": "text", "text": text }])
}

fn usage() -> Value {
    json!({ "input_tokens": 400, "output_tokens": 7 })
}

fn details(category: Value) -> Value {
    json!({ "type": "refusal", "category": category, "explanation": WHY })
}

fn claude_refusal(content: Value) -> Value {
    claude(Some("claude-opus-5-5"), content, "refusal", details(json!("cyber")), usage())
}

fn claude_answer(model: &str, text: &str) -> Value {
    claude(Some(model), said(text), "end_turn", Value::Null, usage())
}

fn gemini(model: Option<&str>, text: &str, finish: &str) -> Value {
    let mut v = json!({
        "candidates": [{ "content": { "parts": [{ "text": text }] }, "finishReason": finish }],
        "usageMetadata": { "promptTokenCount": 40, "candidatesTokenCount": 3 }
    });
    if let Some(m) = model {
        v["modelVersion"] = json!(m);
    }
    v
}

fn openai(model: Option<&str>, message: Value, finish: &str) -> Value {
    let mut v = json!({
        "choices": [{ "message": message, "finish_reason": finish }],
        "usage": { "prompt_tokens": 40, "completion_tokens": 3 }
    });
    if let Some(m) = model {
        v["model"] = json!(m);
    }
    v
}

fn text_message(text: &str) -> Value {
    json!({ "role": "assistant", "content": text })
}

/// A request to `provider`, answered by `s` in place of the real service.
fn request(provider: &str, model: &str, s: &StandIn) -> GenerationRequest {
    set_test_base_url(model, Some(s.url.clone()));
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint: (provider == "openai_compat").then(|| s.url.clone()),
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage { role: "user".into(), content: "hello".into() }],
        temperature: 0.0,
        max_tokens: 64,
        context_limit: 8192,
    }
}

async fn run(provider: &str, model: &str, reply: Value) -> (anyhow::Result<crate::providers::GenerationResponse>, usize) {
    let s = serve(vec![json_reply(reply)]).await;
    let req = request(provider, model, &s);
    let out = generate_completion(&req, &crate::spend::Permit::unmetered_for_test(&req), &vault(), true, 0.0).await;
    (out, s.hits())
}

fn declined(out: anyhow::Result<crate::providers::GenerationResponse>) -> Declined {
    out.expect_err("a refusal is not an answer").downcast::<Declined>().expect("the typed refusal")
}

// ---- A. which model answered ----

#[tokio::test]
async fn each_provider_reports_the_answering_model_or_says_nothing() {
    for (provider, asked, other) in [
        ("claude", "claude-sonnet-5-5-who", "claude-opus-5-5"),
        ("gemini", "gemini-3-6-flash-who", "gemini-3-5-flash-lite"),
        ("openai_compat", "asked-who", "another-model"),
    ] {
        let reply = |model: Option<&str>| match provider {
            "claude" => claude(model, said("ok"), "end_turn", Value::Null, usage()),
            "gemini" => gemini(model, "ok", "STOP"),
            _ => openai(model, text_message("ok"), "stop"),
        };
        let dated = format!("{asked}-20261101");
        for (named, want) in [(Some(asked), Some(asked)), (Some(dated.as_str()), Some(dated.as_str())), (Some(other), Some(other)), (None, None)] {
            let (out, _) = run(provider, asked, reply(named)).await;
            let out = out.unwrap();
            assert_eq!(out.metrics.model_answered.as_deref(), want, "{provider} {named:?}");
            // The name a call is filed under is never empty.
            assert_eq!(out.model_used, want.unwrap_or(asked), "{provider} {named:?}");
        }
    }
}

#[tokio::test]
async fn a_local_engine_reports_the_answering_model_apart_from_the_one_asked() {
    for (named, want) in [(Some("real-name"), Some("real-name")), (None, None)] {
        let s = serve(vec![json_reply(openai(named, text_message("ok"), "stop"))]).await;
        let mut req = request("llamacpp", "alias", &s);
        req.endpoint = Some(s.url.clone());
        req.privacy_class = "local_only".into();
        let out = generate_completion(&req, &crate::spend::Permit::unmetered_for_test(&req), &vault(), true, 0.0).await.unwrap();
        assert_eq!(out.metrics.model_answered.as_deref(), want);
        assert_eq!(out.model_used, "alias");
    }
}

// ---- B. refusals ----

#[test]
fn stop_reasons_are_read_from_the_stop_field_only() {
    // An empty reply that ended normally is an answer, not a refusal.
    assert_eq!(replay::anthropic_stop(&json!({ "content": [], "stop_reason": "end_turn" })), Stop::Complete);
    assert_eq!(replay::anthropic_stop(&json!({ "content": said("I can't help with that."), "stop_reason": "end_turn" })), Stop::Complete);
    assert_eq!(
        replay::anthropic_stop(&json!({ "content": said("full"), "stop_reason": "refusal", "stop_details": null })),
        Stop::Declined { category: None, explanation: None }
    );
    assert_eq!(replay::anthropic_stop(&json!({ "stop_reason": "max_tokens" })), Stop::CutOff);
    assert_eq!(replay::anthropic_stop(&json!({ "stop_reason": "model_context_window_exceeded" })), Stop::CutOff);
    assert_eq!(replay::gemini_stop(&json!({ "candidates": [{ "finishReason": "STOP" }] })), Stop::Complete);
    assert_eq!(replay::gemini_stop(&json!({ "candidates": [{ "finishReason": "OTHER" }] })), Stop::Complete);
    assert_eq!(replay::gemini_stop(&json!({ "candidates": [{ "finishReason": "MAX_TOKENS" }] })), Stop::CutOff);
    assert_eq!(
        replay::gemini_stop(&json!({ "candidates": [{ "finishReason": "PUP_LIMITED_DISABLED" }] })),
        Stop::Declined { category: Some("PUP_LIMITED_DISABLED".into()), explanation: None }
    );
    assert_eq!(replay::openai_stop(&json!({ "message": { "content": "" }, "finish_reason": "stop" })), Stop::Complete);
    assert_eq!(replay::openai_stop(&json!({ "message": { "refusal": null }, "finish_reason": "length" })), Stop::CutOff);
}

#[tokio::test]
async fn a_refusal_in_any_shape_is_an_error_without_the_text() {
    let tool = json!([
        { "type": "text", "text": PARTIAL },
        { "type": "tool_use", "id": "t1", "name": "bash", "input": { "cmd": "ls" } }
    ]);
    let cases: Vec<(&str, &str, Value, Option<&str>, bool, bool)> = vec![
        // provider, model, reply, category, output had started, usage reported
        ("claude", "claude-sonnet-5-5-r1", claude_refusal(json!([])), Some("cyber"), false, true),
        ("claude", "claude-sonnet-5-5-r2", claude_refusal(said(PARTIAL)), Some("cyber"), true, true),
        ("claude", "claude-sonnet-5-5-r3", claude_refusal(tool), Some("cyber"), true, true),
        ("claude", "claude-sonnet-5-5-r4", claude(None, json!([]), "refusal", details(Value::Null), usage()), None, false, true),
        ("claude", "claude-sonnet-5-5-r5", claude(None, json!([]), "refusal", details(json!("Some New/Kind!")), usage()), Some("somenewkind"), false, true),
        ("claude", "claude-sonnet-5-5-r6", claude(None, json!([]), "refusal", Value::Null, json!({})), None, false, false),
        ("gemini", "gemini-3-6-flash-r1", gemini(None, PARTIAL, "SAFETY"), Some("safety"), true, true),
        ("gemini", "gemini-3-6-flash-r2", json!({ "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" } }), Some("prohibited_content"), false, false),
        ("openai_compat", "compat-r1", openai(None, text_message(PARTIAL), "content_filter"), Some("content_filter"), true, true),
        ("openai_compat", "compat-r2", openai(None, json!({ "content": null, "refusal": WHY }), "stop"), Some("refusal"), false, true),
        ("openai_compat", "compat-r3", openai(None, json!({ "content": PARTIAL, "tool_calls": [{ "id": "c" }] }), "content_filter"), Some("content_filter"), true, true),
    ];
    for (provider, model, reply, category, started, reported) in cases {
        let (out, hits) = run(provider, model, reply).await;
        let d = declined(out);
        assert_eq!(d.category.as_deref(), category, "{model}");
        assert_eq!(d.output_started, started, "{model}");
        assert_eq!(d.metrics.usage_reported, reported, "{model}");
        assert!(!format!("{d} {d:?}").contains(PARTIAL), "{model} kept the partial text");
        assert!(!d.to_string().contains(WHY), "{model}: a logged error would hold the explanation");
        assert!(d.message().starts_with(&d.to_string()), "{model}");
        assert!(d.to_string().contains("declined this request. Nothing was sent to another model."), "{d}");
        assert_eq!(hits, 1, "{model}: a second request left");
    }
}

#[tokio::test]
async fn a_providers_words_are_shown_without_hidden_characters() {
    let detail = json!({ "type": "refusal", "category": "cy\nber\u{200b}", "explanation": "one\ntwo\tthree\u{202e}four\u{200b}five\u{e0041}\u{2028}\u{2029}" });
    let reply = claude(None, json!([]), "refusal", detail, usage());
    let (out, _) = run("claude", "claude-sonnet-5-5-hidden", reply).await;
    let d = declined(out);
    assert_eq!(d.explanation.as_deref(), Some("one two threefourfive"));
    assert_eq!(d.category.as_deref(), Some("cyber"));
}

#[tokio::test]
async fn a_reply_cut_off_by_the_length_limit_is_marked_and_not_changed() {
    for (provider, model, reply) in [
        ("claude", "claude-sonnet-5-5-cut", claude(None, said("half"), "max_tokens", Value::Null, usage())),
        ("gemini", "gemini-3-6-flash-cut", gemini(None, "half", "MAX_TOKENS")),
        ("openai_compat", "compat-cut", openai(None, text_message("half"), "length")),
    ] {
        let (out, _) = run(provider, model, reply).await;
        let out = out.unwrap();
        assert!(out.metrics.cut_off, "{provider}");
        assert_eq!(out.text, "half", "{provider}");
    }
}

// ---- spend ----

fn ledger(db: &Database) -> Vec<(String, Option<f64>, f64)> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT status, actual_usd, reserved_usd FROM spend_ledger ORDER BY rowid")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
    .unwrap()
}

fn reserve(db: &Database, req: &GenerationRequest) -> crate::spend::Permit {
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
    crate::spend::reserve(db, &run, req).unwrap()
}

#[tokio::test]
async fn a_refusal_is_settled_on_the_reported_tokens_and_never_left_reserved() {
    let e = env();
    // Claude Sonnet 5.5 row: $2 in, $10 out. Answered by Opus 5.5: $4 / $20.
    for (model, reply, status, cost, source) in [
        ("claude-sonnet-5-5-s1", claude_refusal(json!([])), "settled", Some((400.0 * 4.0 + 7.0 * 20.0) / 1e6), "declined_may_not_be_billed"),
        (
            "claude-sonnet-5-5-s2",
            claude(None, json!([]), "refusal", Value::Null, json!({})),
            "unconfirmed",
            None,
            "declined_usage_not_reported_may_not_be_billed",
        ),
    ] {
        let s = serve(vec![json_reply(reply)]).await;
        let req = request("claude", model, &s);
        let permit = reserve(&e.db, &req);
        let d = declined(generate_completion(&req, &permit, &vault(), true, 0.0).await);
        // Other readers of the ledger see it too, when settled on reported tokens.
        let priced_by: String = e
            .db
            .with_conn(|c| Ok(c.query_row("SELECT price_source FROM spend_ledger ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(priced_by.ends_with("; may not be billed"), status == "settled", "{model}: {priced_by}");
        assert!(priced_by.len() > "; may not be billed".len(), "the price row's own source stays: {priced_by}");
        // Settled by the time the error is back, before the permit is dropped.
        let row = ledger(&e.db).pop().unwrap();
        assert_eq!((row.0.as_str(), row.1), (status, cost), "{model}");
        assert_eq!(d.metrics.cost_source, source);
        assert!(d.metrics.est_cost_usd > 0.0, "{model}: settled to nothing");
        // A Stop that lands now, or any later settle, changes nothing.
        permit.settle_declined(&mut d.metrics.clone());
        let mut other = d.metrics.clone();
        other.input_tokens = 999_999;
        permit.settle(&mut other);
        assert_eq!(ledger(&e.db).pop().unwrap(), row, "{model}: changed again");
    }
}

#[tokio::test]
async fn cost_uses_the_answering_models_price_when_it_is_on_file_and_says_which() {
    let e = env();
    let sonnet = (400.0 * 2.0 + 7.0 * 10.0) / 1e6;
    let opus = (400.0 * 4.0 + 7.0 * 20.0) / 1e6;
    for (model, named, cost, source) in [
        ("claude-sonnet-5-5-c1", Some("claude-opus-5-5"), opus, "price_row_answering_model"),
        ("claude-sonnet-5-5-c2", Some("claude-sonnet-5-5-20261101"), sonnet, "price_row"),
        // No price row fits this name, so the whole reservation is counted, not only the tokens used.
        ("claude-sonnet-5-5-c3", Some("a-model-with-no-price"), (160.0 * 2.5 + 512.0 * 10.0) / 1e6, "price_row_other_model_unconfirmed"),
        ("claude-sonnet-5-5-c4", None, sonnet, "price_row"),
    ] {
        let s = serve(vec![json_reply(claude(named, said("ok"), "end_turn", Value::Null, usage()))]).await;
        let req = request("claude", model, &s);
        let permit = reserve(&e.db, &req);
        let mut out = generate_completion(&req, &permit, &vault(), true, 0.0).await.unwrap();
        assert_eq!(permit.settle(&mut out.metrics), cost, "{model}");
        assert_eq!(out.metrics.cost_source, source, "{model}");
    }
}

#[tokio::test]
async fn a_retry_without_thinking_that_is_then_declined_is_settled_once() {
    let e = env();
    let first = (400, "application/json", json!({ "error": { "message": "thinking blocks cannot be used here" } }).to_string());
    let s = serve(vec![first, json_reply(claude_refusal(json!([])))]).await;
    let mut req = request("claude", "claude-sonnet-5-5-retry", &s);
    let native = json!([{ "type": "thinking", "thinking": "t", "signature": "sig" }, { "type": "text", "text": "before" }]);
    req.messages = [("user", "one"), ("assistant", "before"), ("user", "two")]
        .map(|(role, content)| ChatMessage { role: role.into(), content: content.into() })
        .to_vec();
    let target = replay::target_for(&req, &replay::anthropic_system(&req.explanation_level, &req.messages));
    let history = replay::ReplayHistory {
        records: vec![None, Some(replay::record(&target, replay::FORMAT_ANTHROPIC, native)), None],
        history_rewritten: false,
    };
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
    let permit = crate::spend::reserve_with_history(&e.db, &run, &req, &history).unwrap();
    let out = generate_completion_with_replay(&req, &permit, &history, &vault(), true, 0.0).await;
    assert!(out.expect_err("declined").is::<Declined>());
    assert_eq!(s.hits(), 2, "the 400 and the retry, nothing after the refusal");
    let rows = ledger(&e.db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "settled");
}

fn owner_price(db: &Database, pattern: &str, input: f64, output: f64) {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO model_prices (provider, model_pattern, match_kind, input_per_m, output_per_m, source, effective_from, expires_on)
             VALUES ('claude', ?1, 'exact', ?2, ?3, 'owner row', '2026-01-01', '2099-01-01')",
            rusqlite::params![pattern, input, output],
        )?;
        Ok(())
    })
    .unwrap();
}

/// One paid call: what it settled at, and the ledger's status, counted amount
/// and price source.
async fn priced(e: &Env, asked: &str, answered: &str) -> (f64, String, String, f64, f64, String) {
    let s = serve(vec![json_reply(claude(Some(answered), said("ok"), "end_turn", Value::Null, usage()))]).await;
    let req = request("claude", asked, &s);
    let permit = reserve(&e.db, &req);
    let mut out = generate_completion(&req, &permit, &vault(), true, 0.0).await.unwrap();
    let cost = permit.settle(&mut out.metrics);
    set_test_base_url(asked, None);
    let row = e
        .db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT status, reserved_usd, actual_usd, price_source FROM spend_ledger ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?)
        })
        .unwrap();
    let (status, reserved, actual, source): (String, f64, f64, String) = row;
    (cost, out.metrics.cost_source, status, reserved, actual, source)
}

#[tokio::test]
async fn a_dated_name_keeps_the_owners_price_and_a_sibling_model_does_not() {
    let e = env();
    // The owner's own price for a model the built-in table only knows by the
    // shorter "claude-opus-5" row.
    owner_price(&e.db, "claude-opus-5-9", 20.0, 100.0);
    let got = priced(&e, "claude-opus-5-9", "claude-opus-5-9-20261101").await;
    assert_eq!((got.0, got.1.as_str(), got.2.as_str()), ((400.0 * 20.0 + 7.0 * 100.0) / 1e6, "price_row", "settled"));
    assert_eq!(got.5, "owner row");

    // Another model with its own, longer row: that row.
    let got = priced(&e, "claude-opus-5", "claude-opus-5-5").await;
    let opus55 = (400.0 * 4.0 + 7.0 * 20.0) / 1e6;
    assert_eq!((got.0, got.1.as_str(), got.2.as_str()), (opus55, "price_row_answering_model", "settled"));

    // An answering model with no row at all: its price is not known, so the whole reservation is counted.
    let got = priced(&e, "claude-opus-5", "a-model-with-no-price").await;
    assert_eq!((got.0, got.1.as_str(), got.2.as_str()), ((157.0 * 6.25 + 512.0 * 25.0) / 1e6, "price_row_other_model_unconfirmed", "unconfirmed"));

    // Another model that only the shorter row matches: not a confirmed cost,
    // and the reservation stays counted.
    e.db.with_conn(|c| Ok(c.execute("DELETE FROM model_prices WHERE model_pattern = 'claude-opus-5-5'", [])?)).unwrap();
    let got = priced(&e, "claude-opus-5", "claude-opus-5-5").await;
    assert_eq!((got.1.as_str(), got.2.as_str()), ("price_row_other_model_unconfirmed", "unconfirmed"));
    assert!(got.3 >= got.4 && got.4 == got.0, "{got:?}");
}

/// Reserves for `asked` on the price table as it is, settles as answered by
/// `answered`, and gives the cost source, ledger status, cost and reservation.
fn settled_as(db: &Database, asked: &str, answered: &str) -> (String, String, f64, f64) {
    let req = GenerationRequest {
        provider: "claude".into(),
        model_id: asked.into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage { role: "user".into(), content: "hello".into() }],
        temperature: 0.0,
        max_tokens: 64,
        context_limit: 8192,
    };
    let permit = reserve(db, &req);
    let mut metrics: crate::providers::GenerationMetrics = serde_json::from_value(json!({
        "input_tokens": 400, "output_tokens": 7, "cached_tokens": 0, "ttft_ms": 0.0, "cold_load_ms": 0.0, "tok_per_sec": 0.0,
        "cache_hit_rate": 0.0, "context_used": 407, "context_limit": 8192, "est_cost_usd": 0.0, "cost_source": "estimated",
        "residency": "Third-party API", "warm_start": true, "usage_reported": true, "model_answered": answered
    }))
    .unwrap();
    let cost = permit.settle(&mut metrics);
    let (status, reserved) = db
        .with_conn(|c| {
            Ok(c.query_row("SELECT status, reserved_usd FROM spend_ledger ORDER BY rowid DESC LIMIT 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?)
        })
        .unwrap();
    (metrics.cost_source, status, cost, reserved)
}

#[test]
fn a_dated_answer_settles_on_the_built_in_rows() {
    let e = env();
    let settles = |asked: &str, answered: &str| {
        let got = settled_as(&e.db, asked, answered);
        assert_eq!((got.0.as_str(), got.1.as_str()), ("price_row", "settled"), "{asked} answered as {answered}: {got:?}");
        assert!(got.2 > 0.0 && got.2 < got.3, "{asked}: {got:?}");
    };
    // Built-in rows shorter than the model's name.
    settles("claude-sonnet-4-5", "claude-sonnet-4-5-20250929");
    settles("claude-opus-4-1", "claude-opus-4-1-20250805");
    settles("claude-sonnet-4-5-20250929", "claude-sonnet-4-5");
    settles("claude-sonnet-4-5", "claude-sonnet-4-5-2025-09-29");
    settles("claude-sonnet-4-5", "claude-sonnet-4-5-latest");
    // Every Claude name TOOL offers: the built-in rows and the chat's model.
    let mut names: Vec<String> = crate::spend::prices::seed_rows()
        .into_iter()
        .filter(|r| r.provider == "claude")
        .map(|r| r.model_pattern)
        .collect();
    assert!(names.len() > 10, "{names:?}");
    names.push("claude-sonnet-4-20250514".into());
    for name in &names {
        let short = name.strip_suffix("-20250514").unwrap_or(name);
        settles(short, &format!("{short}-20250514"));
    }
    // Other models, not dates.
    e.db.with_conn(|c| Ok(c.execute("DELETE FROM model_prices WHERE model_pattern = 'claude-opus-5-5'", [])?)).unwrap();
    for (asked, answered) in [("claude-opus-5", "claude-opus-5-5"), ("claude-sonnet-4-5", "claude-sonnet-4-5-mini")] {
        let got = settled_as(&e.db, asked, answered);
        assert_eq!(
            (got.0.as_str(), got.1.as_str()),
            ("price_row_other_model_unconfirmed", "unconfirmed"),
            "{asked} answered as {answered}: {got:?}"
        );
    }
}

// ---- the chat ----

fn chat(e: &Env, provider: &str, model: &str) -> String {
    e.db.create_session("c", "api_ok", model, provider, "Auto", "Standard", "native").unwrap().id
}

async fn send(e: &Env, sid: &str, provider: &str, model: &str, stream: bool) -> (StatusCode, Value) {
    let tail = if stream { "/stream" } else { "" };
    let body = json!({ "text": "a question", "provider": provider, "model_id": model, "privacy_class": "api_ok" });
    call(e, "POST", &format!("/api/sessions/{sid}/messages{tail}"), Some(body)).await
}

fn replies(e: &Env, sid: &str) -> Vec<Value> {
    e.db.list_events_since(sid, 0).unwrap().into_iter().filter(|ev| ev.actor_kind == "assistant").map(|ev| ev.payload).collect()
}

fn dump(db: &Database, table: &str) -> String {
    db.with_conn(|c| {
        let mut st = c.prepare(&format!("SELECT * FROM {table}"))?;
        let n = st.column_count();
        let mut rows = st.query([])?;
        let mut out = String::new();
        while let Some(r) = rows.next()? {
            for i in 0..n {
                match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Text(t) => out.push_str(&String::from_utf8_lossy(t)),
                    other => out.push_str(&format!("{other:?}")),
                }
                out.push('|');
            }
        }
        Ok(out)
    })
    .unwrap()
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..3000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn a_declined_chat_turn_stores_no_reply_and_no_explanation() {
    let logs = Logs::default();
    let sink = logs.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || sink.clone()).finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    // With a second dispatcher alive, a log line first reached by another test
    // is not switched off for this one.
    let _second = tracing::Dispatch::new(tracing_subscriber::fmt().with_writer(std::io::sink).finish());

    for (stream, model) in [(false, "claude-sonnet-5-5-chat"), (true, "claude-sonnet-5-5-stream")] {
        let e = env();
        let s = serve(vec![json_reply(claude_refusal(said(PARTIAL)))]).await;
        set_test_base_url(model, Some(s.url.clone()));
        let sid = chat(&e, "claude", model);
        let (status, v) = send(&e, &sid, "claude", model, stream).await;
        let shown = v.to_string();
        assert!(shown.contains("Claude declined this request. Nothing was sent to another model."), "{shown}");
        assert!(shown.contains("may be declined again"), "{shown}");
        assert!(shown.contains(&format!("Claude's explanation")) && shown.contains(WHY), "{shown}");
        assert!(!shown.contains(PARTIAL), "{shown}");
        if !stream {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
            assert_eq!(v["declined"]["category"], "cyber");
        }
        assert_eq!(s.hits(), 1);
        assert!(replies(&e, &sid).is_empty(), "a reply was stored");
        // The person's message stays.
        assert_eq!(e.db.list_events_since(&sid, 0).unwrap().len(), 1);
        assert_eq!(ledger(&e.db)[0].0, "settled");
        let usage = e.db.list_usage(Some(&sid)).unwrap();
        assert_eq!((usage.len(), usage[0].cost_source.as_str()), (1, "declined_may_not_be_billed"));

        until("the declined turn", || {
            crate::trace_log::store::turns(&e.db, &sid, 5)
                .unwrap()
                .iter()
                .flatten()
                .any(|r| r.kind == "turn" && r.status == "declined")
        })
        .await;
        let spans = crate::trace_log::store::turns(&e.db, &sid, 5).unwrap().remove(0);
        let span = spans.iter().find(|r| r.kind == "model_call").unwrap();
        assert_eq!(span.status, "declined");
        assert_eq!(span.error_class.as_deref(), Some("provider_declined"));
        assert_eq!(span.decline_category.as_deref(), Some("cyber"));
        assert_eq!(span.model_served.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(span.input_tokens, Some(400));
        let (_, trace) = call(&e, "GET", "/api/trace/status", None).await;
        assert_eq!(trace["declined"], 1);
        let (_, ctx) = call(&e, "GET", &format!("/api/sessions/{sid}/context"), None).await;
        let row = &ctx["turns"][0]["request"];
        assert_eq!((&row["declined"], &row["replied"]), (&json!(true), &json!(false)), "{row}");
        assert_eq!((&row["decline_category"], &row["model_served"]), (&json!("cyber"), &json!("claude-opus-5-5")));
        for table in ["trace_spans", "context_requests", "audit_log", "usage_ledger", "spend_ledger"] {
            let text = dump(&e.db, table);
            assert!(!text.contains(WHY) && !text.contains(PARTIAL), "{table}: {text}");
        }
        let (_, export) = call(&e, "GET", &format!("/api/trace/export?session_id={sid}"), None).await;
        assert!(export.to_string().contains("harness.decline_category") && !export.to_string().contains(WHY));
        set_test_base_url(model, None);
    }
    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    assert!(logged.contains("provider declined the request"), "the log must be captured for this to mean anything");
    assert!(!logged.contains(WHY) && !logged.contains(PARTIAL), "{logged}");
}

#[tokio::test]
async fn a_chat_reply_keeps_the_answering_model_and_the_cut_off_mark() {
    for (stream, model) in [(false, "claude-sonnet-5-5-mark1"), (true, "claude-sonnet-5-5-mark2")] {
        let e = env();
        let s = serve(vec![json_reply(claude(None, said("half"), "max_tokens", Value::Null, usage()))]).await;
        set_test_base_url(model, Some(s.url.clone()));
        let sid = chat(&e, "claude", model);
        let (status, _) = send(&e, &sid, "claude", model, stream).await;
        assert_eq!(status, StatusCode::OK);
        let stored = replies(&e, &sid).remove(0);
        assert_eq!(stored["text"], "half", "the mark is a field, not part of the text");
        assert_eq!(stored["metrics"]["cut_off"], true);
        assert_eq!(stored["metrics"]["model_answered"], Value::Null);
        let (_, ctx) = call(&e, "GET", &format!("/api/sessions/{sid}/context"), None).await;
        let row = &ctx["turns"][0]["request"];
        assert_eq!((&row["cut_off"], &row["served_tracked"], &row["model_served"]), (&json!(true), &json!(true), &Value::Null));
    }
}

/// The connection drops after the refusal arrived: it is still a refusal, and
/// the call is settled, not left as one of unknown outcome.
#[tokio::test]
async fn a_streamed_refusal_followed_by_a_dropped_connection_is_settled() {
    let e = env();
    let chunk = format!("data: {}\n\n", json!({ "choices": [{ "delta": { "refusal": WHY } }] }));
    let s = serve(vec![(200, "text/event-stream; dropped", chunk)]).await;
    let sid = e.db.create_session("c", "local_only", "m", "llamacpp", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "text": "hi", "provider": "llamacpp", "model_id": "m", "endpoint": s.url, "privacy_class": "local_only" });
    let (_, v) = call(&e, "POST", &format!("/api/sessions/{sid}/messages/stream"), Some(body)).await;
    assert!(v.to_string().contains("The model engine declined this request"), "{v}");
    assert_eq!(s.hits(), 1);
    assert!(replies(&e, &sid).is_empty(), "{v}");
    let rows = ledger(&e.db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "settled", "{rows:?}");
}

/// A local engine's stream: refusal or length limit in a later chunk.
#[tokio::test]
async fn a_streamed_local_reply_that_is_filtered_is_not_kept() {
    let chunk = |v: Value| format!("data: {v}\n\n");
    let piece = |text: &str| chunk(json!({ "model": "served-local", "choices": [{ "delta": { "content": text } }] }));
    for (finish, kept) in [("content_filter", false), ("length", true)] {
        let e = env();
        let body = format!("{}{}data: [DONE]\n\n", piece(PARTIAL), chunk(json!({ "choices": [{ "delta": {}, "finish_reason": finish }] })));
        let s = serve(vec![(200, "text/event-stream", body)]).await;
        let sid = e.db.create_session("c", "local_only", "m", "llamacpp", "Auto", "Standard", "native").unwrap().id;
        let body = json!({ "text": "hi", "provider": "llamacpp", "model_id": "m", "endpoint": s.url, "privacy_class": "local_only" });
        let (_, v) = call(&e, "POST", &format!("/api/sessions/{sid}/messages/stream"), Some(body)).await;
        assert_eq!(s.hits(), 1);
        if kept {
            let stored = replies(&e, &sid).remove(0);
            assert_eq!(stored["metrics"]["cut_off"], true, "{v}");
            assert_eq!(stored["metrics"]["model_answered"], "served-local");
        } else {
            assert!(replies(&e, &sid).is_empty(), "{v}");
            assert!(v.to_string().contains("The model engine declined this request"), "{v}");
            until("the declined call", || crate::trace_log::store::declined_count(&e.db).unwrap() == 1).await;
        }
    }
}

#[tokio::test]
async fn the_v1_endpoint_says_declined_and_does_not_invite_a_retry() {
    let e = env();
    let body = |model: &str| json!({ "model": model, "provider": "claude", "messages": [{ "role": "user", "content": "q" }] });
    let s = serve(vec![json_reply(claude_refusal(said(PARTIAL)))]).await;
    set_test_base_url("claude-sonnet-5-5-v1a", Some(s.url.clone()));
    let (status, v) = call(&e, "POST", "/v1/chat/completions", Some(body("claude-sonnet-5-5-v1a"))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!((&v["error"]["type"], &v["error"]["code"]), (&json!("provider_declined"), &json!("cyber")));
    assert!(!v.to_string().contains(PARTIAL));
    assert_eq!(s.hits(), 1);
    assert_eq!(ledger(&e.db)[0].0, "settled");

    let s = serve(vec![json_reply(claude(None, said("half"), "max_tokens", Value::Null, usage()))]).await;
    set_test_base_url("claude-sonnet-5-5-v1b", Some(s.url.clone()));
    let (status, v) = call(&e, "POST", "/v1/chat/completions", Some(body("claude-sonnet-5-5-v1b"))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["choices"][0]["finish_reason"], "length");
    assert_eq!(v["choices"][0]["message"]["content"], "half");
    assert_eq!(v["harness_telemetry"]["resolved_model"], Value::Null);
}

#[tokio::test]
async fn a_declined_cascade_draft_is_not_sent_to_the_strong_model() {
    let e = env();
    let s = serve(vec![json_reply(claude_refusal(json!([])))]).await;
    for m in ["claude-sonnet-5-5-cas1", "claude-opus-5-5-cas1"] {
        set_test_base_url(m, Some(s.url.clone()));
    }
    let body = json!({ "prompt": "p", "test_code": "assert False", "fast_provider": "claude", "fast_model": "claude-sonnet-5-5-cas1",
        "strong_provider": "claude", "strong_model": "claude-opus-5-5-cas1", "allow_paid_escalation": true, "privacy_class": "api_ok" });
    let (status, v) = call(&e, "POST", "/api/cascade/solve", Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(s.hits(), 1, "a second request left after a refusal");
}

#[tokio::test]
async fn a_declined_cascade_escalation_is_reported_and_nothing_follows() {
    let e = env();
    let draft = claude_answer("claude-sonnet-5-5", "```python\nx = 1\n```");
    let s = serve(vec![json_reply(draft), json_reply(claude_refusal(json!([])))]).await;
    for m in ["claude-sonnet-5-5-cas2", "claude-opus-5-5-cas2"] {
        set_test_base_url(m, Some(s.url.clone()));
    }
    let body = json!({ "prompt": "p", "test_code": "assert False", "fast_provider": "claude", "fast_model": "claude-sonnet-5-5-cas2",
        "strong_provider": "claude", "strong_model": "claude-opus-5-5-cas2", "allow_paid_escalation": true, "privacy_class": "api_ok" });
    let (status, v) = call(&e, "POST", "/api/cascade/solve", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["stopped_reason"], "escalation_declined", "{v}");
    assert!(v["escalation_error"].as_str().unwrap().contains("declined this request"));
    assert_eq!(s.hits(), 2);
    assert_eq!(ledger(&e.db).iter().filter(|r| r.0 == "reserved").count(), 0);
}

#[tokio::test]
async fn a_declined_bot_turn_and_team_run_send_nothing_more() {
    let e = env();
    let s = serve(vec![json_reply(claude_refusal(said(PARTIAL)))]).await;
    set_test_base_url("claude-sonnet-5-5-bot", Some(s.url.clone()));
    let (status, v) = call(&e, "POST", "/api/bots", Some(json!({ "name": "Helper", "job": "help", "provider": "claude", "model": "claude-sonnet-5-5-bot" }))).await;
    assert!(status.is_success(), "{v}");
    let id = v["id"].as_str().or_else(|| v["bot"]["id"].as_str()).unwrap().to_string();
    let (status, v) = call(&e, "POST", &format!("/api/bots/{id}/messages"), Some(json!({ "content": "hello" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("declined this request"), "{v}");
    assert_eq!(s.hits(), 1);
    assert!(!dump(&e.db, "superbot_messages").contains(PARTIAL));

    let s = serve(vec![json_reply(claude_refusal(said(PARTIAL)))]).await;
    set_test_base_url("claude-sonnet-5-5-team", Some(s.url.clone()));
    let member = |id: &str| json!({ "id": id, "display_name": id, "provider": "claude", "model_id": "claude-sonnet-5-5-team",
        "endpoint": null, "role": "planner", "muted": false, "max_cost_usd": null });
    let body = json!({ "task": "plan", "strategy": "vote", "privacy_class": "api_ok", "max_budget_usd": null,
        "max_rounds": 2, "participants": [member("a"), member("b")], "human_steering": null });
    let (status, v) = call(&e, "POST", "/api/teams/run", Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["declined"]["category"], "cyber", "{v}");
    assert_eq!(s.hits(), 1, "the other member or the critique round still ran");
}

#[tokio::test]
async fn a_declined_side_question_and_prompt_rewrite_keep_nothing() {
    let e = env();
    let s = serve(vec![json_reply(openai(None, text_message(PARTIAL), "content_filter"))]).await;
    let sid = e.db.create_session("c", "local_only", "m", "llamacpp", "Auto", "Standard", "native").unwrap().id;
    e.db.append_event(&sid, "user", "owner", "message", json!({ "text": "earlier" }), false).unwrap();
    let body = json!({ "session_id": sid, "question": "what happened?", "provider": "llamacpp", "model_id": "m", "endpoint": s.url });
    let (status, v) = call(&e, "POST", "/api/btw/ask", Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!((&v["type"], &v["sent"]), (&json!("provider_declined"), &json!(true)), "{v}");
    assert!(!v.to_string().contains(PARTIAL));
    assert_eq!(s.hits(), 1);
    assert_eq!(e.db.list_usage(Some(&sid)).unwrap().len(), 1);

    let slot = json!({ "provider": "llamacpp", "model_id": "m", "endpoint": s.url });
    let (status, v) = call(&e, "PUT", "/api/utility-slots/improve", Some(slot)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = call(&e, "POST", "/api/prompt/improve", Some(json!({ "text": "make this better please" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().ends_with("Your text is unchanged."), "{v}");
    assert_eq!(s.hits(), 2);
}

#[tokio::test]
async fn a_queued_message_that_is_declined_pauses_the_queue_and_keeps_the_rest() {
    let e = env();
    let model = "claude-sonnet-5-5-queue";
    let s = serve(vec![json_reply(claude_refusal(json!([])))]).await;
    set_test_base_url(model, Some(s.url.clone()));
    let sid = chat(&e, "claude", model);
    let add = |key: &str| json!({ "text": format!("message {key}"), "client_key": key, "provider": "claude", "model_id": model, "privacy_class": "api_ok" });
    let uri = format!("/api/chat-queue/{sid}/items");
    // Both are waiting before the first one's reply can arrive.
    for key in ["one", "two"] {
        let (status, v) = call(&e, "POST", &uri, Some(add(key))).await;
        assert!(status.is_success(), "{v}");
    }
    let view = format!("/api/chat-queue/{sid}");
    let mut last = Value::Null;
    for _ in 0..3000 {
        last = call(&e, "GET", &view, None).await.1;
        if last["paused"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(last["paused"].is_string(), "{last}");
    assert!(last.to_string().contains("message two"), "the waiting message was lost: {last}");
    let sent: Vec<_> = e.db.list_events_since(&sid, 0).unwrap().into_iter().filter(|ev| ev.actor_kind == "user").collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].payload["text"], "message one");
    assert_eq!(s.hits(), 1, "the second message went out after a refusal");
}

#[tokio::test]
async fn a_refusal_after_tucking_away_keeps_the_original_messages() {
    let e = env();
    let model = "claude-sonnet-5-5-compact";
    let s = serve(vec![json_reply(claude_refusal(json!([])))]).await;
    set_test_base_url(model, Some(s.url.clone()));
    let sid = chat(&e, "claude", model);
    for i in 0..12 {
        let text = format!("message {i} {}", "word ".repeat(200));
        e.db.append_event(&sid, "user", "owner", "message", json!({ "text": text }), false).unwrap();
    }
    let body = json!({ "text": "now", "provider": "claude", "model_id": model, "privacy_class": "api_ok", "context_limit": 2048 });
    let (status, v) = call(&e, "POST", &format!("/api/sessions/{sid}/messages"), Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let events = e.db.list_events_since(&sid, 0).unwrap();
    assert!(events.iter().any(|ev| ev.event_type == "compaction_summary"), "nothing was tucked away");
    for i in 0..12 {
        assert!(events.iter().any(|ev| ev.payload["text"].as_str().is_some_and(|t| t.starts_with(&format!("message {i} ")))));
    }
    assert!(events.iter().all(|ev| ev.actor_kind != "assistant"));
    assert_eq!(s.hits(), 1);
}

// ---- older rows ----

#[test]
fn replies_and_timing_rows_from_before_still_load() {
    let old: crate::providers::GenerationMetrics = serde_json::from_value(json!({
        "input_tokens": 1, "output_tokens": 1, "cached_tokens": 0, "ttft_ms": 0.0, "cold_load_ms": 0.0, "tok_per_sec": 0.0,
        "cache_hit_rate": 0.0, "context_used": 2, "context_limit": 8, "est_cost_usd": 0.0, "cost_source": "estimated",
        "residency": "Local", "warm_start": true
    }))
    .unwrap();
    assert_eq!((old.model_answered, old.cut_off), (None, false));
    let c = rusqlite::Connection::open_in_memory().unwrap();
    c.execute_batch(
        "CREATE TABLE trace_spans (span_id TEXT PRIMARY KEY, trace_id TEXT, parent_id TEXT, session_id TEXT, run_id TEXT,
            kind TEXT, status TEXT, start_ns INTEGER, duration_ns INTEGER, provider TEXT, model_asked TEXT, model_served TEXT,
            input_tokens INTEGER, output_tokens INTEGER, cached_tokens INTEGER, ttft_ms REAL, ttft_source TEXT,
            error_class TEXT, retry_count INTEGER, harness_version TEXT, privacy_class TEXT, left_computer INTEGER);
         INSERT INTO trace_spans (span_id, model_served) VALUES ('s', NULL);",
    )
    .unwrap();
    crate::trace_log::store::migrate(&c).unwrap();
    crate::trace_log::store::migrate(&c).unwrap();
    let got: (Option<String>, i64) =
        c.query_row("SELECT decline_category, served_tracked FROM trace_spans", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(got, (None, 0));
}

#[tokio::test]
async fn context_rows_from_before_still_load() {
    let e = env();
    let model = "claude-sonnet-5-5-oldrow";
    let s = serve(vec![json_reply(claude_answer(model, "ok"))]).await;
    set_test_base_url(model, Some(s.url.clone()));
    let sid = chat(&e, "claude", model);
    assert_eq!(send(&e, &sid, "claude", model, false).await.0, StatusCode::OK);
    e.db.with_conn(|c| {
        for column in ["served_tracked", "declined", "decline_category", "cut_off"] {
            c.execute_batch(&format!("ALTER TABLE context_requests DROP COLUMN {column}"))?;
        }
        crate::context_view::store::migrate(c)?;
        Ok(())
    })
    .unwrap();
    let (status, v) = call(&e, "GET", &format!("/api/sessions/{sid}/context"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let row = &v["turns"][0]["request"];
    assert_eq!((&row["served_tracked"], &row["declined"], &row["cut_off"]), (&json!(false), &json!(false), &json!(false)), "{row}");
}

// ---- the evaluation ----

#[tokio::test]
async fn declined_trials_are_counted_apart_and_not_tried_again() {
    let e = env();
    let s = serve(vec![json_reply(openai(None, text_message(PARTIAL), "content_filter"))]).await;
    let body = json!({ "provider": "llamacpp", "model_id": "fake-model", "endpoint": format!("{}/v1", s.url),
        "a": {}, "b": { "temperature": 0.9 }, "trials": 1 });
    let (status, v) = call(&e, "POST", "/api/benchmark/run", Some(body)).await;
    assert!(status.is_success(), "{v}");
    let id = v["run_id"].as_str().or_else(|| v["id"].as_str()).expect("a run id").to_string();
    let mut run = Value::Null;
    for _ in 0..6000 {
        run = call(&e, "GET", &format!("/api/benchmark/runs/{id}"), None).await.1;
        if run["status"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(run["status"], "done", "{run}");
    let arms = &run["results"]["arms"];
    let declined: u64 = [0, 1].iter().map(|&i| arms[i]["declined"].as_u64().unwrap_or(0)).sum();
    let errors: u64 = [0, 1].iter().map(|&i| arms[i]["errors"].as_u64().unwrap_or(0)).sum();
    assert_eq!(declined as usize, s.hits(), "one call per trial, none repeated: {run}");
    assert!(declined > 0 && errors == 0, "{run}");
    assert!(!run.to_string().contains(PARTIAL), "{run}");
}

// ---- C. the account note ----

#[tokio::test]
async fn only_the_owner_reads_or_writes_account_notes() {
    let e = env();
    let uri = "/api/spend/account-notes/claude";
    let body = json!({ "note": "personal, not transferable", "ends_on": "2000-01-01" });
    let (status, v) = call(&e, "PUT", uri, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["notes"][0]["note"], "personal, not transferable");
    assert!(v["notes"][0]["days_left"].as_i64().unwrap() < 0, "a past date has ended: {v}");
    assert!(!dump(&e.db, "audit_log").contains("not transferable"));

    let sid = chat(&e, "claude", "claude-sonnet-5-5");
    let (status, v) = call(&e, "POST", "/api/principals/agents", Some(json!({ "agent_id": "coder", "session_id": sid, "caps": [] }))).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let token = v["token"].as_str().expect("an agent token").to_string();
    for (method, uri, body) in [("GET", "/api/spend/account-notes", None), ("PUT", uri, Some(body))] {
        let (status, text) = call_text(&e.app, method, uri, &token, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {text}");
        assert!(!text.contains("transferable"));
    }
    for bad in [
        json!({ "note": "x", "ends_on": "soon" }),
        json!({ "note": "x".repeat(201), "ends_on": null }),
    ] {
        assert_eq!(call(&e, "PUT", uri, Some(bad)).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(call(&e, "PUT", "/api/spend/account-notes/nobody", Some(json!({ "note": "x", "ends_on": null }))).await.0, StatusCode::BAD_REQUEST);
    let (_, v) = call(&e, "PUT", uri, Some(json!({ "note": "", "ends_on": null }))).await;
    assert_eq!(v["notes"], json!([]));
    let _ = &e.state;
}
