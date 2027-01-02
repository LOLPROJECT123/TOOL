//! Offline tests for prefix-cache discipline and cache metrics (#68). The
//! HTTP tests talk only to a loopback listener.
use super::cache_usage::*;
use super::prefix::*;
use super::replay::*;
use super::*;
use serde_json::{json, Value};

fn msg(role: &str, content: &str) -> ChatMessage {
    ChatMessage { role: role.into(), content: content.into() }
}

fn req(provider: &str, model: &str, messages: Vec<ChatMessage>) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages,
        temperature: 0.0,
        max_tokens: 64,
        context_limit: 8192,
    }
}

fn bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn turn1() -> Vec<ChatMessage> {
    vec![msg("user", "what is 2+2?")]
}

fn turn2() -> Vec<ChatMessage> {
    vec![msg("user", "what is 2+2?"), msg("assistant", "4"), msg("user", "and 3+3?")]
}

// ---------- Claude body: automatic caching, byte-stable prefix ----------

#[test]
fn session_body_adds_top_level_cache_control_only() {
    let r = req("claude", "claude-sonnet-5-5", turn2());
    let (plain, t_plain) = anthropic_body(&r, &ReplayHistory::default());
    let (session, t_session) = anthropic_session_body(&r, &ReplayHistory::default());
    assert_eq!(session["cache_control"], json!({ "type": "ephemeral" }));
    assert!(plain.get("cache_control").is_none(), "one-shot callers must not pay for cache writes");
    // Nothing else changes: system stays a string (replay fingerprint), no
    // assistant arrays (body_has_replay), same messages.
    assert!(session["system"].is_string());
    assert_eq!(session["system"], plain["system"]);
    assert_eq!(session["messages"], plain["messages"]);
    assert_eq!(t_session, t_plain);
    assert!(!body_has_replay(&session));
    let mut stripped = session.clone();
    stripped.as_object_mut().unwrap().remove("cache_control");
    assert_eq!(bytes(&stripped), bytes(&plain));
}

#[test]
fn claude_bodies_are_byte_identical_and_append_only() {
    let history = ReplayHistory::default();
    let a = anthropic_session_body(&req("claude", "claude-sonnet-5-5", turn1()), &history).0;
    let a2 = anthropic_session_body(&req("claude", "claude-sonnet-5-5", turn1()), &history).0;
    assert_eq!(bytes(&a), bytes(&a2), "same request, same bytes");
    let b = anthropic_session_body(&req("claude", "claude-sonnet-5-5", turn2()), &history).0;
    assert_eq!(bytes(&a["system"]), bytes(&b["system"]));
    let (ma, mb) = (a["messages"].as_array().unwrap(), b["messages"].as_array().unwrap());
    for (i, m) in ma.iter().enumerate() {
        assert_eq!(bytes(m), bytes(&mb[i]), "message {} must be byte-identical next turn", i);
    }
}

#[test]
fn replay_still_works_with_session_caching() {
    let native = json!([
        { "type": "thinking", "thinking": "2+2", "signature": "EqQBCgIYAhIM" },
        { "type": "text", "text": "4" }
    ]);
    let base = req("claude", "claude-opus-5-5", vec![]);
    let messages = turn2();
    let system = anthropic_system(&base.explanation_level, &messages);
    let t = target_for(&base, &system);
    let history = ReplayHistory {
        records: vec![None, Some(record(&t, FORMAT_ANTHROPIC, native.clone())), None],
        history_rewritten: false,
    };
    let r = req("claude", "claude-opus-5-5", messages);
    let (body, target) = anthropic_session_body(&r, &history);
    assert_eq!(body["messages"][1]["content"], native, "replayed blocks sent unmodified");
    assert!(body_has_replay(&body));
    assert_eq!(target.system_fp, t.system_fp, "system fingerprint unchanged by caching");
    assert_eq!(body["cache_control"]["type"], "ephemeral");
}

// ---------- divergence ----------

fn fp_of(model: &str, system: &str, msgs: &[&str]) -> Fingerprint {
    let v: Vec<Value> = msgs.iter().map(|m| json!({ "role": "user", "content": m })).collect();
    prefix::fingerprint("claude", model, system, &v)
}

