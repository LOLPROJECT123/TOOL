//! Loopback only. Run with: cargo test --features oi -- --nocapture
#![cfg(feature = "oi")]

use std::sync::Arc;

use oi_kit_agent::compaction::CompactionMode;
use oi_kit_context_management::CompactingProvider;
use oi_kit_provider_types::base::Provider;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_spike::fake::{Fake, Reply};
use oi_kit_spike::host::{client, clock_step, model, provider, turn, Store};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};

const SYSTEM: &str = "You are the spike assistant.";
// Not a real key: a shape a redactor would recognise.
const FAKE_SECRET: &str = "sk-spikeFAKE0000000000000000000000";

const SUMMARY: &str = r#"```json
{"user_intent": ["finish the spike"], "current_work": "measuring compaction"}
```"#;

/// The part of a request body that a provider cache has to match, up to the
/// end of the last message.
fn message_prefix(body: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(body).unwrap();
    let messages = serde_json::to_string(&value["messages"]).unwrap();
    messages.strip_suffix(']').unwrap().to_string()
}

fn long_history() -> Vec<Message> {
    let mut history = Vec::new();
    for i in 0..20 {
        let id = format!("call_{i}");
        history.push(Message::user().with_text(format!("step {i}: read file {i}")));
        history.push(
            Message::assistant()
                .with_tool_request(id.clone(), Ok(CallToolRequestParams::new("get_time"))),
        );
        let output = format!("FACT-{i:02} {}", "x".repeat(4096));
        history.push(Message::user().with_tool_response(
            id,
            Ok(CallToolResult::success(vec![ContentBlock::text(output)])),
        ));
        history.push(Message::assistant().with_text(format!("file {i} read")));
    }
    history.push(Message::user().with_text("now write the report"));
    for (i, m) in history.iter_mut().enumerate() {
        m.id = Some(format!("m{i}"));
    }
    history
}

#[tokio::test]
async fn round_trip_with_a_tool_call() {
    let fake = Fake::start(|n, _| match n {
        0 => Reply::tool_call("call_1", "get_time", "{}"),
        _ => Reply::text("It is noon."),
    })
    .await
    .unwrap();
    let store = Store::new(vec![
        Message::user().with_text(format!("remember {FAKE_SECRET}")),
        Message::assistant().with_text("Noted."),
        Message::user().with_text("What time is it?"),
    ]);

    let provider = provider(client(&fake.base).unwrap());
    turn(&store, provider, SYSTEM, vec![clock_step("12:00")], None)
        .await
        .unwrap();

    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    let first: serde_json::Value = serde_json::from_str(&requests[0]).unwrap();
    assert_eq!(first["tools"][0]["function"]["name"], "get_time");
    let second = fake.messages(1);
    let last = second.last().unwrap();
    assert_eq!(last["role"], "tool");
    assert_eq!(last["tool_call_id"], "call_1");
    assert_eq!(
        store.messages().last().unwrap().as_concat_text(),
        "It is noon."
    );

    // The next request starts with exactly the bytes of the one before.
    assert!(message_prefix(&requests[1]).starts_with(&message_prefix(&requests[0])));
    let value = |b: &str| serde_json::from_str::<serde_json::Value>(b).unwrap();
    assert_eq!(value(&requests[0])["tools"], value(&requests[1])["tools"]);
    // Nothing redacts on the way out.
    assert!(requests[0].contains(FAKE_SECRET));
    println!(
        "MEASURE request bytes: {} then {}",
        requests[0].len(),
        requests[1].len()
    );
    println!("MEASURE first request: {}", requests[0]);
}

async fn compaction(mode: CompactionMode) {
    let history = long_history();

    let baseline = Fake::start(|_, _| Reply::text("done")).await.unwrap();
    turn(
        &Store::new(history.clone()),
        provider(client(&baseline.base).unwrap()),
        SYSTEM,
        vec![clock_step("12:00")],
        None,
    )
    .await
    .unwrap();
    let full = baseline.requests()[0].clone();

    let fake = Fake::start(|n, _| match n {
        0 => Reply::text(SUMMARY),
        _ => Reply::text("done"),
    })
    .await
    .unwrap();
    let store = Store::new(history.clone());
    turn(
        &store,
        provider(client(&fake.base).unwrap()),
        SYSTEM,
        vec![clock_step("12:00")],
        Some((mode, 20_000)),
    )
    .await
    .unwrap();
    let requests = fake.requests();
    assert_eq!(requests.len(), 2, "one summary call, then the real one");
    let (summary_call, after) = (&requests[0], &requests[1]);

    // What the model loses: every old tool output.
    assert!(!after.contains("FACT-00") && !after.contains("FACT-19"));
    assert!(after.contains("finish the spike"));
    assert!(after.contains("now write the report"));
    assert!(!message_prefix(after).starts_with(&message_prefix(&full)));

    // What the store keeps: every original, content unchanged, hidden from the model.
    let stored = store.messages();
    for original in &history {
        let kept = stored.iter().find(|m| m.id == original.id).expect("kept");
        assert_eq!(kept.content, original.content);
        assert!(!kept.is_agent_visible());
    }

    // The toolkit offers no restore call; the host can rebuild the old view.
    let restored: Vec<Message> = history
        .iter()
        .map(|o| {
            let mut m = stored.iter().find(|m| m.id == o.id).unwrap().clone();
            m.metadata = o.metadata.clone();
            m
        })
        .collect();
    let again = Fake::start(|_, _| Reply::text("done")).await.unwrap();
    turn(
        &Store::new(restored),
        provider(client(&again.base).unwrap()),
        SYSTEM,
        vec![clock_step("12:00")],
        None,
    )
    .await
    .unwrap();
    assert_eq!(again.requests()[0], full);

    let a: serde_json::Value = serde_json::from_str(summary_call).unwrap();
    let common = baseline
        .messages(0)
        .iter()
        .zip(a["messages"].as_array().unwrap())
        .take_while(|(x, y)| x == y)
        .count();
    println!(
        "MEASURE {mode:?}: full request {} B / {} messages; summary call {} B, {} leading messages unchanged; after {} B / {} messages; stored {} -> {} messages",
        full.len(),
        baseline.messages(0).len(),
        summary_call.len(),
        common,
        after.len(),
        fake.messages(1).len(),
        history.len(),
        stored.len(),
    );
}

#[tokio::test]
async fn in_band_compaction_hides_and_keeps() {
    compaction(CompactionMode::InBand).await;
}

#[tokio::test]
async fn standalone_compaction_hides_and_keeps() {
    compaction(CompactionMode::Standalone).await;
}

#[tokio::test]
async fn one_call_can_send_four_requests() {
    let fake = Fake::start(|_, _| Reply::error(500, "server_error", "boom"))
        .await
        .unwrap();
    let provider = provider(client(&fake.base).unwrap());
    let result = provider
        .complete(&model(), SYSTEM, &[Message::user().with_text("hi")], &[])
        .await;
    assert!(result.is_err());
    assert_eq!(fake.requests().len(), 4);
}

#[tokio::test]
async fn overflow_recovery_sends_three_requests_for_one_call() {
    let fake = Fake::start(|n, _| match n {
        0 => Reply::error(
            400,
            "context_length_exceeded",
            "maximum context length exceeded",
        ),
        1 => Reply::text(SUMMARY),
        _ => Reply::text("done"),
    })
    .await
    .unwrap();
    let inner = provider(client(&fake.base).unwrap());
    let wrapped = Arc::new(CompactingProvider::new(inner));
    let (reply, _) = wrapped
        .complete(&model(), SYSTEM, &long_history(), &[])
        .await
        .unwrap();
    assert_eq!(reply.as_concat_text(), "done");
    assert_eq!(fake.requests().len(), 3);
}

#[tokio::test]
async fn redirects_are_followed_unless_the_host_forbids_them() {
    for same_origin in [false, true] {
        let other = Fake::start(|_, _| Reply::text("from elsewhere"))
            .await
            .unwrap();
        let target = format!("{}/v1/chat/completions", other.base);
        let fake = Fake::start(move |_, _| Reply::redirect(target.clone()))
            .await
            .unwrap();
        let mut api = client(&fake.base).unwrap();
        if same_origin {
            api = api.with_same_origin_redirects().unwrap();
        }
        let result = provider(api)
            .complete(
                &model(),
                SYSTEM,
                &[Message::user().with_text("private")],
                &[],
            )
            .await;
        if same_origin {
            assert!(result.is_err());
            assert!(other.requests().is_empty());
        } else {
            assert!(result.is_ok());
            assert!(other.requests()[0].contains("private"));
        }
    }
}
