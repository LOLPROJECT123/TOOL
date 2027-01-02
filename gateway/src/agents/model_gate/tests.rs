//! The gate, with a stand-in engine on this computer.

use super::*;
use crate::agents::channel::{Message, Tool};
use crate::btw::tests::{env, Env};
use crate::principal::{issue_agent, IssueAgent};
use serde_json::{json, Value};
use std::sync::atomic::AtomicUsize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

/// Answers every chat request the same way and counts them.
struct Engine {
    url: String,
    hits: Arc<AtomicUsize>,
    got: Arc<Notify>,
}

impl Engine {
    fn hits(&self) -> usize {
        self.hits.load(SeqCst)
    }
}

/// `body` `None`: the request is read and never answered.
async fn engine(status: &'static str, body: Option<Value>) -> Engine {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (hits, got) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    let (count, tell) = (hits.clone(), got.clone());
    tokio::spawn(async move {
        loop {
            let accepted = crate::providers::model_origin::tests::accept_chat(&listener).await;
            let Ok((mut sock, _)) = accepted else { return };
            let (count, tell, body) = (count.clone(), tell.clone(), body.clone());
            tokio::spawn(async move {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 8192]);
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                    let Some(split) = text.find("\r\n\r\n") else { continue };
                    let length = text[..split]
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + length {
                        break;
                    }
                }
                count.fetch_add(1, SeqCst);
                tell.notify_one();
                let Some(body) = body else {
                    std::future::pending::<()>().await;
                    return;
                };
                let out = body.to_string();
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    out.len()
                );
                let _ = sock.write_all(format!("{head}{out}").as_bytes()).await;
            });
        }
    });
    Engine { url, hits, got }
}