#[test]
fn divergence_cases() {
    let base = fp_of("m", "sys", &["a", "b"]);

    let first = compare(None, &base);
    assert_eq!((first.status.as_str(), first.divergence_index), (FIRST, None));

    let append = compare(Some(&base), &fp_of("m", "sys", &["a", "b", "c", "d"]));
    assert_eq!(append.status, STABLE, "plain append is not divergence");
    assert_eq!(append.stable_messages, 2);

    let same = compare(Some(&base), &base.clone());
    assert_eq!(same.status, STABLE);

    let edited = compare(Some(&base), &fp_of("m", "sys", &["a", "B", "c"]));
    assert_eq!(edited.status, DIVERGED);
    assert_eq!(edited.divergence_index, Some(1));
    assert_eq!(edited.reason.as_deref(), Some("message_changed"));
    assert_eq!(edited.stable_messages, 1);

    let first_msg = compare(Some(&base), &fp_of("m", "sys", &["x", "b"]));
    assert_eq!(first_msg.divergence_index, Some(0));

    let system = compare(Some(&base), &fp_of("m", "sys2", &["a", "b", "c"]));
    assert_eq!((system.divergence_index, system.reason.as_deref()), (Some(0), Some("system_changed")));

    let model = compare(Some(&base), &fp_of("m2", "sys", &["a", "b", "c"]));
    assert_eq!(model.reason.as_deref(), Some("model_changed"));

    let shorter = compare(Some(&base), &fp_of("m", "sys", &["a"]));
    assert_eq!(shorter.status, DIVERGED);
    assert_eq!((shorter.divergence_index, shorter.reason.as_deref()), (Some(1), Some("history_shortened")));
}

#[test]
fn hashing_is_unambiguous_and_stores_no_text() {
    // ("ab","c") vs ("a","bc") must not collide.
    assert_ne!(prefix::fingerprint("ab", "c", "", &[]).head, prefix::fingerprint("a", "bc", "", &[]).head);
    let fp = fp_of("m", "top secret system", &["private words"]);
    let dump = format!("{:?}", fp);
    assert!(!dump.contains("secret") && !dump.contains("private"));
    assert!(fp.messages.iter().all(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())));
}

#[test]
fn observe_tracks_each_session_separately() {
    let s1 = format!("prefix-test-{}", uuid::Uuid::new_v4());
    let s2 = format!("prefix-test-{}", uuid::Uuid::new_v4());
    assert_eq!(observe(&s1, fp_of("m", "s", &["a"])).status, FIRST);
    assert_eq!(observe(&s2, fp_of("m", "s", &["z"])).status, FIRST);
    assert_eq!(observe(&s1, fp_of("m", "s", &["a", "b"])).status, STABLE);
    let r = observe(&s1, fp_of("m", "s", &["a", "x", "c"]));
    assert_eq!((r.status.as_str(), r.divergence_index), (DIVERGED, Some(1)));
    assert_eq!(observe(&s2, fp_of("m", "s", &["z", "y"])).status, STABLE);
}

// ---------- redaction before hashing; streaming == non-streaming ----------

const SECRET: &str = "sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd";

#[test]
fn a_known_value_of_no_shape_is_not_sent() {
    let value = ["zzgate-made-up-", "value-4471"].concat();
    crate::sandbox::register_secret_value(&value);
    let raw = req("ollama", "qwen3", vec![msg("user", &format!("the word is {value} today"))]);
    let sent = egress_gate(&raw).unwrap();
    assert!(sent.messages[0].content == "the word is [REDACTED_SECRET] today", "the value was not marked");
}

#[test]
fn fingerprint_is_of_the_redacted_payload() {
    let raw = req("ollama", "qwen3", vec![msg("user", &format!("my key is {}", SECRET))]);
    let plan = plan_local_stream(&raw).unwrap();
    let sent = serde_json::to_string(&plan.messages).unwrap();
    assert!(!sent.contains(SECRET), "secret left the gateway");
    let (redacted_text, n) = crate::egress::redact_secrets_and_pii(&raw.messages[0].content);
    assert!(n >= 1);
    let redacted = req("ollama", "qwen3", vec![msg("user", &redacted_text)]);
    assert_eq!(plan.fingerprint, prefix::fingerprint_openai("ollama", "qwen3", &local_openai_messages(&redacted)));
    assert_ne!(
        plan.fingerprint,
        prefix::fingerprint_openai("ollama", "qwen3", &local_openai_messages(&raw)),
        "hash must not be taken over the raw (unredacted) text"
    );
}

