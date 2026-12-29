use super::*;
use crate::providers::tool_calls::ToolDef;
use crate::providers::{local_openai_messages, openai_messages, ChatMessage};
use std::collections::BTreeMap;

fn request(messages: &[(&str, &str)]) -> GenerationRequest {
    GenerationRequest {
        provider: "openai".into(),
        model_id: "m".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Simple".into(),
        messages: messages
            .iter()
            .map(|(r, c)| ChatMessage {
                role: (*r).into(),
                content: (*c).into(),
            })
            .collect(),
        temperature: 0.2,
        max_tokens: 1024,
        context_limit: 8192,
    }
}

fn tools() -> ToolContext {
    let tool = |name: &str| ToolDef {
        name: name.into(),
        description: "d".into(),
        parameters: json!({ "type": "object" }),
    };
    ToolContext {
        tools: vec![tool("read"), tool("list")],
        ..ToolContext::default()
    }
}

fn call(id: &str, name: &str, arguments: &str) -> Value {
    json!({ "id": id, "type": "function", "function": { "name": name, "arguments": arguments } })
}

fn reply(finish: &str, content: Value, calls: Vec<Value>) -> Value {
    json!({ "choices": [ { "finish_reason": finish,
        "message": { "role": "assistant", "content": content, "tool_calls": calls } } ] })
}

#[test]
fn without_a_context_the_messages_and_body_are_byte_for_byte_the_same() {
    let req = request(&[
        ("system", "a"),
        ("system", "b"),
        ("user", "q"),
        ("assistant", ""),
        ("system", "c"),
    ]);
    let none = ToolContext::default();
    let text = |v: &Vec<Value>| serde_json::to_string(v).unwrap();
    assert_eq!(
        text(&openai_tool_messages(&req, &none).unwrap()),
        text(&openai_messages(&req))
    );
    assert_eq!(
        text(&local_openai_tool_messages(&req, &none).unwrap()),
        text(&local_openai_messages(&req))
    );
    let mut body = json!({ "model": "m" });
    add_tool_fields(&mut body, &none);
    assert_eq!(body, json!({ "model": "m" }));
}

#[test]
fn tools_are_written_and_auto_writes_no_choice() {
    let body = |choice: Option<ToolChoice>| {
        let mut body = json!({});
        add_tool_fields(&mut body, &ToolContext { choice, ..tools() });
        body
    };
    let written = body(None);
    assert_eq!(
        written["tools"][0],
        json!({ "type": "function", "function": { "name": "read", "description": "d", "parameters": { "type": "object" } } })
    );
    assert_eq!(written["tools"][1]["function"]["name"], "list");
    for quiet in [None, Some(ToolChoice::Auto)] {
        assert!(body(quiet).get("tool_choice").is_none());
    }
    assert_eq!(body(Some(ToolChoice::None))["tool_choice"], "none");
    assert_eq!(body(Some(ToolChoice::Required))["tool_choice"], "required");
    assert_eq!(
        body(Some(ToolChoice::Named("list".into())))["tool_choice"],
        json!({ "type": "function", "function": { "name": "list" } })
    );
}

#[test]
fn calls_and_results_go_on_their_own_messages_in_both_forms() {
    let req = request(&[
        ("system", "a"),
        ("system", "b"),
        ("user", "q"),
        ("assistant", ""),
        ("tool", "r"),
    ]);
    let asked = ToolCall {
        id: "c1".into(),
        name: "read".into(),
        arguments: "{}".into(),
        state: CallState::Good,
    };
    let ctx = ToolContext {
        extras: BTreeMap::from([
            (3, Extra::Calls(vec![asked])),
            (
                4,
                Extra::ResultFor {
                    call_id: "c1".into(),
                },
            ),
        ]),
        ..tools()
    };
    let assistant =
        json!({ "role": "assistant", "content": null, "tool_calls": [call("c1", "read", "{}")] });
    let result = json!({ "role": "tool", "content": "r", "tool_call_id": "c1" });
    let hosted = openai_tool_messages(&req, &ctx).unwrap();
    assert_eq!(
        (hosted.len(), &hosted[4], &hosted[5]),
        (6, &assistant, &result)
    );
    let local = local_openai_tool_messages(&req, &ctx).unwrap();
    assert_eq!(
        (local.len(), &local[2], &local[3]),
        (4, &assistant, &result)
    );
    // Text beside the calls stays.
    let said = request(&[
        ("system", "a"),
        ("system", "b"),
        ("user", "q"),
        ("assistant", "looking"),
        ("tool", "r"),
    ]);
    assert_eq!(
        openai_tool_messages(&said, &ctx).unwrap()[4]["content"],
        "looking"
    );
}

