use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::providers::keychain::MemoryFallbackKeychain;
use crate::providers::{generate_completion, ChatMessage, GenerationMetrics, GenerationRequest, SecretVault};

/// llama.cpp's `timings`: 36 prompt tokens in the prompt, 30 of them reused.
fn timings() -> Value {
    json!({
        "cache_n": 30, "prompt_n": 6, "prompt_ms": 30.0, "prompt_per_token_ms": 5.0, "prompt_per_second": 200.0,
        "predicted_n": 35, "predicted_ms": 700.0, "predicted_per_token_ms": 20.0, "predicted_per_second": 50.0
    })
}

fn usage() -> Value {
    json!({ "prompt_tokens": 36, "completion_tokens": 35, "total_tokens": 71 })
}

const LOOPBACK: Option<&str> = Some("http://127.0.0.1:8080/v1");

fn read(reply: Value) -> Option<EngineTimings> {
    from_reply("llamacpp", LOOPBACK, &reply)
}

#[test]
fn the_engines_figures_are_read_and_labelled() {
    let t = read(json!({ "usage": usage(), "timings": timings() })).unwrap();
    assert_eq!(
        serde_json::to_value(&t).unwrap(),
        json!({
            "source": "engine_reported",
            "prompt_tokens_read": 6, "prompt_tokens_cached": 30, "prompt_ms": 30.0, "read_tok_per_sec": 200.0,
            "written_tokens": 35, "write_ms": 700.0, "write_tok_per_sec": 50.0
        })
    );
    // The end of a stream need not carry token counts, and a server may not
    // say what it reused.
    let mut without_cache = timings();
    without_cache.as_object_mut().unwrap().remove("cache_n");
    let t = read(json!({ "timings": without_cache })).unwrap();
    assert_eq!(t.prompt_tokens_cached, None);
    assert!(serde_json::to_value(&t).unwrap().get("prompt_tokens_cached").is_none());
}

/// Each change makes the whole object "not reported".
#[test]
fn figures_that_do_not_hold_are_not_taken_in_part() {
    let good = json!({ "timings": timings() });
    assert!(read(good).is_some());
    for (field, value) in [
        ("prompt_n", json!(0)),
        ("prompt_n", json!(-6)),
        ("prompt_n", json!(6.5)),
        ("prompt_n", json!("6")),
        ("predicted_n", json!(0)),
        ("prompt_ms", json!(0.0)),
        ("predicted_ms", json!(-700.0)),
        ("prompt_per_second", json!(null)),
        // Not the tokens over the time.
        ("prompt_per_second", json!(260.0)),
        ("predicted_per_second", json!(500.0)),
        ("cache_n", json!(-1)),
        ("cache_n", json!("30")),
    ] {
        let mut t = timings();
        t[field] = value.clone();
        assert_eq!(read(json!({ "timings": t })), None, "{field} = {value}");
    }
    for field in ["prompt_n", "prompt_ms", "prompt_per_second", "predicted_n", "predicted_ms", "predicted_per_second"] {
        let mut t = timings();
        t.as_object_mut().unwrap().remove(field);
        assert_eq!(read(json!({ "timings": t })), None, "without {field}");
    }
    for reply in [json!({}), json!({ "timings": null }), json!({ "timings": [1, 2] })] {
        assert_eq!(read(reply.clone()), None, "{reply}");
    }
}

#[test]
fn only_believable_sizes_and_speeds_are_taken() {
    // Figures that agree with each other, but are not believable.
    let phase = |n: i64, ms: f64| {
        let mut t = timings();
        t["predicted_n"] = json!(n);
        t["predicted_ms"] = json!(ms);
        t["predicted_per_second"] = json!(n as f64 / ms * 1000.0);
        read(json!({ "timings": t }))
    };
    assert!(phase(100, 10.0).is_some(), "10,000 tokens a second");
    assert_eq!(phase(1, 0.001), None, "a million tokens a second written");
    assert_eq!(phase(1, 60_000.0), None, "a speed that would show as 0.0");
    assert_eq!(phase(20_000_000, 40_000_000.0), None, "more tokens than any reply");
    assert_eq!(phase(1_000_000, 90_000_000.0), None, "more than a day");
    let mut t = timings();
    for i in 0..MAX_MEMBERS {
        t[format!("x{i}")] = json!(1);
    }
    assert_eq!(read(json!({ "timings": t })), None, "too many members");
}