#[tokio::test]
async fn local_paths_send_exactly_one_system_message_identically() {
    // A chat that starts with a system message (e.g. compaction) used to
    // lose the explanation prompt when streamed, and then got two system
    // messages; some local chat templates reject that.
    let compacted = msg("system", "[Compacted Conversation State]");
    let r = req("llamacpp", "qwen3", vec![compacted.clone(), msg("user", "hi")]);
    let plan = plan_local_stream(&r).unwrap();
    let systems = plan.messages.iter().filter(|m| m["role"] == "system").count();
    assert_eq!(systems, 1, "exactly one system message");
    assert_eq!(
        plan.messages[0]["content"],
        format!("{}\n\n[Compacted Conversation State]", explanation_system_prompt("Standard"))
    );
    assert_eq!(plan.messages[1], json!({ "role": "user", "content": "hi" }));
    assert_eq!(plan.messages, local_openai_messages(&r));

    // Non-streamed wire body over loopback is byte-identical to the plan.
    let (ep, server) = loopback(1, json!({ "prompt_tokens": 9, "completion_tokens": 1 })).await;
    let mut lr = r.clone();
    lr.endpoint = Some(ep);
    lr.privacy_class = "local_only".into();
    let vault = SecretVault::with_backend(std::sync::Arc::new(keychain::MemoryFallbackKeychain::default()));
    generate_completion(&lr, &crate::spend::Permit::unmetered_for_test(&lr), &vault, true, 0.0).await.unwrap();
    let sent = server.await.unwrap();
    assert_eq!(bytes(&sent[0]["messages"]), bytes(&Value::Array(plan.messages.clone())));

    // The merged system bytes are the same every turn: the tracker stays stable.
    let sid = format!("prefix-local-{}", uuid::Uuid::new_v4());
    let t2 = req("llamacpp", "qwen3", vec![compacted, msg("user", "hi"), msg("assistant", "hello"), msg("user", "more")]);
    assert_eq!(observe(&sid, plan.fingerprint.clone()).status, FIRST);
    let next = observe(&sid, plan_local_stream(&t2).unwrap().fingerprint);
    assert_eq!((next.status.as_str(), next.stable_messages), (STABLE, 1));

    // Claude keeps its own system string (#64 fingerprints unchanged).
    let c = req("claude", "claude-sonnet-5-5", r.messages.clone());
    assert_eq!(
        anthropic_body(&c, &ReplayHistory::default()).0["system"],
        anthropic_system("Standard", &c.messages)
    );
}
#[test]
fn canary_blocks_the_streaming_plan() {
    let r = req("ollama", "qwen3", vec![msg("user", crate::egress::WORKSPACE_CANARY_TOKEN)]);
    assert!(plan_local_stream(&r).is_err());
}

// ---------- provider usage fixtures ----------

#[test]
fn claude_usage_counts_reads_and_writes_in_input() {
    // Fixture from the Anthropic prompt-caching docs' usage example.
    let u = claude_usage(&json!({
        "input_tokens": 50, "cache_read_input_tokens": 1800,
        "cache_creation_input_tokens": 248, "output_tokens": 503
    }));
    assert_eq!(u.input_total, 50 + 1800 + 248, "cache_creation must be in the total");
    assert_eq!((u.cache_read, u.cache_write, u.uncached()), (1800, 248, 50));
    assert!(u.reported);
    assert_eq!(u.hit_rate(), ((1800.0 / 2098.0) * 1000.0_f64).round() / 1000.0);

    let none = claude_usage(&json!({ "input_tokens": 12, "output_tokens": 3 }));
    assert!(!none.reported, "no cache fields: not reported");
    assert_eq!(none.input_total, 12);
}

