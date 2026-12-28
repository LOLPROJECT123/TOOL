//! A reply says when what the model was sent had been shortened for its small
//! window. Loopback stand-ins only.

use super::bot_turn_tests::{call, env, Env};
use super::*;
use crate::runtime::small_window::{truncate_for_small_window, SmallWindowProfile};
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

/// The `messages` of each chat request the stand-in engine received.
type Sent = Arc<Mutex<Vec<Value>>>;

/// A stand-in engine that answers every chat request with "ok".
async fn engine() -> (String, Sent) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let sent = Sent::default();
    let heard = sent.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
            let heard = heard.clone();
            tokio::spawn(async move {
                let mut got = Vec::new();
                let body = loop {
                    let mut buf = [0u8; 8192];
                    let Ok(n @ 1..) = sock.read(&mut buf).await else { return };
                    got.extend_from_slice(&buf[..n]);
                    let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
                    let length = head.lines().find_map(|l| l.strip_prefix("content-length:"));
                    let length: usize = length.and_then(|l| l.trim().parse().ok()).unwrap_or(0);
                    if got.len() >= end + 4 + length {
                        break serde_json::from_slice::<Value>(&got[end + 4..]).unwrap_or(Value::Null);
                    }
                };
                if body["messages"].is_array() {
                    heard.lock().unwrap().push(body["messages"].clone());
                }
                let (kind, answer) = if body["stream"] == true {
                    let piece = r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#;
                    ("text/event-stream", format!("data: {piece}\n\ndata: [DONE]\n\n"))
                } else {
                    ("application/json", r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#.into())
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    (base, sent)
}

/// Over the budget of the window a local engine is taken to have.
fn long(word: &str) -> String {
    (0..400).map(|i| format!("{word} line {i:04} {}", "x".repeat(40))).collect::<Vec<_>>().join("\n")
}

async fn chat(e: &Env, earlier: &[(&str, &str, &str)]) -> String {
    let body = json!({ "title": "t", "provider": "ollama", "model_id": "llama3", "privacy_class": "local_only" });
    let (_, session) = call(&e.app, "POST", "/api/sessions", Some(body)).await;
    let sid = session["id"].as_str().unwrap().to_string();
    for (actor, kind, text) in earlier {
        let payload = json!({ "text": text, "tool": "bash" });
        e.state.db.append_event(&sid, actor, "x", kind, payload, false).unwrap();
    }
    sid
}

/// Sends `text`, and gives the reply event as the answer carried it.
async fn say(e: &Env, sid: &str, base: &str, text: &str, streamed: bool) -> Value {
    let body = json!({ "text": text, "provider": "ollama", "model_id": "llama3", "endpoint": base, "privacy_class": "local_only" });
    if !streamed {
        let (status, answer) = call(&e.app, "POST", &format!("/api/sessions/{sid}/messages"), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        return answer["assistant_event"].clone();
    }
    let request = Request::post(format!("/api/sessions/{sid}/messages/stream"))
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = e.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let done = text.split("\n\n").find(|frame| frame.lines().any(|l| l == "event: done"));
    let data = done.and_then(|frame| frame.lines().find_map(|l| l.strip_prefix("data: ")));
    serde_json::from_str::<Value>(data.unwrap_or_else(|| panic!("no done: {text}"))).unwrap()["assistant_event"].clone()
}

/// The reply as the chat holds it.
fn saved(e: &Env, sid: &str) -> Value {
    let events = e.state.db.list_events_since(sid, 0).unwrap();
    events.into_iter().rev().find(|ev| ev.actor_kind == "assistant").unwrap().payload
}

#[tokio::test]
async fn a_reply_says_what_was_shortened_and_the_model_is_sent_the_same() {
    let cut = SmallWindowProfile::for_context_limit(16384);
    let shortened = |text: &str| truncate_for_small_window(text, &cut.truncation).content;
    // More lines than the window takes, and small enough to stay in the chat
    // as it is (a large tool result is stored beside it instead).
    let output = (0..200).map(|i| format!("output {i}")).collect::<Vec<_>>().join("\n");
    let question = long("question");
    for streamed in [false, true] {
        let (base, sent) = engine().await;
        let e = env();
        let earlier =
            [("user", "message", &*question), ("assistant", "message", "Sure."), ("tool", "tool_output", &*output)];
        let sid = chat(&e, &earlier).await;
        let reply = say(&e, &sid, &base, "hello", streamed).await;

        let expected = json!({ "messages": 2, "current_message_long": false });
        assert_eq!(reply["payload"]["shortened"], expected, "streamed: {streamed}");
        assert_eq!(saved(&e, &sid)["shortened"], expected);
        // Byte for byte what the profile has always sent.
        let requests = sent.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        let messages = requests[0].as_array().unwrap();
        // The system message begins with the words of the explanation level.
        assert_eq!(messages[0]["role"], "system");
        assert!(
            messages[0]["content"].as_str().unwrap().ends_with(&format!("\n\n{}", cut.preamble)),
            "{}",
            messages[0]
        );
        assert_eq!(
            json!(messages[1..]),
            json!([
                { "role": "user", "content": shortened(&question) },
                { "role": "assistant", "content": "Sure." },
                { "role": "user", "content": shortened(&format!("[Tool output: bash]\n{output}")) },
                { "role": "user", "content": "hello" },
            ]),
        );
    }
}

#[tokio::test]
async fn a_long_current_message_is_said_to_have_been_sent_whole() {
    let question = long("question");
    for streamed in [false, true] {
        let (base, sent) = engine().await;
        let e = env();
        let sid = chat(&e, &[]).await;
        let reply = say(&e, &sid, &base, &question, streamed).await;

        let expected = json!({ "messages": 0, "current_message_long": true });
        assert_eq!(reply["payload"]["shortened"], expected, "streamed: {streamed}");
        assert_eq!(saved(&e, &sid)["shortened"], expected);
        assert_eq!(sent.lock().unwrap()[0][1]["content"], json!(question));
    }
}

/// A reply that stopped arriving is kept as far as it got, and says the same.
#[tokio::test]
async fn a_reply_kept_after_a_time_limit_says_it_too() {
    use crate::providers::net::{SHORT_WAITS, TEST_WAITS};
    TEST_WAITS.set(Some(SHORT_WAITS));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
            let _ = sock.read(&mut [0u8; 65536]).await;
            let piece = "data: {\"choices\":[{\"delta\":{\"content\":\"Part\"}}]}\n\n";
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(format!("{head}{piece}").as_bytes()).await;
            // Nothing more arrives.
            held.push(sock);
        }
    });
    let e = env();
    let sid = chat(&e, &[]).await;
    let body = json!({ "text": long("question"), "provider": "ollama", "model_id": "llama3", "endpoint": base, "privacy_class": "local_only" });
    let request = Request::post(format!("/api/sessions/{sid}/messages/stream"))
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = e.app.clone().oneshot(request).await.unwrap();
    axum::body::to_bytes(response.into_body(), 1 << 22).await.unwrap();

    let kept = saved(&e, &sid);
    assert_eq!(kept["stopped_early"], true, "{kept}");
    assert_eq!(kept["shortened"], json!({ "messages": 0, "current_message_long": true }));
}

#[tokio::test]
async fn a_reply_to_a_request_sent_as_it_is_says_nothing() {
    for streamed in [false, true] {
        let (base, _) = engine().await;
        let e = env();
        let sid = chat(&e, &[("user", "message", "Earlier."), ("assistant", "message", "Sure.")]).await;
        let reply = say(&e, &sid, &base, "hello", streamed).await;
        assert_eq!(reply["payload"]["text"], "ok");
        assert!(reply["payload"].get("shortened").is_none(), "{reply}");
        assert!(saved(&e, &sid).get("shortened").is_none());
    }
}
