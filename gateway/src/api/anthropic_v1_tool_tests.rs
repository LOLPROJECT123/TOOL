//! Tools on `/v1/messages` through the real router. Stand-in servers only.

use super::tests::{ask, count, env, price, turns, untouched, Bodies, Env};
use axum::http::StatusCode;
use serde_json::{json, Value};

/// An OpenAI-style stand-in for OpenRouter. It answers `first`, and "It is
/// sunny." to a request that holds a result. `model` is used by one test only.
async fn stand_in(e: &Env, model: &str, first: Value) -> Bodies {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies: Bodies = Default::default();
    let kept = bodies.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let (kept, first) = (kept.clone(), first.clone());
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
                let answered = body["messages"].as_array().is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
                kept.lock().unwrap().push(body);
                let (message, finish) = if answered {
                    (json!({ "role": "assistant", "content": "It is sunny." }), "stop")
                } else {
                    (first, "tool_calls")
                };
                let answer = json!({
                    "choices": [ { "message": message, "finish_reason": finish } ],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                })
                .to_string();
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

/// What a model says to call `get_weather`, once for each of `arguments`.
fn calling(text: Value, arguments: &[&str]) -> Value {
    let calls: Vec<Value> = arguments
        .iter()
        .enumerate()
        .map(|(i, arguments)| {
            json!({ "id": format!("call_{}", i + 1), "type": "function",
                    "function": { "name": "get_weather", "arguments": arguments } })
        })
        .collect();
    json!({ "role": "assistant", "content": text, "tool_calls": calls })
}

fn schema() -> Value {
    json!({ "type": "object", "properties": { "city": { "type": "string" } } })
}

fn tool() -> Value {
    json!({ "name": "get_weather", "description": "The weather of a city.", "input_schema": schema() })
}

/// A request with the weather tool, with `extra` fields on top.
fn request(model: &str, extra: Value) -> Value {
    let mut body = json!({ "model": model, "provider": "openrouter", "max_tokens": 50, "tools": [tool()],
                           "messages": [ { "role": "user", "content": "weather?" } ] });
    for (name, value) in extra.as_object().unwrap() {
        body[name] = value.clone();
    }
    body
}

fn used(id: &str, city: &str) -> Value {
    json!({ "type": "tool_use", "id": id, "name": "get_weather", "input": { "city": city } })
}

fn result(id: &str) -> Value {
    json!({ "type": "tool_result", "tool_use_id": id, "content": "rain" })
}

/// A history in which `calls` were made and `answer` came back.
fn history(calls: Vec<Value>, answer: Value) -> Value {
    json!([
        { "role": "user", "content": "weather?" },
        { "role": "assistant", "content": calls },
        { "role": "user", "content": answer }
    ])
}

#[tokio::test]
async fn a_whole_turn_with_two_calls_and_their_results() {
    let e = env();
    let model = "v1msg-tool-turn";
    let first = calling(json!("Checking."), &[r#"{"city":"Oslo"}"#, r#"{"city":"Rome"}"#]);
    let to = stand_in(&e, model, first).await;
    let mut definition = tool();
    definition["type"] = json!("custom");
    definition["cache_control"] = json!({ "type": "ephemeral" });

    let (st, reply) = ask(&e, &request(model, json!({ "tools": [definition] }))).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    let blocks = json!([ { "type": "text", "text": "Checking." }, used("call_1", "Oslo"), used("call_2", "Rome") ]);
    assert_eq!(reply["content"], blocks);
    assert_eq!(reply["stop_reason"], "tool_use");
    assert_eq!(reply["harness_telemetry"]["ignored_fields"], json!(["tools.cache_control"]));
    let sent = to.lock().unwrap()[0].clone();
    assert_eq!(
        sent["tools"],
        json!([ { "type": "function", "function": {
            "name": "get_weather", "description": "The weather of a city.", "parameters": schema() } } ])
    );
    assert!(sent.get("tool_choice").is_none(), "{sent}");

    let messages = json!([
        { "role": "user", "content": "weather?" },
        { "role": "assistant", "content": reply["content"] },
        { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "call_2", "content": [ { "type": "text", "text": "rain" } ] },
            { "type": "tool_result", "tool_use_id": "call_1", "content": "no data", "is_error": true },
            { "type": "text", "text": "and?" }
        ] }
    ]);
    let (st, reply) = ask(&e, &request(model, json!({ "messages": messages }))).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert_eq!(reply["content"], json!([ { "type": "text", "text": "It is sunny." } ]));
    assert_eq!(reply["stop_reason"], "end_turn");
    let sent = to.lock().unwrap()[1].clone();
    let call = |id: &str, arguments: &str| {
        json!({ "id": id, "type": "function", "function": { "name": "get_weather", "arguments": arguments } })
    };
    assert_eq!(
        json!(sent["messages"].as_array().unwrap()[1..]),
        json!([
            { "role": "user", "content": "weather?" },
            { "role": "assistant", "content": "Checking.",
              "tool_calls": [ call("call_1", r#"{"city":"Oslo"}"#), call("call_2", r#"{"city":"Rome"}"#) ] },
            { "role": "tool", "content": "rain", "tool_call_id": "call_2" },
            { "role": "tool", "content": "The tool reported an error: no data", "tool_call_id": "call_1" },
            { "role": "user", "content": "and?" }
        ])
    );
    assert_eq!(count(&e, "usage_ledger"), 2);
    assert_eq!(count(&e, "spend_ledger"), 2);
    assert_eq!(turns(&e), 2);
}

#[tokio::test]
async fn a_reply_that_only_calls_has_no_text_block_and_the_choice_is_carried() {
    let e = env();
    let model = "v1msg-tool-choice";
    let to = stand_in(&e, model, calling(Value::Null, &[r#"{"city":"Oslo"}"#])).await;
    for (choice, sent_as) in [
        (json!({ "type": "any" }), json!("required")),
        (
            json!({ "type": "tool", "name": "get_weather", "disable_parallel_tool_use": false }),
            json!({ "type": "function", "function": { "name": "get_weather" } }),
        ),
    ] {
        let (st, reply) = ask(&e, &request(model, json!({ "tool_choice": choice }))).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert_eq!(reply["content"], json!([used("call_1", "Oslo")]));
        assert_eq!(to.lock().unwrap().last().unwrap()["tool_choice"], sent_as);
    }
}

#[tokio::test]
async fn a_call_that_cannot_be_handed_on_is_an_error_and_still_counted() {
    for (model, arguments, extra) in [
        ("v1msg-tool-list", "[\"v1msgsecretarg\"]", json!({})),
        ("v1msg-tool-broken", "{\"v1msgsecretarg", json!({})),
        ("v1msg-tool-twice", r#"{"city":"v1msgsecretarg","city":"b"}"#, json!({})),
        // The caller asked for no call.
        ("v1msg-tool-unasked", r#"{"city":"v1msgsecretarg"}"#, json!({ "tool_choice": { "type": "none" } })),
    ] {
        let e = env();
        let _to = stand_in(&e, model, calling(json!("Checking."), &[arguments])).await;
        let (st, reply) = ask(&e, &request(model, extra)).await;
        assert_eq!(st, StatusCode::BAD_GATEWAY, "{model}: {reply}");
        assert_eq!(reply["error"]["code"], "tool_call_unreadable", "{model}: {reply}");
        assert!(!reply.to_string().contains("v1msgsecretarg"), "{model}: {reply}");
        assert_eq!(count(&e, "usage_ledger"), 1, "{model}");
        assert_eq!(count(&e, "spend_ledger"), 1, "{model}");
    }
}

#[tokio::test]
async fn tool_requests_tool_cannot_honour_are_refused_before_anything_happens() {
    let e = env();
    let model = "v1msg-tool-refused";
    let to = stand_in(&e, model, calling(Value::Null, &["{}"])).await;
    let with_tool = |key: &str, value: Value| {
        let mut tool = tool();
        tool[key] = value;
        json!({ "tools": [tool] })
    };
    let one = || vec![used("v1msgid", "Oslo")];
    let said = |answer: Value| json!({ "messages": history(one(), answer) });
    let wrong = [
        (with_tool("defer_loading", json!(true)), "`tools.defer_loading`"),
        (with_tool("allowed_callers", json!(["code_execution_20260120"])), "`tools.allowed_callers`"),
        (with_tool("input_schema", Value::Null), "`input_schema`"),
        (with_tool("strict", json!(true)), "`strict`"),
        (json!({ "tool_choice": { "type": "v1msgid" } }), "`tool_choice.type`"),
        (
            json!({ "tool_choice": { "type": "auto", "disable_parallel_tool_use": true } }),
            "`tool_choice.disable_parallel_tool_use`",
        ),
        (said(json!("never mind")), "`tool_use`"),
        (said(json!([result("other")])), "`tool_result`"),
        (said(json!([result("v1msgid"), result("v1msgid")])), "`tool_result`"),
        (said(json!([ { "type": "text", "text": "here" }, result("v1msgid") ])), "`tool_use`"),
        (json!({ "messages": history(vec![used("v1msgid", "a"), used("v1msgid", "b")], json!([result("v1msgid")])) }), "`id`"),
        (
            said(json!([ { "type": "tool_result", "tool_use_id": "v1msgid", "status": "pending" } ])),
            "`messages.content.tool_result.status`",
        ),
        (
            said(json!([ { "type": "tool_result", "tool_use_id": "v1msgid", "content": [ { "type": "image" } ] } ])),
            "`messages.content.tool_result.image`",
        ),
        (
            json!({ "messages": [ { "role": "user", "content": "hi", "tool_calls": [1] } ] }),
            "`messages.tool_calls`",
        ),
        // The chat route would take this one on an `assistant` message.
        (
            json!({ "messages": [
                { "role": "user", "content": "weather?" },
                { "role": "assistant", "content": "Checking.", "tool_calls": [
                    { "id": "v1msgid", "type": "function", "function": { "name": "get_weather", "arguments": "{}" } } ] },
                { "role": "user", "content": "go on" }
            ] }),
            "`messages.tool_calls`",
        ),
        // The chat route's own rules, answered here.
        (json!({ "tools": [], "messages": history(one(), json!([result("v1msgid")])) }), "`tools`"),
        (json!({ "provider": "claude" }), "cannot pass tools to Claude"),
        (json!({ "provider": "ollama", "tool_choice": { "type": "any" } }), "`tool_choice`"),
    ];
    for (extra, named) in wrong {
        let (st, reply) = ask(&e, &request(model, extra)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{named}: {reply}");
        assert_eq!(reply["type"], "error", "{named}: {reply}");
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(named), "{named}: {message}");
        assert!(!message.contains("v1msgid"), "{named}: {message}");
        untouched(&e, &to, named);
    }
}

#[tokio::test]
async fn a_chat_refusal_counts_messages_as_the_caller_does() {
    let e = env();
    let model = "v1msg-tool-places";
    let to = stand_in(&e, model, calling(Value::Null, &["{}"])).await;
    let mut call = used("a", "Oslo");
    call["name"] = json!("not a name");
    let body = request(model, json!({ "system": "Be brief.", "messages": history(vec![call], json!([result("a")])) }));
    let (st, reply) = ask(&e, &body).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{reply}");
    let message = reply["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("call 1 of message 2 "), "{message}");
    untouched(&e, &to, "a name providers do not take");
}

#[tokio::test]
async fn a_hidden_value_in_a_schema_is_refused_and_nothing_is_sent() {
    let e = env();
    let model = "v1msg-tool-hidden";
    let to = stand_in(&e, model, calling(Value::Null, &["{}"])).await;
    // Made here, so that no file holds something shaped like a token.
    let token = format!("ghp_{}", "A1b2".repeat(9));
    let mut tool = tool();
    tool["input_schema"]["description"] = json!(token);
    let (st, reply) = ask(&e, &request(model, json!({ "tools": [tool] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{reply}");
    assert!(reply["error"]["message"].as_str().unwrap_or_default().contains("its `input_schema`"), "{reply}");
    assert!(!reply.to_string().contains(&token), "{reply}");
    assert!(to.lock().unwrap().is_empty(), "something was sent");
    assert_eq!(count(&e, "spend_ledger"), 0);
    assert_eq!(count(&e, "usage_ledger"), 0);
}