#[test]
fn only_an_engine_of_the_owners_is_believed() {
    let reply = json!({ "timings": timings() });
    for (provider, endpoint) in [
        ("llamacpp", None),
        ("ollama", LOOPBACK),
        ("openai_compat", LOOPBACK),
        ("llamacpp", Some("http://192.168.1.20:8080/v1")),
        ("openai_compat", Some("http://10.0.0.5:8080/v1")),
    ] {
        assert!(from_reply(provider, endpoint, &reply).is_some(), "{provider} {endpoint:?}");
    }
    for (provider, endpoint) in [
        ("llamacpp", Some("https://engine.example.com/v1")),
        ("openai_compat", Some("https://api.example.com/v1")),
        ("openai_compat", None),
        ("local_builtin", None),
        // A cloud provider's name, pointed at this computer or the network.
        ("openai", LOOPBACK),
        ("deepseek", LOOPBACK),
        ("openrouter", Some("http://192.168.1.20:8080/v1")),
        ("claude", LOOPBACK),
    ] {
        assert_eq!(from_reply(provider, endpoint, &reply), None, "{provider} {endpoint:?}");
    }
}

#[test]
fn timings_that_belong_to_another_reply_are_left_out() {
    let with = |prompt: i64, completion: i64| {
        read(json!({ "usage": { "prompt_tokens": prompt, "completion_tokens": completion }, "timings": timings() }))
    };
    // One token either way: the one that ends a turn.
    for (prompt, completion) in [(36, 35), (37, 36), (35, 34)] {
        assert!(with(prompt, completion).is_some(), "{prompt} {completion}");
    }
    for (prompt, completion) in [(36, 33), (36, 37), (34, 35), (38, 35), (900, 35)] {
        assert_eq!(with(prompt, completion), None, "{prompt} {completion}");
    }
    // Without a cache count, only reading more than the whole prompt is
    // impossible.
    let mut t = timings();
    t.as_object_mut().unwrap().remove("cache_n");
    let with = |prompt: i64| read(json!({ "usage": { "prompt_tokens": prompt }, "timings": t.clone() }));
    assert!(with(900).is_some());
    assert_eq!(with(3), None);
}

/// Ollama's `timings` has no cache count, and its `prompt_n` is the whole
/// prompt: 36 tokens "read" in 30 ms though 30 of them came from the cache.
#[test]
fn a_prompt_count_that_holds_cached_tokens_is_not_taken_as_read() {
    let mut t = timings();
    t.as_object_mut().unwrap().remove("cache_n");
    t["prompt_n"] = json!(36);
    t["prompt_per_second"] = json!(1200.0);
    let with = |cached: i64| {
        let mut u = usage();
        u["prompt_tokens_details"] = json!({ "cached_tokens": cached });
        json!({ "usage": u, "timings": t.clone() })
    };
    assert!(read(with(0)).is_some());
    assert_eq!(read(with(30)), None);
    assert_eq!(read(with(i64::MAX)), None);
}

/// From Ollama itself the shape is not read, with or without token counts.
#[test]
fn ollamas_shape_of_timings_is_not_read() {
    let mut t = timings();
    t.as_object_mut().unwrap().remove("cache_n");
    assert!(read(json!({ "timings": t.clone() })).is_some());
    assert_eq!(from_reply("ollama", LOOPBACK, &json!({ "timings": t })), None);
}

#[test]
fn a_count_in_usage_that_cannot_be_true_is_passed_over() {
    for n in [i64::MIN, -1] {
        let reply = json!({ "usage": { "prompt_tokens": n, "completion_tokens": n }, "timings": timings() });
        assert!(read(reply).is_some(), "{n}");
    }
}