#[test]
fn a_call_after_a_later_system_message_keeps_its_place() {
    let req = request(&[
        ("system", "a"),
        ("user", "q"),
        ("system", "later"),
        ("assistant", ""),
        ("tool", "r"),
    ]);
    let asked = ToolCall {
        id: "c1".into(),
        name: "read".into(),
        arguments: "{}".into(),
        state: CallState::Good,
    };
    let extras = BTreeMap::from([
        (3, Extra::Calls(vec![asked])),
        (
            4,
            Extra::ResultFor {
                call_id: "c1".into(),
            },
        ),
    ]);
    let ctx = ToolContext { extras, ..tools() };
    let local = local_openai_tool_messages(&req, &ctx).unwrap();
    assert_eq!(local[2]["content"], "later");
    assert_eq!(
        (&local[3]["tool_calls"][0]["id"], &local[4]["tool_call_id"]),
        (&json!("c1"), &json!("c1"))
    );
}

#[test]
fn tool_data_without_a_message_is_an_error() {
    let req = request(&[("system", "a"), ("user", "q")]);
    let at = |i: usize| ToolContext {
        extras: BTreeMap::from([(
            i,
            Extra::ResultFor {
                call_id: "c1".into(),
            },
        )]),
        ..tools()
    };
    assert!(openai_tool_messages(&req, &at(2)).is_err());
    assert!(local_openai_tool_messages(&req, &at(2)).is_err());
    // Joined into the instruction for a local engine.
    assert!(local_openai_tool_messages(&req, &at(0)).is_err());
}

