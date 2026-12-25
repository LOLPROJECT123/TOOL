//! Pure fixture tests for reasoning capture/replay (#64). No network: the one
//! HTTP test talks to a loopback listener.
use super::*;
use crate::providers::{ChatMessage, GenerationRequest};
use serde_json::json;

fn msg(role: &str, content: &str) -> ChatMessage {
    ChatMessage { role: role.into(), content: content.into() }
}

fn claude_req(messages: Vec<ChatMessage>) -> GenerationRequest {
    GenerationRequest {
        provider: "claude".into(),
        model_id: "claude-opus-5-5".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages,
        temperature: 0.0,
        max_tokens: 64,
        context_limit: 8192,
    }
}

/// Anthropic Messages response fixture: thinking first, then text.
fn anthropic_fixture(text: &str) -> Value {
    json!({
        "content": [
            { "type": "thinking", "thinking": "Let me add 2 and 2.", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h" },
            { "type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix" },
            { "type": "text", "text": text }
        ],
        "usage": { "input_tokens": 10, "output_tokens": 5 }
    })
}

fn history_for(req: &GenerationRequest, native: Value) -> (Vec<ChatMessage>, ReplayHistory) {
    let system = anthropic_system(&req.explanation_level, &req.messages);
    let t = target_for(req, &system);
    let visible = anthropic_visible_text(&native);
    let messages = vec![msg("user", "what is 2+2?"), msg("assistant", &visible), msg("user", "and 3+3?")];
    let records = vec![None, Some(record(&t, FORMAT_ANTHROPIC, native)), None];
    (messages, ReplayHistory { records, history_rewritten: false })
}

fn chosen(req: &GenerationRequest, history: &ReplayHistory) -> Vec<Option<Value>> {
    let system = anthropic_system(&req.explanation_level, &req.messages);
    select_replay(&req.messages, history, &target_for(req, &system))
}

// ---------- parsing ----------

#[test]
fn anthropic_leading_thinking_block_no_longer_empties_reply() {
    let (text, native) = parse_anthropic(&anthropic_fixture("4"));
    assert_eq!(text, "4");
    assert_eq!(native.unwrap().as_array().unwrap().len(), 3);
    // Several text blocks are joined, not just the first.
    let multi = json!({ "content": [ { "type": "text", "text": "a" }, { "type": "text", "text": "b" } ] });
    assert_eq!(parse_anthropic(&multi).0, "ab");
}

#[test]
fn gemini_thought_parts_hidden_and_all_text_parts_kept() {
    let j = json!({ "candidates": [ { "content": { "parts": [
        { "text": "private plan", "thought": true },
        { "text": "Hello ", "thoughtSignature": "c2ln" },
        { "text": "world" }
    ] } } ] });
    let (text, native) = parse_gemini(&j);
    assert_eq!(text, "Hello world");
    assert!(native.is_some());
    let plain = json!({ "candidates": [ { "content": { "parts": [ { "text": "hi" } ] } } ] });
    assert_eq!(parse_gemini(&plain), ("hi".to_string(), None));
}

/// Answers that talk about the tags, in prose and in code. They must come
/// through unchanged on every path.
const ABOUT_TAGS: &[&str] = &[
    "Models wrap reasoning in <think> and </think> tags.",
    "Use `<think>` to open a block. Nothing closes it here",
    "Close it with </think> on its own.\nThat's all.",
    "Example:\n```xml\n<think>\nstep one\n</think>\nanswer\n```\nDone.",
    "Answer first.\n</think>\nstill answer",
    "A<think>x</think>B",
    "First line.\nThen write </think> inline.\nEnd.",
];

#[test]
fn strip_think_only_takes_a_leading_block() {
    assert_eq!(strip_think("<think>plan</think>\n\nAnswer"), ("Answer".into(), Some("plan".into())));
    assert_eq!(strip_think("  \n<think>plan</think>Answer"), ("Answer".into(), Some("plan".into())));
    assert_eq!(strip_think("<think>cut off while thinking"), ("".into(), Some("cut off while thinking".into())));
    assert_eq!(strip_think("no tags"), ("no tags".into(), None));
    assert_eq!(strip_think("a < b and c<thinker"), ("a < b and c<thinker".into(), None));
    assert_eq!(strip_think("<thinker> is a word"), ("<thinker> is a word".into(), None));
    // Only the first leading block; later tags are answer text.
    assert_eq!(
        strip_think("<think>p</think>Then write <think>x</think> literally."),
        ("Then write <think>x</think> literally.".into(), Some("p".into()))
    );
    for a in ABOUT_TAGS {
        assert_eq!(strip_think(a), (a.to_string(), None), "answer text was removed: {:?}", a);
    }
}

#[test]
fn local_prefilled_rule_is_tight() {
    assert_eq!(strip_think_local("plan\n</think>\n\nAnswer"), ("Answer".into(), Some("plan".into())));
    assert_eq!(strip_think_local("<think>p</think>A"), ("A".into(), Some("p".into())));
    for a in ABOUT_TAGS.iter().filter(|a| !a.starts_with("Answer first")) {
        assert_eq!(strip_think_local(a), (a.to_string(), None), "local strip removed answer text: {:?}", a);
    }
    // A lone </think> after an empty prefix is not reasoning.
    assert_eq!(strip_think_local("</think>\nAnswer"), ("</think>\nAnswer".into(), None));
}

fn feed_split(raw: &str, a: usize, b: usize) -> (String, Option<String>) {
    let mut f = ThinkFilter::new();
    let mut shown = f.push(&raw[..a]);
    shown += &f.push(&raw[a..b]);
    shown += &f.push(&raw[b..]);
    shown += &f.finish();
    (shown, f.reasoning())
}

#[test]
fn think_filter_split_at_every_byte_matches_whole_strip() {
    let mut inputs = vec!["  <think>step one; ünïcode</think>\n\nThe answer is 4 <think>kept</think> done."];
    inputs.extend_from_slice(ABOUT_TAGS);
    for raw in inputs {
        let want = strip_think(raw);
        let idx: Vec<usize> = (0..=raw.len()).filter(|i| raw.is_char_boundary(*i)).collect();
        for &a in &idx {
            for &b in idx.iter().filter(|&&b| b >= a) {
                assert_eq!(feed_split(raw, a, b), want, "{:?} split at {} / {}", raw, a, b);
            }
        }
    }
    assert_eq!(strip_think(ABOUT_TAGS[0]).0, ABOUT_TAGS[0]);
}

#[test]
fn remote_message_keeps_answers_about_tags() {
    for a in ABOUT_TAGS {
        let (text, r) = parse_openai_compat_message(&json!({ "content": a }));
        assert_eq!((text.as_str(), r), (*a, None));
    }
    let (text, r) = parse_openai_compat_message(&json!({ "content": "Hi <think>x</think>", "reasoning_content": "plan" }));
    assert_eq!(text, "Hi <think>x</think>");
    assert_eq!(r.as_deref(), Some("plan"));
    let (text, r) = parse_openai_compat_message(&json!({ "content": "<think>a</think>B" }));
    assert_eq!((text.as_str(), r.as_deref()), ("B", Some("a")));
}

#[test]
fn claude_retry_only_for_thinking_400_with_replay() {
    let with = json!({ "messages": [ { "role": "user", "content": "q" }, { "role": "assistant", "content": [ { "type": "text", "text": "a" } ] } ] });
    let without = json!({ "messages": [ { "role": "user", "content": "q" }, { "role": "assistant", "content": "a" } ] });
    let msg = "messages.1.content.0: The block is bound to a different conversation";
    assert!(should_retry_without_thinking(400, msg, &with));
    assert!(!should_retry_without_thinking(400, msg, &without), "nothing replayed: nothing to drop");
    assert!(!should_retry_without_thinking(401, msg, &with));
    assert!(!should_retry_without_thinking(400, "max_tokens too large", &with));
}

// ---------- replay: positive ----------

#[test]
fn claude_second_turn_replays_blocks_exactly_as_returned() {
    let native = anthropic_fixture("4")["content"].clone();
    let base = claude_req(vec![]);
    let (messages, history) = history_for(&base, native.clone());
    let req = claude_req(messages);
    let (body, _) = crate::providers::anthropic_body(&req, &history);
    assert_eq!(body["messages"][1]["content"], native, "assistant turn must be sent unmodified");
    assert_eq!(body["messages"][2]["content"], "and 3+3?");
}

// ---------- replay: negative ----------

#[test]
fn any_identity_switch_drops_reasoning() {
    let native = anthropic_fixture("4")["content"].clone();
    let base = claude_req(vec![]);
    let (messages, history) = history_for(&base, native);
    assert!(chosen(&claude_req(messages.clone()), &history)[1].is_some());

    let mut r = claude_req(messages.clone());
    r.model_id = "claude-sonnet-5-5".into();
    assert!(chosen(&r, &history)[1].is_none(), "model switch");

    let mut r = claude_req(messages.clone());
    r.endpoint = Some("https://proxy.example/v1".into());
    assert!(chosen(&r, &history)[1].is_none(), "endpoint switch");

    let mut r = claude_req(messages.clone());
    r.privacy_class = "local_only".into();
    assert!(chosen(&r, &history)[1].is_none(), "privacy class switch");

    let mut r = claude_req(messages.clone());
    r.explanation_level = "Expert".into();
    assert!(chosen(&r, &history)[1].is_none(), "system prompt change");

    let mut r = claude_req(messages.clone());
    r.messages.insert(0, msg("system", "[Compacted Conversation State]"));
    let mut h = history.clone();
    h.records.insert(0, None);
    assert!(chosen(&r, &h).iter().all(|c| c.is_none()), "system message added");

    let mut h = history.clone();
    h.history_rewritten = true;
    assert!(chosen(&claude_req(messages.clone()), &h)[1].is_none(), "compaction/branch");

    // Same identity, but another provider asks: never converted.
    let mut r = claude_req(messages.clone());
    r.provider = "openai".into();
    assert!(chosen(&r, &history)[1].is_none(), "provider switch");
}

#[test]
fn unverified_formats_never_replay_even_on_exact_match() {
    let base = claude_req(vec![]);
    for (provider, format) in [
        ("gemini", FORMAT_GEMINI_PARTS),
        ("deepseek", FORMAT_OPENAI_REASONING),
        ("ollama", FORMAT_THINK_TAGS),
        ("claude", FORMAT_THINK_TAGS),
    ] {
        let mut req = base.clone();
        req.provider = provider.into();
        let t = target_for(&req, "sys");
        let rec = record(&t, format, json!([{ "type": "text", "text": "x" }]));
        assert!(!replayable(&rec, &t), "{} / {} must not replay", provider, format);
    }
}

#[test]
fn canary_or_secret_in_reasoning_is_dropped_never_edited() {
    for poison in [crate::egress::WORKSPACE_CANARY_TOKEN.to_string(), "sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd".to_string()] {
        let mut native = anthropic_fixture("4")["content"].clone();
        native[0]["thinking"] = Value::String(format!("I saw {}", poison));
        let base = claude_req(vec![]);
        let (messages, history) = history_for(&base, native);
        let req = claude_req(messages);
        let (body, _) = crate::providers::anthropic_body(&req, &history);
        let s = body.to_string();
        assert!(!s.contains(&poison), "poisoned reasoning left the gateway");
        assert!(!s.contains("signature"), "no partial/edited blocks sent");
        assert_eq!(body["messages"][1]["content"], "4");
    }
}

#[test]
fn dropping_one_turn_drops_all_older_reasoning() {
    let base = claude_req(vec![]);
    let system = anthropic_system(&base.explanation_level, &[]);
    let t = target_for(&base, &system);
    let clean = anthropic_fixture("one")["content"].clone();
    let mut dirty = anthropic_fixture("two")["content"].clone();
    dirty[0]["thinking"] = Value::String(crate::egress::WORKSPACE_CANARY_TOKEN.into());
    let newest = anthropic_fixture("three")["content"].clone();
    let messages = vec![
        msg("user", "q1"), msg("assistant", "one"),
        msg("user", "q2"), msg("assistant", "two"),
        msg("user", "q3"), msg("assistant", "three"),
        msg("user", "q4"),
    ];
    let rec = |n: &Value| Some(record(&t, FORMAT_ANTHROPIC, n.clone()));
    let history = ReplayHistory {
        records: vec![None, rec(&clean), None, rec(&dirty), None, rec(&newest), None],
        history_rewritten: false,
    };
    let c = select_replay(&messages, &history, &t);
    assert!(c[5].is_some(), "newest still replayed");
    assert!(c[3].is_none() && c[1].is_none(), "run must stay unbroken: older reasoning dropped");
}

#[test]
fn transcript_text_changed_drops_reasoning() {
    let native = anthropic_fixture("4")["content"].clone();
    let base = claude_req(vec![]);
    let (mut messages, history) = history_for(&base, native);
    messages[1].content = "edited".into();
    assert!(chosen(&claude_req(messages), &history)[1].is_none());
}

#[test]
fn local_only_record_is_not_replayed_to_api_class() {
    let mut local = claude_req(vec![]);
    local.privacy_class = "local_only".into();
    let t_local = target_for(&local, "s");
    let rec = record(&t_local, FORMAT_ANTHROPIC, json!([]));
    let api = target_for(&claude_req(vec![]), "s");
    assert!(!replayable(&rec, &api));
}

#[tokio::test]
async fn local_only_still_blocks_claude_with_replay_history() {
    let native = anthropic_fixture("4")["content"].clone();
    let base = claude_req(vec![]);
    let (messages, history) = history_for(&base, native);
    let mut req = claude_req(messages);
    req.privacy_class = "local_only".into();
    let vault = crate::providers::SecretVault::with_backend(std::sync::Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    let err = crate::providers::generate_completion_with_replay(&req, &crate::spend::Permit::unmetered_for_test(&req), &history, &vault, true, 0.0)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Local Only"));
}

/// One non-streaming reply from a loopback "local engine".
async fn local_once(content: &str) -> crate::providers::CompletionOutcome {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = json!({ "choices": [ { "message": { "content": content } } ] }).to_string();
    tokio::spawn(async move {
        let (mut sock, _) = crate::providers::model_origin::tests::accept_chat(&listener).await.unwrap();
        let mut buf = vec![0u8; 16384];
        let _ = sock.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });
    let req = GenerationRequest {
        provider: "ollama".into(),
        model_id: "qwen3".into(),
        endpoint: Some(format!("http://{}/v1", addr)),
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        messages: vec![msg("user", "hi")],
        temperature: 0.0,
        max_tokens: 64,
        context_limit: 8192,
    };
    let vault = crate::providers::SecretVault::with_backend(std::sync::Arc::new(
        crate::providers::keychain::MemoryFallbackKeychain::default(),
    ));
    crate::providers::generate_completion_with_replay(&req, &crate::spend::Permit::unmetered_for_test(&req), &ReplayHistory::default(), &vault, true, 0.0)
        .await
        .unwrap()
}

/// Loopback: a local engine that answers with inline <think>. The visible
/// reply (what /v1, bots and non-stream chat return) must not contain it.
#[tokio::test]
async fn local_non_stream_reply_hides_think_and_returns_record() {
    let out = local_once("<think>hidden chain</think>\n\nVisible answer").await;
    assert_eq!(out.response.text, "Visible answer");
    let rec = out.reasoning.unwrap();
    assert_eq!(rec.format, FORMAT_THINK_TAGS);
    assert!(rec.local_only);
    assert_eq!(rec.native["text"], "hidden chain");

    let out = local_once("pre-filled plan\n</think>\n\nVisible").await;
    assert_eq!(out.response.text, "Visible");
    assert_eq!(out.reasoning.unwrap().native["text"], "pre-filled plan");
}

#[tokio::test]
async fn local_non_stream_keeps_answers_about_tags() {
    for a in ABOUT_TAGS.iter().filter(|a| !a.starts_with("Answer first")) {
        let out = local_once(a).await;
        assert_eq!(out.response.text, *a);
        assert!(out.reasoning.is_none());
    }
}
