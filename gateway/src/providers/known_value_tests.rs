//! A value the gateway knows is marked in what a model is really sent. Every
//! server here is a stand-in on this computer.
use super::keychain::MemoryFallbackKeychain;
use super::replay::{self, ReplayHistory};
use super::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const MARK: &str = "[REDACTED_SECRET]";

/// A made-up value, known to the gateway and in no form the scanner knows.
fn known() -> String {
    let value = ["zzmade-up-", "value-in-a-request"].concat();
    crate::sandbox::register_secret_value(&value);
    value
}

fn reply(status: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn claude_ok() -> String {
    reply("200 OK", &json!({ "content": [{ "type": "text", "text": "ok" }], "usage": { "input_tokens": 1, "output_tokens": 1 } }).to_string())
}

pub(super) fn chat_ok() -> String {
    reply("200 OK", &json!({ "choices": [{ "message": { "content": "ok" } }] }).to_string())
}

/// The length of the whole request, once its head has arrived.
fn whole_length(got: &[u8]) -> Option<usize> {
    let head = got.windows(4).position(|w| w == b"\r\n\r\n")?;
    let text = String::from_utf8_lossy(&got[..head]).to_ascii_lowercase();
    let body = text.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|n| n.trim().parse::<usize>().ok());
    Some(head + 4 + body.unwrap_or(0))
}

/// Answers chat requests in turn from `answers` and keeps the body of each.
pub(super) async fn stand_in(answers: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let log = seen.clone();
    tokio::spawn(async move {
        let mut answers = answers.into_iter();
        while let Ok((mut s, _)) = model_origin::tests::accept_chat(&listener).await {
            let mut got = Vec::new();
            let mut part = [0u8; 4096];
            while whole_length(&got).map_or(true, |all| got.len() < all) {
                match s.read(&mut part).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got.extend_from_slice(&part[..n]),
                }
            }
            let text = String::from_utf8_lossy(&got);
            log.lock().unwrap().push(text.split_once("\r\n\r\n").map_or("", |(_, body)| body).to_string());
            let _ = s.write_all(answers.next().unwrap_or_default().as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });
    (base, seen)
}

pub(super) fn msg(role: &str, content: &str) -> ChatMessage {
    ChatMessage { role: role.into(), content: content.into() }
}

pub(super) fn request(provider: &str, model: &str, endpoint: Option<String>, messages: Vec<ChatMessage>) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages,
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 8192,
    }
}

pub(super) fn says_the_value(value: &str) -> Vec<ChatMessage> {
    vec![msg("user", &format!("use {value} here"))]
}

async fn send(req: &GenerationRequest, history: &ReplayHistory) -> Result<CompletionOutcome> {
    let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
    vault.set_key(&req.provider, "sk-test-known-value-key-0001".into());
    generate_completion_with_replay(req, &crate::spend::Permit::unmetered_for_test(req), history, &vault, true, 0.0).await
}

/// The `n` bodies the stand-in got, each with the mark and without the value.
pub(super) fn marked_bodies(seen: &Mutex<Vec<String>>, value: &str, n: usize) -> Vec<Value> {
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), n, "requests");
    seen.iter()
        .enumerate()
        .map(|(i, body)| {
            assert!(!body.contains(value), "request {i} holds the value");
            assert!(body.contains(MARK), "request {i} has no mark");
            serde_json::from_str(body).unwrap_or(Value::Null)
        })
        .collect()
}

#[tokio::test]
async fn an_openai_style_and_a_local_request_are_sent_marked() {
    let value = known();
    for provider in ["openai_compat", "ollama"] {
        let (base, seen) = stand_in(vec![chat_ok()]).await;
        let req = request(provider, "m", Some(format!("{base}/v1")), says_the_value(&value));
        assert!(send(&req, &ReplayHistory::default()).await.is_ok(), "{provider}");
        marked_bodies(&seen, &value, 1);
    }
}

#[tokio::test]
async fn a_streamed_local_request_is_sent_marked() {
    let value = known();
    let events = "data: [DONE]\n\n";
    let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}", events.len());
    let (base, seen) = stand_in(vec![answer]).await;
    let req = request("ollama", "m", Some(format!("{base}/v1")), says_the_value(&value));
    let started = start_local_stream(&req, &crate::spend::Permit::unmetered_for_test(&req)).await;
    assert!(matches!(started, LocalStreamStart::Sent { .. }), "not sent");
    marked_bodies(&seen, &value, 1);
}