#[test]
fn a_repeated_key_is_not_good() {
    let calls = vec![
        call("a", "read", r#"{"p":1,"p":2}"#),
        call("b", "read", r#"{"p":1,"\u0070":2}"#),
        call("c", "read", r#"{"o":{"p":1,"p":2}}"#),
        call("d", "read", r#"{"p":{"p":1},"q":[{"p":2},{"p":"p"}]}"#),
    ];
    let got = read_reply(&reply("tool_calls", Value::Null, calls), &tools()).unwrap();
    let states: Vec<CallState> = got.calls.iter().map(|c| c.state).collect();
    use CallState::{Good, RepeatedKey};
    assert_eq!(states, [RepeatedKey, RepeatedKey, RepeatedKey, Good]);
}

#[test]
fn calls_keep_their_order_and_arguments_are_text() {
    let object = json!({ "id": "b", "function": { "name": "list", "arguments": { "n": 1 } } });
    let calls = vec![call("a", "read", r#"{"p": 1}"#), object];
    let got = read_reply(&reply("tool_calls", json!("ok"), calls), &tools()).unwrap();
    assert_eq!(
        (got.text.as_deref(), got.finish),
        (Some("ok"), Finish::ToolCalls)
    );
    let seen: Vec<(&str, &str, &str, CallState)> = got
        .calls
        .iter()
        .map(|c| {
            (
                c.id.as_str(),
                c.name.as_str(),
                c.arguments.as_str(),
                c.state,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("a", "read", r#"{"p": 1}"#, CallState::Good),
            ("b", "list", r#"{"n":1}"#, CallState::Good)
        ]
    );
}

#[test]
fn a_missing_or_repeated_id_is_replaced() {
    let mut ctx = tools();
    let earlier = ToolCall {
        id: "old".into(),
        name: "read".into(),
        arguments: "{}".into(),
        state: CallState::Good,
    };
    ctx.extras.insert(0, Extra::Calls(vec![earlier]));
    let calls = vec![
        call("", "read", "{}"),
        call("x", "read", "{}"),
        call("x", "read", "{}"),
        call("old", "read", "{}"),
    ];
    let got = read_reply(&reply("tool_calls", Value::Null, calls), &ctx).unwrap();
    let ids: Vec<&str> = got.calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids[1], "x");
    for made in [ids[0], ids[2], ids[3]] {
        assert!(made.starts_with("call_") && made.len() == 37, "{made}");
    }
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 4);
    // What TOOL makes passes its own egress walk when it is sent back.
    let back = ToolContext {
        extras: BTreeMap::from([(0, Extra::Calls(got.calls.clone()))]),
        ..tools()
    };
    assert!(back.redacted_with(&[]).is_ok());
}

#[test]
fn the_finish_follows_the_calls() {
    let finish = |said: &str, calls: Vec<Value>| {
        read_reply(&reply(said, json!("t"), calls), &tools())
            .unwrap()
            .finish
    };
    assert_eq!(
        finish("stop", vec![call("a", "read", "{}")]),
        Finish::ToolCalls
    );
    assert_eq!(finish("tool_calls", vec![]), Finish::Stop);
    assert_eq!(finish("stop", vec![]), Finish::Stop);
}

#[test]
fn a_cut_off_reply_says_so_and_nothing_is_completed() {
    let calls = vec![
        call("a", "read", "{}"),
        call("b", "read", r#"{"path": "/tm"#),
    ];
    let got = read_reply(&reply("length", Value::Null, calls), &tools()).unwrap();
    assert_eq!(
        (got.finish, got.stop, got.text),
        (Finish::Length, Stop::CutOff, None)
    );
    assert_eq!(got.calls[0].state, CallState::Good);
    assert_eq!(
        (got.calls[1].state, got.calls[1].arguments.as_str()),
        (CallState::NotJson, r#"{"path": "/tm"#)
    );
}

#[test]
fn calls_that_cannot_be_acted_on_are_marked() {
    let states = |ctx: &ToolContext| {
        let calls = vec![
            call("a", "erase", "{}"),
            call("b", "read", "[1]"),
            call("c", "read", ""),
            call("d", "read", "{}"),
        ];
        let got = read_reply(&reply("tool_calls", Value::Null, calls), ctx).unwrap();
        got.calls.iter().map(|c| c.state).collect::<Vec<_>>()
    };
    use CallState::{Good, NotAnObject, NotAskedFor, NotJson, UnknownName};
    assert_eq!(states(&tools()), [UnknownName, NotAnObject, NotJson, Good]);
    assert_eq!(
        states(&ToolContext {
            choice: Some(ToolChoice::None),
            ..tools()
        }),
        [NotAskedFor; 4]
    );
}

#[test]
fn a_refusal_drops_text_and_calls() {
    let mut refused = reply("stop", json!("part"), vec![call("a", "read", "{}")]);
    refused["choices"][0]["message"]["refusal"] = json!("no");
    for declined in [
        refused,
        reply(
            "content_filter",
            json!("part"),
            vec![call("a", "read", "{}")],
        ),
    ] {
        let got = read_reply(&declined, &tools()).unwrap();
        assert!(matches!(got.stop, Stop::Declined { .. }), "{got:?}");
        assert!(got.text.is_none() && got.calls.is_empty(), "{got:?}");
    }
}

#[test]
fn only_tool_calls_count_and_only_when_tools_were_offered() {
    let old = json!({ "choices": [ { "message": { "content": "x", "function_call": { "name": "read" } } } ] });
    assert!(read_reply(&old, &tools()).unwrap().calls.is_empty());
    let with_calls = reply("tool_calls", json!("x"), vec![call("a", "read", "{}")]);
    let got = read_reply(&with_calls, &ToolContext::default()).unwrap();
    assert!(
        got.calls.is_empty() && got.finish == Finish::Stop,
        "{got:?}"
    );
}

#[test]
fn more_than_the_most_calls_is_an_error() {
    let many = |n: usize| {
        let calls = (0..n)
            .map(|i| call(&format!("i{i}"), "read", "{}"))
            .collect();
        read_reply(&reply("tool_calls", Value::Null, calls), &tools())
    };
    assert_eq!(many(MAX_REPLY_CALLS).unwrap().calls.len(), 64);
    assert_eq!(
        many(MAX_REPLY_CALLS + 1).unwrap_err(),
        "The model returned more tool calls than TOOL passes on."
    );
}