fn said(text: &str) -> Value {
    json!({
        "choices": [{ "message": { "role": "assistant", "content": text }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
    })
}

async fn answers() -> Engine {
    engine("200 OK", Some(said("hi"))).await
}

fn identity(e: &Env) -> Identity {
    let agent = IssueAgent {
        agent_id: "pi".into(),
        session_id: "s1".into(),
        caps: Vec::new(),
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: None,
    };
    let (agent, _token) = issue_agent(&e.db, &agent).unwrap();
    Identity { principal_id: agent.id, label: "agent:pi".into(), session_id: "s1".into() }
}

/// A model of an engine on this computer.
fn local(engine: &Engine) -> Pinned {
    Pinned {
        provider: "ollama".into(),
        model_id: "gate-local".into(),
        endpoint: Some(engine.url.clone()),
        privacy_class: "api_ok".into(),
    }
}

/// A priced model outside, answered by the stand-in, with the owner's setting on.
fn outside(e: &Env, model: &str, engine: &Engine) -> Pinned {
    crate::providers::set_test_base_url(model, Some(engine.url.clone()));
    let row = crate::spend::prices::PriceRow {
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
    };
    crate::spend::prices::upsert(&e.db, row).unwrap();
    allow_paid(e, true);
    Pinned {
        provider: "openai".into(),
        model_id: model.into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
    }
}

fn allow_paid(e: &Env, on: bool) {
    e.db.set_setting(crate::model_picker::ALLOW_PAID_KEY, &json!(on), true).unwrap();
}

fn switch_on(e: &Env, key: &str) {
    e.db.set_setting(key, &json!({ "enabled": true }), true).unwrap();
}

fn made(e: &Env, identity: Identity, pinned: Pinned) -> ModelGate {
    let ticked = Arc::new(AtomicBool::new(true));
    let limits = Limits::default();
    ModelGate::new(e.state.clone(), identity, pinned, &limits, 1.0, ticked).unwrap()
}

fn gate(e: &Env, pinned: Pinned) -> ModelGate {
    made(e, identity(e), pinned)
}

fn ask() -> Call {
    Call {
        messages: vec![Message {
            role: Role::User,
            content: "hello".into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }],
        tools: Vec::new(),
        max_tokens: 4096,
        tokens_left: 1_000_000,
    }
}

fn with_tool(description: &str) -> Call {
    let mut call = ask();
    call.tools.push(Tool {
        name: "read".into(),
        description: description.into(),
        parameters: r#"{"type":"object"}"#.into(),
    });
    call
}

fn rows(e: &Env, status: &str) -> i64 {
    e.db.with_conn(|c| {
        let sql = "SELECT COUNT(*) FROM spend_ledger WHERE status LIKE ?1";
        Ok(c.query_row(sql, [status], |r| r.get(0))?)
    })
    .unwrap()
}

/// The usage figures: session, provider, model, tokens in and out.
fn usage(e: &Env) -> Vec<(String, String, String, i64, i64)> {
    e.db.with_conn(|c| {
        let mut all = c.prepare(
            "SELECT session_id, provider, model_id, input_tokens, output_tokens
             FROM usage_ledger ORDER BY rowid",
        )?;
        let all = all.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        Ok(all.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

/// Refused, with nothing sent, reserved or counted as used.
async fn refused(e: &Env, gate: &ModelGate, call: Call, engine: &Engine) -> Refusal {
    let (hits, held, used) = (engine.hits(), rows(e, "%"), usage(e));
    let refusal = gate.call(call).await.unwrap_err();
    assert_eq!((engine.hits(), rows(e, "%"), usage(e)), (hits, held, used), "{refusal:?}");
    refusal
}

#[tokio::test]
async fn each_answered_call_is_in_the_usage_figures() {
    let (e, engine) = (env(), answers().await);
    let row = |provider: &str, model: &str| {
        ("s1".to_string(), provider.to_string(), model.to_string(), 20, 10)
    };
    gate(&e, local(&engine)).call(ask()).await.unwrap();
    assert_eq!(usage(&e), [row("ollama", "gate-local")]);
    gate(&e, outside(&e, "gate-usage", &engine)).call(ask()).await.unwrap();
    assert_eq!(usage(&e), [row("ollama", "gate-local"), row("openai", "gate-usage")]);
}

#[tokio::test]
async fn a_provider_without_a_key_is_refused_with_or_without_tools() {
    let (e, engine) = (env(), answers().await);
    let mut pinned = outside(&e, "gate-no-key", &engine);
    pinned.provider = "deepseek".into();
    let gate = gate(&e, pinned);
    assert_eq!(refused(&e, &gate, ask(), &engine).await, policy(NO_KEY));
}

#[tokio::test]
async fn calls_or_results_without_any_tool_are_refused() {
    let (e, engine) = (env(), answers().await);
    let gate = gate(&e, local(&engine));
    let mut call = ask();
    call.messages.push(Message {
        role: Role::Assistant,
        content: String::new(),
        tool_calls: vec![channel::ToolCall {
            id: "c1".into(),
            name: "read".into(),
            arguments: "{}".into(),
        }],
        tool_call_id: None,
    });
    call.messages.push(Message {
        role: Role::Tool,
        content: "a result".into(),
        tool_calls: Vec::new(),
        tool_call_id: Some("c1".into()),
    });
    let refusal = refused(&e, &gate, call, &engine).await;
    assert_eq!(refusal.cause, Cause::Policy);
    assert!(refusal.reason.contains("without any tool"), "{}", refusal.reason);

    let mut call = ask();
    call.messages[0].role = Role::Tool;
    let refusal = refused(&e, &gate, call, &engine).await;
    assert!(refusal.reason.contains("names no call"), "{}", refusal.reason);
}

#[tokio::test]
async fn a_run_whose_permission_ended_sends_nothing() {
    let (e, engine) = (env(), answers().await);
    let who = identity(&e);
    let id = who.principal_id.clone();
    let revoked = made(&e, who, local(&engine));
    crate::principal::revoke(&e.db, &id).unwrap();
    assert_eq!(refused(&e, &revoked, ask(), &engine).await, policy(REVOKED));

    let who = identity(&e);
    let id = who.principal_id.clone();
    let expired = made(&e, who, local(&engine));
    e.db.with_conn(|c| Ok(c.execute("UPDATE principals SET expires_at = 1 WHERE id = ?1", [id])?))
        .unwrap();
    assert_eq!(refused(&e, &expired, ask(), &engine).await, policy(EXPIRED));
}

#[tokio::test]
async fn tools_for_a_provider_that_takes_none_are_refused() {
    let (e, engine) = (env(), answers().await);
    let mut pinned = outside(&e, "gate-no-tools", &engine);
    pinned.provider = "claude".into();
    let refusal = refused(&e, &gate(&e, pinned), with_tool("reads"), &engine).await;
    assert_eq!(refusal.cause, Cause::Policy);
    assert!(refusal.reason.contains("cannot pass tools to Claude"), "{}", refusal.reason);
}

#[tokio::test]
async fn a_model_file_that_changed_is_refused() {
    let (e, engine) = (env(), answers().await);
    let record = crate::db::model_files::ModelFileRecord {
        path: "nowhere/gate-local.gguf".into(),
        file_name: "gate-local.gguf".into(),
        size: 1,
        mtime_unix: 1,
        sha256: "00".into(),
        gguf_version: Some(3),
        status: "changed".into(),
        expected_sha256: None,
        first_seen: "2026-01-01".into(),
        last_checked: "2026-01-01".into(),
        detail: "changed".into(),
    };
    e.db.upsert_model_file(&record).unwrap();
    let refusal = refused(&e, &gate(&e, local(&engine)), ask(), &engine).await;
    assert_eq!(refusal.cause, Cause::Policy);
}

#[tokio::test]
async fn local_only_keeps_a_model_outside_from_being_asked() {
    let (e, engine) = (env(), answers().await);
    let gate = gate(&e, outside(&e, "gate-lock", &engine));
    switch_on(&e, crate::privacy::LOCK_SETTING_KEY);
    let refusal = refused(&e, &gate, ask(), &engine).await;
    assert_eq!(refusal.cause, Cause::Policy);
    assert!(refusal.reason.contains("Local Only"), "{}", refusal.reason);
}

#[tokio::test]
async fn airplane_mode_turned_on_between_two_calls_stops_the_second() {
    let (e, engine) = (env(), answers().await);
    let gate = gate(&e, outside(&e, "gate-airplane", &engine));
    gate.call(ask()).await.unwrap();
    assert_eq!(engine.hits(), 1);
    switch_on(&e, crate::privacy::AIRPLANE_SETTING_KEY);
    let refusal = refused(&e, &gate, ask(), &engine).await;
    assert!(refusal.reason.contains("Airplane Mode"), "{}", refusal.reason);
}

#[tokio::test]
async fn the_privacy_level_of_the_work_is_kept() {
    let (e, engine) = (env(), answers().await);
    let mut pinned = outside(&e, "gate-level", &engine);
    pinned.privacy_class = "local_only".into();
    let refusal = refused(&e, &gate(&e, pinned), ask(), &engine).await;
    assert_eq!(refusal.cause, Cause::Policy);
}

#[tokio::test]
async fn a_hidden_value_in_a_tool_definition_is_refused() {
    let (e, engine) = (env(), answers().await);
    let call = with_tool(crate::egress::WORKSPACE_CANARY_TOKEN);
    let refusal = refused(&e, &gate(&e, local(&engine)), call, &engine).await;
    assert_eq!(refusal.cause, Cause::Policy);
    assert!(refusal.reason.contains("canary"), "{}", refusal.reason);
}

#[tokio::test]
async fn a_paid_model_needs_the_tick_and_the_setting_at_every_call() {
    let (e, engine) = (env(), answers().await);
    let pinned = outside(&e, "gate-paid", &engine);
    let ticked = Arc::new(AtomicBool::new(true));
    let limits = Limits::default();
    let gate =
        ModelGate::new(e.state.clone(), identity(&e), pinned, &limits, 1.0, ticked.clone()).unwrap();
    gate.call(ask()).await.unwrap();

    ticked.store(false, SeqCst);
    assert_eq!(refused(&e, &gate, ask(), &engine).await, policy(NOT_TICKED));
    ticked.store(true, SeqCst);
    allow_paid(&e, false);
    assert_eq!(refused(&e, &gate, ask(), &engine).await, policy(PAID_OFF));
}

#[tokio::test]
async fn the_money_limit_of_the_run_is_kept() {
    let (e, engine) = (env(), answers().await);
    let pinned = outside(&e, "gate-money", &engine);
    let ticked = Arc::new(AtomicBool::new(true));
    let limits = Limits::default();
    let gate = ModelGate::new(e.state.clone(), identity(&e), pinned, &limits, 0.0, ticked).unwrap();
    assert_eq!(refused(&e, &gate, ask(), &engine).await.cause, Cause::Limit);
}

#[tokio::test]
async fn the_call_limit_of_the_run_is_kept() {
    let (e, engine) = (env(), answers().await);
    let ticked = Arc::new(AtomicBool::new(true));
    let one = Limits::chosen(None, Some(1), None, None);
    let gate =
        ModelGate::new(e.state.clone(), identity(&e), local(&engine), &one, 1.0, ticked).unwrap();
    gate.call(ask()).await.unwrap();
    assert_eq!(refused(&e, &gate, ask(), &engine).await.cause, Cause::Limit);
}

#[tokio::test]
async fn a_call_that_does_not_fit_in_the_tokens_left_is_refused() {
    let (e, engine) = (env(), answers().await);
    let mut call = ask();
    call.tokens_left = 100;
    let refusal = refused(&e, &gate(&e, local(&engine)), call, &engine).await;
    assert_eq!(refusal, Refusal { cause: Cause::Limit, reason: NO_ROOM.into() });
}

#[tokio::test]
async fn a_good_call_gives_its_usage_and_cost() {
    let (e, engine) = (env(), answers().await);
    let paid = gate(&e, outside(&e, "gate-good", &engine));
    let reply = paid.call(ask()).await.unwrap();
    assert_eq!(reply.text, "hi");
    let usage = reply.usage;
    assert_eq!((usage.input_tokens, usage.output_tokens, usage.estimated), (20, 10, false));
    assert!((paid.cost_usd().unwrap() - 0.00004).abs() < 1e-12, "{:?}", paid.cost_usd());
    assert_eq!(rows(&e, "settled"), 1);

    let free = gate(&e, local(&engine));
    free.call(ask()).await.unwrap();
    assert_eq!(free.cost_usd(), Some(0.0));
}

#[tokio::test]
async fn a_cost_that_was_not_reported_stays_unknown() {
    let mut body = said("hi");
    body.as_object_mut().unwrap().remove("usage");
    let (e, engine) = (env(), engine("200 OK", Some(body)).await);
    let gate = gate(&e, outside(&e, "gate-unknown", &engine));
    let reply = gate.call(ask()).await.unwrap();
    assert!(reply.usage.estimated);
    assert!(reply.usage.input_tokens > 0 && reply.usage.output_tokens > 0);
    assert_eq!(gate.cost_usd(), None);
}

#[tokio::test]
async fn an_engines_error_text_does_not_reach_the_program() {
    let body = json!({ "error": { "message": "words-of-the-engine" } });
    let (e, engine) = (env(), engine("500 Internal Server Error", Some(body)).await);
    let gate = gate(&e, outside(&e, "gate-error", &engine));
    let refusal = gate.call(ask()).await.unwrap_err();
    assert_eq!(refusal, Refusal { cause: Cause::EngineFailed, reason: ENGINE.into() });
    assert_eq!(engine.hits(), 1);
    assert_eq!((rows(&e, "unconfirmed"), gate.cost_usd()), (1, None));
}

#[tokio::test]
async fn a_call_dropped_half_way_stays_counted() {
    let (e, engine) = (env(), engine("200 OK", None).await);
    let gate = gate(&e, outside(&e, "gate-stop", &engine));
    tokio::select! {
        answered = gate.call(ask()) => panic!("answered: {answered:?}"),
        _ = engine.got.notified() => {}
    }
    assert_eq!((rows(&e, "unconfirmed"), gate.cost_usd()), (1, None));
}

#[tokio::test]
async fn only_tool_calls_that_can_be_acted_on_are_passed_on() {
    let call = |id: &str, name: &str| {
        json!({ "id": id, "type": "function", "function": { "name": name, "arguments": "{}" } })
    };
    let body = json!({
        "choices": [{ "message": { "role": "assistant", "content": null,
            "tool_calls": [call("c1", "read"), call("c2", "other")] },
            "finish_reason": "tool_calls" }],
        "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
    });
    let (e, engine) = (env(), engine("200 OK", Some(body)).await);
    let reply = gate(&e, local(&engine)).call(with_tool("reads")).await.unwrap();
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].name, "read");
    assert!(reply.text.contains("1 tool calls could not be read"), "{}", reply.text);
}