#[test]
fn a_stream_has_the_figures_only_of_a_part_that_sent_them() {
    let mut seen = None;
    let mut take = |part: Value| {
        note(&mut seen, "llamacpp", LOOPBACK, &part);
        seen.clone()
    };
    // Cut or stopped before the last part.
    assert_eq!(take(json!({ "choices": [{ "delta": { "content": "hi" } }] })), None);
    assert!(take(json!({ "timings": timings() })).is_some());
    // The part with the token counts may follow and has no timings.
    assert!(take(json!({ "choices": [], "usage": usage() })).is_some());
    // A later `timings` that does not hold does not leave the earlier one.
    assert_eq!(take(json!({ "timings": {} })), None);
}

/// A stand-in engine that answers every chat request with `body`.
async fn engine(body: Value) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = body.to_string();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
            let mut buf = vec![0u8; 16384];
            let _ = sock.read(&mut buf).await;
            // Long enough for the whole wait to differ from the engine's time.
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
        }
    });
    format!("http://{addr}/v1")
}

async fn ask(provider: &str, body: Value) -> GenerationMetrics {
    let address = engine(body).await;
    send(provider, "m", Some(address)).await
}

async fn send(provider: &str, model: &str, endpoint: Option<String>) -> GenerationMetrics {
    let request = GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage { role: "user".into(), content: "hello".into() }],
        temperature: 0.0,
        max_tokens: 64,
        context_limit: 8192,
    };
    let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
    vault.set_key(provider, "sk-test-timings-0001".into());
    let permit = crate::spend::Permit::unmetered_for_test(&request);
    generate_completion(&request, &permit, &vault, true, 0.0).await.unwrap().metrics
}

fn answer(usage: Option<Value>, timings: Option<Value>) -> Value {
    let mut body = json!({ "choices": [{ "message": { "content": "hi" }, "finish_reason": "stop" }] });
    if let Some(u) = usage {
        body["usage"] = u;
    }
    if let Some(t) = timings {
        body["timings"] = t;
    }
    body
}

/// `tok_per_sec` stays tokens over the whole wait, with the engine's figures
/// beside it.
#[tokio::test]
async fn a_reply_carries_the_engines_figures_beside_its_own_speed() {
    for provider in ["llamacpp", "openai_compat"] {
        let m = ask(provider, answer(Some(usage()), Some(timings()))).await;
        assert_eq!(m.tok_per_sec_source, "whole_reply", "{provider}");
        // 35 tokens in at least 1.5 seconds, not the engine's 50 a second.
        assert!(m.tok_per_sec > 0.0 && m.tok_per_sec < 25.0, "{provider} {}", m.tok_per_sec);
        let t = m.engine_timings.expect(provider);
        assert_eq!((t.source.as_str(), t.write_tok_per_sec, t.read_tok_per_sec), ("engine_reported", 50.0, 200.0));
        // The token counts stay those of `usage`.
        assert_eq!((m.input_tokens, m.output_tokens), (36, 35), "{provider}");
    }
}

#[tokio::test]
async fn a_reply_without_timings_has_no_field_for_them() {
    let m = ask("llamacpp", answer(Some(usage()), None)).await;
    let shown = serde_json::to_value(&m).unwrap();
    assert!(shown.get("engine_timings").is_none(), "{shown}");
    assert_eq!(shown["tok_per_sec_source"], "whole_reply");
    // No count from the engine: the speed rests on TOOL's own guess.
    let m = ask("llamacpp", answer(None, None)).await;
    assert_eq!(m.tok_per_sec_source, "estimated");
}

#[tokio::test]
async fn a_cloud_providers_reply_gives_no_engine_figures() {
    // A request to the vendor's own address, answered by a stand-in.
    let base = engine(answer(Some(usage()), Some(timings()))).await;
    crate::providers::set_test_base_url("timings-cloud", Some(base));
    let m = send("deepseek", "timings-cloud", None).await;
    assert_eq!(m.engine_timings, None);
    assert_eq!(m.tok_per_sec_source, "whole_reply");
}