#[test]
fn claude_cost_prices_reads_and_writes_per_model() {
    let u = CacheUsage { input_total: 1_000_000 + 2_000_000 + 500_000, cache_read: 2_000_000, cache_write: 500_000, reported: true };
    // Sonnet 5.5: $2 in, $2.50 5m write, $0.10 read, $10 out.
    let (c, src) = claude_cost("claude-sonnet-5-5", &u, 100_000);
    assert_eq!(src, "reported_tokens_official_rate");
    assert!((c - (2.0 + 0.20 + 1.25 + 1.0)).abs() < 1e-9, "got {}", c);
    // Opus 5.5: $4 / $5 / $0.20 / $20.
    let (c, _) = claude_cost("claude-opus-5-5", &u, 100_000);
    assert!((c - (4.0 + 0.40 + 2.5 + 2.0)).abs() < 1e-9, "got {}", c);
    // Haiku 4.5: $1 / $1.25 / $0.10 / $5.
    let (c, _) = claude_cost("claude-haiku-4-5-20251001", &u, 0);
    assert!((c - (1.0 + 0.20 + 0.625)).abs() < 1e-9, "got {}", c);
    // Haiku 5.5 switches tier above 100k prompt tokens.
    assert_eq!(claude_rates("claude-haiku-5-5", 100_000).0.input, 0.10);
    assert_eq!(claude_rates("claude-haiku-5-5", 100_001).0.input, 0.50);
    // Fable 5.2 reads are 0.025x; Fable 5 reads are 0.1x.
    assert_eq!(claude_rates("claude-fable-5-2", 1).0.cache_read, 0.20);
    assert_eq!(claude_rates("claude-fable-5", 1).0.cache_read, 1.0);
    let (_, src) = claude_cost("claude-sonnet-9", &u, 0);
    assert_eq!(src, "estimated_family_rate");
}

#[test]
fn dropping_cache_creation_would_change_cost() {
    // Mutation guard: if writes fell out of the total they would also fall
    // out of the cost.
    let u = claude_usage(&json!({ "input_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 1_000_000 }));
    let (c, _) = claude_cost("claude-sonnet-5-5", &u, 0);
    assert!((c - 2.5).abs() < 1e-9, "1M 5-minute writes on Sonnet 5.5 cost $2.50, got {}", c);
}

#[test]
fn openai_and_openrouter_usage() {
    let openai = openai_compat_usage(&json!({ "prompt_tokens": 2000, "prompt_tokens_details": { "cached_tokens": 1536 } }), 0);
    assert_eq!((openai.input_total, openai.cache_read, openai.cache_write, openai.reported), (2000, 1536, 0, true));

    let or = openai_compat_usage(&json!({
        "prompt_tokens": 3000, "completion_tokens": 10, "cost": 0.0123,
        "prompt_tokens_details": { "cached_tokens": 1000, "cache_write_tokens": 1500 }
    }), 0);
    assert_eq!((or.input_total, or.cache_read, or.cache_write, or.uncached()), (3000, 1000, 1500, 500));
}

#[test]
fn deepseek_usage_and_price() {
    let u = openai_compat_usage(&json!({
        "prompt_tokens": 1000, "prompt_cache_hit_tokens": 800, "prompt_cache_miss_tokens": 200
    }), 0);
    assert_eq!((u.input_total, u.cache_read, u.reported), (1000, 800, true));
    use chrono::TimeZone;
    let off_peak = chrono::Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap(); // Saturday
    let peak = chrono::Utc.with_ymd_and_hms(2026, 12, 21, 7, 0, 0).unwrap(); // Monday 07:00
    let r = deepseek_rates("deepseek-flash", off_peak).unwrap();
    assert_eq!((r.cache_read, r.input, r.output), (0.003, 0.15, 0.6));
    let r = deepseek_rates("deepseek-v4-pro", peak).unwrap();
    assert_eq!((r.cache_read, r.input, r.output), (0.044, 1.32, 3.96));
    assert!(deepseek_rates("deepseek-chat", peak).is_none());
}

#[test]
fn gemini_and_unreported_usage() {
    let g = gemini_usage(&json!({ "promptTokenCount": 900, "cachedContentTokenCount": 600 }));
    assert_eq!((g.input_total, g.cache_read, g.reported), (900, 600, true));
    let g0 = gemini_usage(&json!({ "promptTokenCount": 900 }));
    assert_eq!((g0.cache_read, g0.reported), (0, true));
    // llama.cpp / Ollama without prompt_tokens_details: not reported.
    let local = openai_compat_usage(&json!({ "prompt_tokens": 40, "completion_tokens": 5 }), 0);
    assert!(!local.reported);
    assert_eq!(local.hit_rate(), 0.0);
}

#[tokio::test]
async fn builtin_engine_no_longer_invents_cache_hits() {
    let vault = SecretVault::with_backend(std::sync::Arc::new(keychain::MemoryFallbackKeychain::default()));
    let r = req("local_builtin", "diag", turn2());
    let resp = generate_completion(&r, &crate::spend::Permit::unmetered_for_test(&r), &vault, true, 0.0).await.unwrap();
    assert_eq!(resp.metrics.cached_tokens, 0);
    assert_eq!(resp.metrics.cache_hit_rate, 0.0);
    assert!(!resp.metrics.cache_reported);
    assert!(resp.metrics.prefix.is_none(), "one-shot calls have no prefix report");
}

// ---------- end to end over loopback ----------

/// Serve `n` chat-completions requests; return the request bodies.
async fn loopback(n: usize, usage: Value) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = json!({ "choices": [ { "message": { "content": "ok" } } ], "usage": usage }).to_string();
    let h = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..n {
            let (mut sock, _) = crate::providers::model_origin::tests::accept_chat(&listener).await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let k = sock.read(&mut chunk).await.unwrap();
                if k == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..k]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(split) = text.find("\r\n\r\n") {
                    let len = text[..split]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        seen.push(serde_json::from_slice(&buf[split + 4..split + 4 + len]).unwrap());
                        break;
                    }
                }
            }
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
        seen
    });
    (format!("http://{}/v1", addr), h)
}

