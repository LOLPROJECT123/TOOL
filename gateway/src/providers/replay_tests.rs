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

#[test]
fn strip_think_handles_blocks_unclosed_and_prefilled() {
    assert_eq!(strip_think("<think>plan</think>\n\nAnswer"), ("Answer".into(), Some("plan".into())));
    assert_eq!(strip_think("A<think>x</think>B"), ("AB".into(), Some("x".into())));
    assert_eq!(strip_think("Hi <think>never closed"), ("Hi ".into(), Some("never closed".into())));
    assert_eq!(strip_think("prefilled plan</think>\nAnswer"), ("Answer".into(), Some("prefilled plan".into())));
    assert_eq!(strip_think("no tags"), ("no tags".into(), None));
    assert_eq!(strip_think("a < b and c<thinker"), ("a < b and c<thinker".into(), None));
}

#[test]
fn think_filter_split_at_every_byte_matches_whole_strip() {
    let raw = "<think>step one; ünïcode</think>\n\nThe answer is 4 <think>more</think> done.";
    let (want, want_r) = strip_think(raw);
    let idx: Vec<usize> = (0..=raw.len()).filter(|i| raw.is_char_boundary(*i)).collect();
    for &a in &idx {
        for &b in idx.iter().filter(|&&b| b >= a) {
            let mut f = ThinkFilter::new();
            let mut shown = f.push(&raw[..a]);
            shown += &f.push(&raw[a..b]);
            shown += &f.push(&raw[b..]);
            shown += &f.finish();
            assert_eq!(shown, want, "split at {} / {}", a, b);
            assert!(!shown.contains("think") && !shown.contains("step one"));
            assert_eq!(f.reasoning(), want_r);
        }
    }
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
    let err = crate::providers::generate_completion_with_replay(&req, &history, &vault, true, 0.0)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Local Only"));
}

/// Loopback: a local engine that answers with inline <think>. The visible
/// reply (what /v1, bots and non-stream chat return) must not contain it.
#[tokio::test]
async fn local_non_stream_reply_hides_think_and_returns_record() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 16384];
        let _ = sock.read(&mut buf).await;
        let body = json!({ "choices": [ { "message": { "content": "<think>hidden chain</think>\n\nVisible answer" } } ] }).to_string();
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
    let out = crate::providers::generate_completion_with_replay(&req, &ReplayHistory::default(), &vault, true, 0.0)
        .await
        .unwrap();
    assert_eq!(out.response.text, "Visible answer");
    let rec = out.reasoning.unwrap();
    assert_eq!(rec.format, FORMAT_THINK_TAGS);
    assert!(rec.local_only);
    assert_eq!(rec.native["text"], "hidden chain");
}