#[tokio::test]
async fn a_claude_request_is_sent_marked() {
    let value = known();
    let (base, seen) = stand_in(vec![claude_ok()]).await;
    set_test_base_url("claude-known-plain", Some(base));
    let req = request("claude", "claude-known-plain", None, says_the_value(&value));
    assert!(send(&req, &ReplayHistory::default()).await.is_ok());
    marked_bodies(&seen, &value, 1);
}

/// A stored turn of Claude: thinking, then the visible text.
pub(super) fn turn(thinking: &str, text: &str) -> Value {
    json!([
        { "type": "thinking", "thinking": thinking, "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h" },
        { "type": "text", "text": text }
    ])
}

/// The history that stored `turns` for the assistant messages of `req`.
pub(super) fn history_of(req: &GenerationRequest, turns: &[Value]) -> ReplayHistory {
    let system = replay::anthropic_system(&req.explanation_level, &req.messages);
    let target = replay::target_for(req, &system);
    let mut turns = turns.iter();
    let records = req
        .messages
        .iter()
        .map(|m| (m.role == "assistant").then(|| turns.next().map(|t| replay::record(&target, replay::FORMAT_ANTHROPIC, t.clone()))).flatten())
        .collect();
    ReplayHistory { records, history_rewritten: false }
}

#[tokio::test]
async fn claude_is_retried_with_the_value_still_marked() {
    let value = known();
    let refusal = json!({ "error": { "message": "thinking blocks are bound to a different conversation" } }).to_string();
    let (base, seen) = stand_in(vec![reply("400 Bad Request", &refusal), claude_ok()]).await;
    set_test_base_url("claude-known-retry", Some(base));
    let mut messages = vec![msg("user", "q1"), msg("assistant", "one")];
    messages.extend(says_the_value(&value));
    let req = request("claude", "claude-known-retry", None, messages);
    let history = history_of(&req, &[turn("clean", "one")]);
    assert!(send(&req, &history).await.is_ok());
    let bodies = marked_bodies(&seen, &value, 2);
    assert!(bodies[0]["messages"][1]["content"].is_array(), "nothing was replayed");
    assert!(bodies[1]["messages"][1]["content"] == "one", "replayed again");
}

#[tokio::test]
async fn stored_thinking_that_holds_a_known_value_is_not_sent_again() {
    let value = known();
    let (base, seen) = stand_in(vec![claude_ok()]).await;
    set_test_base_url("claude-known-stored", Some(base));
    // Only the thinking of the second turn holds the value, so its visible
    // text is the same as what is stored for it.
    let messages = vec![
        msg("user", "q1"),
        msg("assistant", "one"),
        msg("user", &format!("use {value} here")),
        msg("assistant", "two"),
        msg("user", "q3"),
        msg("assistant", "three"),
        msg("user", "q4"),
    ];
    let req = request("claude", "claude-known-stored", None, messages);
    let history = history_of(&req, &[turn("clean", "one"), turn(&format!("I saw {value}"), "two"), turn("clean", "three")]);
    assert!(send(&req, &history).await.is_ok());
    let bodies = marked_bodies(&seen, &value, 1);
    let sent = &bodies[0]["messages"];
    assert!(sent[1]["content"] == "one", "older thinking was sent");
    assert!(sent[3]["content"] == "two", "thinking with the value was sent");
    assert!(sent[5]["content"].is_array(), "the newest turn is still replayed");
}

#[tokio::test]
async fn a_known_value_does_not_open_the_gate() {
    let value = known();
    let (base, seen) = stand_in(Vec::new()).await;
    let text = format!("{} {value}", crate::egress::WORKSPACE_CANARY_TOKEN);
    let req = request("openai_compat", "m", Some(format!("{base}/v1")), vec![msg("user", &text)]);
    let error = send(&req, &ReplayHistory::default()).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(error.contains("canary"), "the canary was not refused");

    let mut req = request("claude", "claude-known-local", None, says_the_value(&value));
    req.privacy_class = "local_only".into();
    let error = send(&req, &ReplayHistory::default()).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(error.contains("Local Only"), "Local Only did not refuse");
    assert!(seen.lock().unwrap().is_empty(), "something was sent");
}

#[test]
fn the_input_limit_counts_the_text_that_is_sent() {
    let long = ["zzmade-up-", &"q".repeat(400)].concat();
    crate::sandbox::register_secret_value(&long);
    let bound = |text: &str| input_token_bound(&request("openai_compat", "m", None, vec![msg("user", text)]), &ReplayHistory::default());
    assert_eq!(bound(&format!("use {long} here")), bound(&format!("use {MARK} here")));
}