#[tokio::test]
async fn session_turns_report_prefix_and_send_byte_identical_prefix() {
    let (ep, server) = loopback(3, json!({ "prompt_tokens": 50, "completion_tokens": 1, "prompt_tokens_details": { "cached_tokens": 32 } })).await;
    let vault = SecretVault::with_backend(std::sync::Arc::new(keychain::MemoryFallbackKeychain::default()));
    let sid = format!("prefix-e2e-{}", uuid::Uuid::new_v4());
    let mk = |m: Vec<ChatMessage>| {
        let mut r = req("ollama", "qwen3", m);
        r.endpoint = Some(ep.clone());
        r.privacy_class = "local_only".into();
        r
    };
    let h = ReplayHistory::default();
    let send = |r: GenerationRequest| {
        let (sid, h, vault) = (sid.clone(), h.clone(), vault.clone());
        async move {
            let permit = crate::spend::Permit::unmetered_for_test(&r);
            generate_session_completion(&sid, &r, &permit, &h, &vault, true, 0.0).await.unwrap()
        }
    };
    let a = send(mk(turn1())).await;
    let b = send(mk(turn2())).await;
    let mut edited = turn2();
    edited[1].content = "four".into();
    let c = send(mk(edited)).await;

    let pa = a.response.metrics.prefix.clone().unwrap();
    let pb = b.response.metrics.prefix.clone().unwrap();
    let pc = c.response.metrics.prefix.clone().unwrap();
    assert_eq!(pa.status, FIRST);
    assert_eq!((pb.status.as_str(), pb.stable_messages), (STABLE, 1));
    assert_eq!((pc.status.as_str(), pc.divergence_index, pc.reason.as_deref()), (DIVERGED, Some(1), Some("message_changed")));

    let m = &b.response.metrics;
    assert_eq!((m.input_tokens, m.cached_tokens, m.cache_reported), (50, 32, true));
    let fields = crate::db::UsageCacheFields::from_metrics(&c.response.metrics);
    assert_eq!(fields.prefix_status.as_deref(), Some(DIVERGED));
    assert_eq!(fields.prefix_divergence_index, Some(1));

    let bodies = server.await.unwrap();
    let (m1, m2) = (bodies[0]["messages"].as_array().unwrap(), bodies[1]["messages"].as_array().unwrap());
    for (i, x) in m1.iter().enumerate() {
        assert_eq!(bytes(x), bytes(&m2[i]), "wire message {} changed between turns", i);
    }
}

