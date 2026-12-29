//! Tool calls through the real call path (#118). Every server here is a
//! stand-in on a port of its own, and every key is made up.
use super::keychain::MemoryFallbackKeychain;
use super::known_value_tests::{msg, request, stand_in, MARK};
use super::tool_calls::{CallState, Extra, Finish, ToolCall, ToolContext, ToolDef};
use super::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

fn vault() -> SecretVault {
    let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
    for provider in ["openai", "openrouter", "deepseek"] {
        vault.set_key(provider, "sk-test-tool-dispatch-key-0001".into());
    }
    vault
}

fn answer(status: &str, body: Value) -> String {
    let body = body.to_string();
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn calls_reply() -> String {
    let call = json!({ "id": "c9", "type": "function", "function": { "name": "read", "arguments": "{\"path\":\"a\"}" } });
    answer(
        "200 OK",
        json!({ "choices": [{ "finish_reason": "tool_calls", "message": { "content": null, "tool_calls": [call] } }] }),
    )
}

fn tools() -> ToolContext {
    ToolContext {
        tools: vec![ToolDef {
            name: "read".into(),
            description: "Reads a file.".into(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        }],
        ..ToolContext::default()
    }
}

/// A question, the call made for it and its result.
fn round(
    provider: &str,
    model: &str,
    endpoint: Option<String>,
) -> (GenerationRequest, ToolContext) {
    let messages = vec![msg("user", "q"), msg("assistant", ""), msg("tool", "r")];
    let asked = ToolCall {
        id: "c1".into(),
        name: "read".into(),
        arguments: "{}".into(),
        state: CallState::Good,
    };
    let extras = BTreeMap::from([
        (1, Extra::Calls(vec![asked])),
        (
            2,
            Extra::ResultFor {
                call_id: "c1".into(),
            },
        ),
    ]);
    (
        request(provider, model, endpoint, messages),
        ToolContext { extras, ..tools() },
    )
}

async fn send(req: &GenerationRequest, context: &ToolContext) -> Result<tool_calls::ToolOutcome> {
    let permit = crate::spend::Permit::unmetered_for_test(req);
    generate_completion_with_tools(req, context, &permit, &vault(), true, 0.0).await
}

fn body(seen: &std::sync::Mutex<Vec<String>>) -> Value {
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "requests");
    serde_json::from_str(&seen[0]).unwrap()
}

#[tokio::test]
async fn hosted_and_local_requests_carry_the_tools_and_the_reply_its_calls() {
    for provider in ["openai", "ollama"] {
        let (base, seen) = stand_in(vec![calls_reply()]).await;
        let model = format!("gpt-tools-round-{provider}");
        let endpoint = (provider == "ollama").then(|| format!("{base}/v1"));
        set_test_base_url(&model, Some(base));
        let (req, context) = round(provider, &model, endpoint);
        let got = send(&req, &context).await.unwrap();
        assert_eq!(
            (got.finish, got.calls.len(), got.calls[0].state),
            (Finish::ToolCalls, 1, CallState::Good),
            "{provider}"
        );
        assert_eq!(got.calls[0].arguments, r#"{"path":"a"}"#);
        // The reply reports no usage, so these are TOOL's own counts: 3 for
        // the messages, 42 for the definitions and 3 for the earlier call;
        // then 1 for the empty text and 6 for the call made now.
        let metrics = &got.outcome.response.metrics;
        assert_eq!(
            (metrics.input_tokens, metrics.output_tokens),
            (48, 7),
            "{provider}"
        );
        let sent = body(&seen);
        assert_eq!(sent["tools"][0]["function"]["name"], "read", "{provider}");
        assert!(sent.get("tool_choice").is_none());
        assert_eq!(
            sent["messages"][2]["tool_calls"][0]["id"], "c1",
            "{provider}"
        );
        assert_eq!(sent["messages"][3]["tool_call_id"], "c1", "{provider}");
    }
}

/// The same question and the same reply, which reports no usage.
#[tokio::test]
async fn the_counts_hold_the_tool_part_only_when_tools_are_sent() {
    for (context, counts) in [(ToolContext::default(), (1, 1)), (tools(), (43, 7))] {
        let (base, _seen) = stand_in(vec![calls_reply()]).await;
        let req = request(
            "ollama",
            "m",
            Some(format!("{base}/v1")),
            vec![msg("user", "q")],
        );
        let metrics = send(&req, &context).await.unwrap().outcome.response.metrics;
        assert_eq!((metrics.input_tokens, metrics.output_tokens), counts);
    }
}

/// A provider listed as taking tools whose call path drops them fails here.
#[tokio::test]
async fn every_provider_listed_for_tools_is_sent_them() {
    for (provider, _, takes_tools) in tool_calls::PROVIDERS {
        if !takes_tools {
            continue;
        }
        let (base, seen) = stand_in(vec![calls_reply()]).await;
        let model = format!("gpt-tools-walk-{provider}");
        let endpoint = is_local_engine(provider).then(|| format!("{base}/v1"));
        set_test_base_url(&model, Some(base));
        let req = request(provider, &model, endpoint, vec![msg("user", "q")]);
        let got = send(&req, &tools()).await.unwrap();
        assert_eq!(got.calls.len(), 1, "{provider}");
        assert_eq!(
            body(&seen)["tools"][0]["function"]["name"],
            "read",
            "{provider}"
        );
    }
}

#[tokio::test]
async fn too_many_calls_a_cut_off_and_a_declined_reply_with_tools() {
    let call =
        json!({ "id": "c", "type": "function", "function": { "name": "read", "arguments": "{}" } });
    let reply = |finish: &str, calls: usize| {
        let message = json!({ "content": null, "tool_calls": vec![call.clone(); calls] });
        answer(
            "200 OK",
            json!({ "choices": [{ "finish_reason": finish, "message": message }] }),
        )
    };
    let ask = |answer: String| async move {
        let (base, seen) = stand_in(vec![answer]).await;
        let req = request(
            "ollama",
            "m",
            Some(format!("{base}/v1")),
            vec![msg("user", "q")],
        );
        let got = send(&req, &tools()).await;
        assert_eq!(seen.lock().unwrap().len(), 1);
        got
    };

    let too_many = reply("tool_calls", tool_calls::MAX_REPLY_CALLS + 1);
    let said = ask(too_many).await.err().unwrap().to_string();
    assert!(said.contains("more tool calls"), "{said}");

    let got = ask(reply("length", 1)).await.unwrap();
    assert_eq!((got.finish, got.calls.len()), (Finish::Length, 1));
    assert!(got.outcome.response.metrics.cut_off);

    let error = ask(reply("content_filter", 1)).await.err().unwrap();
    assert!(error.downcast_ref::<Declined>().is_some(), "{error}");
}

#[tokio::test]
async fn what_stands_beside_the_messages_goes_through_the_egress_gate() {
    let value = ["zzmade-up-", "value-beside-the-messages"].concat();
    crate::sandbox::register_secret_value(&value);
    let (base, seen) = stand_in(vec![calls_reply()]).await;
    let (req, mut context) = round("ollama", "m", Some(format!("{base}/v1")));
    context.tools[0].description = format!("uses {value}");
    assert!(send(&req, &context).await.is_ok());
    let sent = body(&seen);
    assert!(!sent.to_string().contains(&value));
    assert_eq!(
        sent["tools"][0]["function"]["description"],
        format!("uses {MARK}")
    );
    // A canary in a schema refuses, and nothing is sent.
    let (base, seen) = stand_in(Vec::new()).await;
    let (req, mut context) = round("ollama", "m", Some(format!("{base}/v1")));
    context.tools[0].parameters = json!({ "default": crate::egress::WORKSPACE_CANARY_TOKEN });
    let said = send(&req, &context).await.err().unwrap().to_string();
    assert!(said.contains("canary"), "{said}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_provider_without_tools_is_refused_and_never_called_without_them() {
    let (base, seen) = stand_in(Vec::new()).await;
    let model = "gpt-tools-refused";
    set_test_base_url(model, Some(base));
    let (req, context) = round("gemini", model, None);
    let permit = crate::spend::Permit::unmetered_for_test(&req);
    // No key for it either: the tools are what is said.
    let error = generate_completion_with_tools(&req, &context, &permit, &vault(), true, 0.0)
        .await
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .starts_with("TOOL cannot pass tools to Gemini yet."),
        "{error}"
    );
    assert!(!permit.was_sent());
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn local_only_refuses_a_call_with_tools_as_any_other() {
    let (base, seen) = stand_in(Vec::new()).await;
    let model = "gpt-tools-locked";
    set_test_base_url(model, Some(base));
    let (mut req, context) = round("openai", model, None);
    req.privacy_class = "local_only".into();
    let said = send(&req, &context).await.err().unwrap().to_string();
    assert!(said.contains("Local Only"), "{said}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_engine_that_refuses_is_asked_once_and_the_answer_names_the_tools() {
    let refusal = answer("400 Bad Request", json!({ "error": "no" }));
    let (base, seen) = stand_in(vec![refusal.clone(), refusal]).await;
    let (req, context) = round("ollama", "m", Some(format!("{base}/v1")));
    let said = send(&req, &context).await.err().unwrap().to_string();
    assert!(
        said.ends_with("This model or engine may not take tools."),
        "{said}"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "no second try without the tools"
    );
}

#[tokio::test]
async fn an_empty_context_sends_what_an_ordinary_call_sends() {
    let ok = super::known_value_tests::chat_ok();
    let (base, seen) = stand_in(vec![ok.clone(), ok]).await;
    let req = request(
        "ollama",
        "m",
        Some(format!("{base}/v1")),
        vec![msg("system", "s"), msg("user", "q")],
    );
    let permit = crate::spend::Permit::unmetered_for_test(&req);
    generate_completion(&req, &permit, &vault(), true, 0.0)
        .await
        .unwrap();
    let got = send(&req, &ToolContext::default()).await.unwrap();
    assert_eq!((got.finish, got.calls.len()), (Finish::Stop, 0));
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0], seen[1]);
}

/// The spend gate's own permit, not one made for a test.
#[tokio::test]
async fn a_request_with_tools_cannot_be_reserved_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::Database::open(&dir.path().join("spend.db")).unwrap();
    let model = "gpt-tools-priced";
    crate::spend::prices::upsert(
        &db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 1.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    let (base, seen) = stand_in(vec![calls_reply()]).await;
    set_test_base_url(model, Some(base));
    let (req, context) = round("openai", model, None);
    let run = crate::spend::Run::start(
        "owner",
        crate::spend::RunLimits {
            max_usd: 1.0,
            max_steps: 8,
        },
    );

    let without = crate::spend::reserve(&db, &run, &req).unwrap();
    assert!(
        generate_completion_with_tools(&req, &context, &without, &vault(), true, 0.0)
            .await
            .is_err()
    );
    assert!(!without.was_sent());
    assert!(seen.lock().unwrap().is_empty());

    let with = crate::spend::reserve_with_tools(&db, &run, &req, &context).unwrap();
    assert!(
        generate_completion_with_tools(&req, &context, &with, &vault(), true, 0.0)
            .await
            .is_ok()
    );
    assert_eq!(seen.lock().unwrap().len(), 1);

    // A provider that takes no tools is refused before anything is reserved.
    let rows = || -> i64 {
        db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM spend_ledger", [], |r| r.get(0))?))
            .unwrap()
    };
    let before = rows();
    let gemini = GenerationRequest {
        provider: "gemini".into(),
        ..req.clone()
    };
    let refused = crate::spend::reserve_with_tools(&db, &run, &gemini, &context).unwrap_err();
    assert_eq!((refused.code(), rows()), ("tools_refused", before));
}