#[tokio::test]
async fn local_only_still_blocks_session_calls_to_apis() {
    let vault = SecretVault::with_backend(std::sync::Arc::new(keychain::MemoryFallbackKeychain::default()));
    let mut r = req("claude", "claude-sonnet-5-5", turn1());
    r.privacy_class = "local_only".into();
    let err = generate_session_completion("s", &r, &crate::spend::Permit::unmetered_for_test(&r), &ReplayHistory::default(), &vault, true, 0.0)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Local Only"));
}

// ---------- A request without TOOL's own system prompt (#42) ----------

/// A system message of the request first, as a skill's text is sent.
fn with_skill() -> Vec<ChatMessage> {
    vec![msg("system", "skill text"), msg("user", "what is 2+2?")]
}

fn at_level(level: &str, messages: Vec<ChatMessage>) -> GenerationRequest {
    let mut r = req("llamacpp", "m", messages);
    r.explanation_level = level.into();
    r
}

#[test]
fn every_other_level_sends_the_same_bytes_as_before() {
    let history = ReplayHistory::default();
    for level in ["Simple", "Standard", "Technical", "Expert", "Eval", "", "no-tool-prompt"] {
        let r = at_level(level, with_skill());
        let prompt = explanation_system_prompt(level);
        let joined = format!("{prompt}\n\nskill text");
        let user = json!({ "role": "user", "content": "what is 2+2?" });
        let openai = json!([{ "role": "system", "content": prompt }, { "role": "system", "content": "skill text" }, user]);
        assert_eq!(bytes(&json!(openai_messages(&r))), bytes(&openai), "{level}");
        let local = json!([{ "role": "system", "content": joined }, user]);
        assert_eq!(bytes(&json!(local_openai_messages(&r))), bytes(&local), "{level}");
        let claude = json!({ "model": "m", "max_tokens": effective_max_tokens(&r), "system": joined, "messages": [user] });
        assert_eq!(bytes(&anthropic_body(&r, &history).0), bytes(&claude), "{level}");
        let gemini = json!({
            "systemInstruction": { "parts": [{ "text": joined }] },
            "contents": [{ "role": "user", "parts": [{ "text": "what is 2+2?" }] }],
            "generationConfig": { "maxOutputTokens": effective_max_tokens(&r) }
        });
        assert_eq!(bytes(&gemini_body(&r).0), bytes(&gemini), "{level}");
    }
}

#[test]
fn without_tools_prompt_only_the_request_own_messages_are_sent() {
    let history = ReplayHistory::default();
    let off = no_tool_prompt_level();
    let r = at_level(off, with_skill());
    let own = json!([{ "role": "system", "content": "skill text" }, { "role": "user", "content": "what is 2+2?" }]);
    assert_eq!(json!(openai_messages(&r)), own);
    assert_eq!(json!(local_openai_messages(&r)), own);
    assert_eq!(anthropic_body(&r, &history).0["system"], "skill text");
    assert_eq!(gemini_body(&r).0["systemInstruction"]["parts"][0]["text"], "skill text");

    // With no system message of its own there is none at all, not an empty one.
    let r = at_level(off, turn1());
    let alone = json!([{ "role": "user", "content": "what is 2+2?" }]);
    assert_eq!(json!(openai_messages(&r)), alone);
    assert_eq!(json!(local_openai_messages(&r)), alone);
    assert!(anthropic_body(&r, &history).0.get("system").is_none());
    assert!(gemini_body(&r).0.get("systemInstruction").is_none());

    // The bound the spending reserve uses follows what is sent.
    for provider in ["llamacpp", "claude", "openai"] {
        let mut with = at_level("Eval", turn1());
        with.provider = provider.into();
        let mut without = with.clone();
        without.explanation_level = off.into();
        assert!(input_token_bound(&without, &history) < input_token_bound(&with, &history), "{provider}");
    }
}
