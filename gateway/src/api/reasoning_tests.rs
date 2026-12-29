//! End-to-end reasoning privacy/replay tests (#64). Loopback only.
use super::*;
use crate::providers::replay::{self, ReplayHistory};
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const TOKEN: &str = "test-token-0123456789abcdef0123456789";

fn test_state(dir: &std::path::Path) -> AppState {
    let mut cfg = GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("test.db");
    cfg.auth_token = TOKEN.into();
    AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        config: cfg,
        vault: SecretVault::default(),
        warm_pool: WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: FleetState::default(),
        agents: AgentState::default(),
        messaging: MessagingState::default(),
        blackboard: BlackboardState::default(),
        offline: OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        inbox: crate::inbox::InboxState::open(&dir.join("test.db"), TOKEN).unwrap(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    }
}

fn authed(method: &str, uri: &str, body: Option<serde_json::Value>) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {}", TOKEN))
        .header("content-type", "application/json");
    b.body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty)).unwrap()
}

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, String) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// Local OpenAI-compatible streaming engine: connection i streams
/// `turns[i]` as separate chunks and records the request it received.
async fn fake_engine(turns: Vec<Vec<&'static str>>) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    tokio::spawn(async move {
        for chunks in turns {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let mut req = Vec::new();
            let mut buf = vec![0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let s = String::from_utf8_lossy(&req).to_string();
                if let Some(h) = s.find("\r\n\r\n") {
                    let len = s[..h]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if req.len() >= h + 4 + len {
                        break;
                    }
                }
            }
            seen_bg.lock().unwrap().push(String::from_utf8_lossy(&req).to_string());
            let chunk = |s: &str| format!("{:x}\r\n{}\r\n", s.len(), s);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                .await;
            for c in chunks {
                let frame = format!("data: {}\n\n", serde_json::json!({ "choices": [ { "delta": { "content": c } } ] }));
                let _ = sock.write_all(chunk(&frame).as_bytes()).await;
                let _ = sock.flush().await;
            }
            let _ = sock.write_all(chunk("data: [DONE]\n\n").as_bytes()).await;
            let _ = sock.write_all(b"0\r\n\r\n").await;
            let _ = sock.flush().await;
        }
    });
    (addr, seen)
}

fn sse_deltas(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .split("\n\n")
        .filter(|b| b.lines().any(|l| l.trim() == "event: delta" || l.trim() == "event:delta"))
        .filter_map(|b| b.lines().find_map(|l| l.strip_prefix("data:")))
        .filter_map(|d| serde_json::from_str::<serde_json::Value>(d.trim()).ok())
        .map(|v| v["delta"].as_str().unwrap_or("").to_string())
        .collect()
}

async fn stream_turn(app: &Router, sid: &str, addr: std::net::SocketAddr, text: &str) -> String {
    let (status, body) = call(
        app,
        authed(
            "POST",
            &format!("/api/sessions/{}/messages/stream", sid),
            Some(serde_json::json!({
                "text": text,
                "provider": "ollama",
                "model_id": "qwen3",
                "endpoint": format!("http://{}", addr),
                "privacy_class": "local_only"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body
}

/// Loopback, Local Only: split <think> tags are never shown, stored as
/// text, returned by events GET, or sent on the second turn.
#[tokio::test]
async fn local_stream_think_hidden_stored_apart_and_not_resent() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let (addr, seen) = fake_engine(vec![
        vec!["<thi", "nk>SECRET-PLAN-42 ", "and more</th", "ink>\n\nHel", "lo"],
        vec!["second"],
        vec!["Use `<thi", "nk>` to open and `</th", "ink>` to close.\n```\n", "<think>\nstep\n</think>\n```"],
        vec!["fourth"],
    ])
    .await;

    let (_, sess) = call(
        &app,
        authed(
            "POST",
            "/api/sessions",
            Some(serde_json::json!({ "title": "r", "provider": "ollama", "model_id": "qwen3", "privacy_class": "local_only" })),
        ),
    )
    .await;
    let sid = serde_json::from_str::<serde_json::Value>(&sess).unwrap()["id"].as_str().unwrap().to_string();

    let sse = stream_turn(&app, &sid, addr, "first").await;
    assert_eq!(sse_deltas(&sse), "Hello");
    assert!(!sse.contains("SECRET-PLAN-42") && !sse.contains("think>"), "SSE leaked reasoning: {}", sse);

    let (_, events) = call(&app, authed("GET", &format!("/api/sessions/{}/events", sid), None)).await;
    assert!(!events.contains("SECRET-PLAN-42"), "events GET leaked reasoning");
    let evs: Vec<serde_json::Value> = serde_json::from_str(&events).unwrap();
    let assistant = evs.iter().find(|e| e["actor_kind"] == "assistant").unwrap();
    assert_eq!(assistant["payload"]["text"], "Hello");
    assert_eq!(assistant["payload"]["has_reasoning"], true);

    let stored = db.list_event_reasoning(&sid).unwrap();
    let rec: replay::ReasoningRecord =
        serde_json::from_value(stored.get(assistant["id"].as_str().unwrap()).unwrap().clone()).unwrap();
    assert_eq!(rec.format, replay::FORMAT_THINK_TAGS);
    assert!(rec.local_only);
    assert!(rec.native["text"].as_str().unwrap().contains("SECRET-PLAN-42"));

    let _ = stream_turn(&app, &sid, addr, "second question").await;
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[1].contains("Hello") && reqs[1].contains("second question"));
    assert!(!reqs[1].contains("SECRET-PLAN-42") && !reqs[1].contains("think>"), "second turn resent reasoning");

    // An answer that talks about the tags (prose + code), split mid-tag:
    // shown, stored and resent exactly, nothing treated as reasoning.
    let about = "Use `<think>` to open and `</think>` to close.\n```\n<think>\nstep\n</think>\n```";
    let sse3 = stream_turn(&app, &sid, addr, "third").await;
    assert_eq!(sse_deltas(&sse3), about, "stream dropped answer text");
    let texts: Vec<String> = db
        .list_events_since(&sid, 0)
        .unwrap()
        .into_iter()
        .filter(|e| e.actor_kind == "assistant")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(texts.last().unwrap(), about, "stored text differs from what was streamed");
    let _ = stream_turn(&app, &sid, addr, "fourth").await;
    let reqs = seen.lock().unwrap().clone();
    assert!(reqs[3].contains("step") && reqs[3].contains("to close."), "answer text not resent");

    // Session tree / branch payloads never carry it either.
    let (_, branch) = call(&app, authed("POST", &format!("/api/sessions/{}/branch", sid), Some(serde_json::json!({})))).await;
    assert!(!branch.contains("SECRET-PLAN-42"));
}

fn claude_record(db: &Database, sid: &str, level: &str, messages: &[crate::providers::ChatMessage]) -> replay::ReasoningRecord {
    let _ = db;
    let req = GenerationRequest {
        provider: "claude".into(),
        model_id: "claude-opus-5-5".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: level.into(),
        messages: messages.to_vec(),
        temperature: 0.4,
        max_tokens: 64,
        context_limit: 16384,
    };
    let _ = sid;
    let t = replay::target_for(&req, &replay::anthropic_system(level, messages));
    replay::record(
        &t,
        replay::FORMAT_ANTHROPIC,
        serde_json::json!([
            { "type": "thinking", "thinking": "private steps", "signature": "SIG-abc123" },
            { "type": "text", "text": "Four." }
        ]),
    )
}

fn second_turn_body(db: &Database, sid: &str, level: &str) -> (serde_json::Value, ReplayHistory) {
    let (messages, _, _, history) = crate::runtime::compile_context_for_replay(db, sid, 16384, 0.75, false).unwrap();
    let req = GenerationRequest {
        provider: "claude".into(),
        model_id: "claude-opus-5-5".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: level.into(),
        messages,
        temperature: 0.4,
        max_tokens: 64,
        context_limit: 16384,
    };
    (crate::providers::anthropic_body(&req, &history).0, history)
}

/// Second-turn capture for Claude from the real event store: replayed on an
/// exact match; gone after a system-prompt change, compaction, or branch.
#[tokio::test]
async fn claude_second_turn_replay_from_store_and_drop_rules() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sess = db.create_session("c", "api_ok", "claude-opus-5-5", "claude", "Auto", "Standard", "native").unwrap();
    let sid = sess.id.clone();

    db.append_event(&sid, "user", "owner", "message", serde_json::json!({ "text": "2+2?" }), false).unwrap();
    let first_ctx = vec![crate::providers::ChatMessage { role: "user".into(), content: "2+2?".into() }];
    let rec = claude_record(&db, &sid, "Standard", &first_ctx);
    let resp = crate::providers::GenerationResponse {
        text: "Four.".into(),
        metrics: serde_json::from_value(serde_json::json!({
            "input_tokens": 1, "output_tokens": 1, "cached_tokens": 0, "ttft_ms": 0.0, "ttft_source": "estimated",
            "cold_load_ms": 0.0, "tok_per_sec": 0.0, "cache_hit_rate": 0.0, "context_used": 2, "context_limit": 16384,
            "est_cost_usd": 0.0, "cost_source": "estimated", "residency": "Third-party API", "warm_start": true
        }))
        .unwrap(),
        model_used: "claude-opus-5-5".into(),
        provider_used: "claude".into(),
    };
    let added = crate::runtime::small_window::Added::measure("", &[], None, &Default::default());
    append_assistant_event(&db, &sid, &resp, Some(&rec), None, &added).unwrap();
    db.append_event(&sid, "user", "owner", "message", serde_json::json!({ "text": "and 3+3?" }), false).unwrap();

    // Exact match: blocks go back exactly as returned.
    let (body, _) = second_turn_body(&db, &sid, "Standard");
    assert_eq!(body["messages"][1]["content"], rec.native);
    // Transcript read paths never see it.
    let (_, events) = call(&app, authed("GET", &format!("/api/sessions/{}/events", sid), None)).await;
    assert!(!events.contains("private steps") && !events.contains("SIG-abc123"));

    // System prompt change.
    let (body, _) = second_turn_body(&db, &sid, "Expert");
    assert!(!body.to_string().contains("SIG-abc123"));

    // Branch (reasoning is not copied).
    let (_, b) = call(&app, authed("POST", &format!("/api/sessions/{}/branch", sid), Some(serde_json::json!({})))).await;
    let bid = serde_json::from_str::<serde_json::Value>(&b).unwrap()["branch_id"].as_str().unwrap().to_string();
    let (body, _) = second_turn_body(&db, &bid, "Standard");
    assert!(!body.to_string().contains("SIG-abc123"));

    // Compaction.
    for i in 0..3 {
        db.append_event(&sid, "user", "owner", "message", serde_json::json!({ "text": format!("more {}", i) }), false).unwrap();
    }
    let (st, _) = call(&app, authed("POST", &format!("/api/sessions/{}/compact", sid), None)).await;
    assert_eq!(st, StatusCode::OK);
    let (body, history) = second_turn_body(&db, &sid, "Standard");
    assert!(history.history_rewritten);
    assert!(!body.to_string().contains("SIG-abc123"));
}

/// Branching a compacted chat keeps the compaction: the branch sends the
/// summary, not the summary plus every original message.
#[tokio::test]
async fn branch_of_compacted_chat_keeps_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sess = db.create_session("c", "api_ok", "m", "local_builtin", "Auto", "Standard", "native").unwrap();
    for i in 0..8 {
        let kind = if i % 2 == 0 { "user" } else { "assistant" };
        db.append_event(&sess.id, kind, "x", "message", serde_json::json!({ "text": format!("ORIGINAL-{}", i) }), false).unwrap();
    }
    let (st, _) = call(&app, authed("POST", &format!("/api/sessions/{}/compact", sess.id), None)).await;
    assert_eq!(st, StatusCode::OK);
    let (parent_msgs, ..) = crate::runtime::compile_context_for_replay(&db, &sess.id, 16384, 0.75, false).unwrap();

    let (_, b) = call(&app, authed("POST", &format!("/api/sessions/{}/branch", sess.id), Some(serde_json::json!({})))).await;
    let bid = serde_json::from_str::<serde_json::Value>(&b).unwrap()["branch_id"].as_str().unwrap().to_string();
    let (branch_msgs, _, _, history) = crate::runtime::compile_context_for_replay(&db, &bid, 16384, 0.75, false).unwrap();
    let texts = |m: &[crate::providers::ChatMessage]| m.iter().map(|x| x.content.clone()).collect::<Vec<_>>();
    assert_eq!(texts(&branch_msgs), texts(&parent_msgs), "branch must resend exactly what the parent would");
    assert!(!texts(&branch_msgs).contains(&"ORIGINAL-0".to_string()));
    assert!(history.history_rewritten);
}

/// Forking a compacted chat before its summary: the summary is not copied,
/// so the copied turns must stay as originals (not silently compacted away).
#[tokio::test]
async fn early_fork_of_compacted_chat_keeps_original_turns() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sess = db.create_session("c", "api_ok", "m", "local_builtin", "Auto", "Standard", "native").unwrap();
    for i in 0..8 {
        let kind = if i % 2 == 0 { "user" } else { "assistant" };
        db.append_event(&sess.id, kind, "x", "message", serde_json::json!({ "text": format!("ORIGINAL-{}", i) }), false).unwrap();
    }
    let (st, _) = call(&app, authed("POST", &format!("/api/sessions/{}/compact", sess.id), None)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(db.list_events_since(&sess.id, 0).unwrap()[0].compacted, "precondition: parent turns compacted");

    let (_, b) = call(
        &app,
        authed("POST", &format!("/api/sessions/{}/branch", sess.id), Some(serde_json::json!({ "fork_at_event_index": 3 }))),
    )
    .await;
    let bid = serde_json::from_str::<serde_json::Value>(&b).unwrap()["branch_id"].as_str().unwrap().to_string();
    let (msgs, ..) = crate::runtime::compile_context_for_replay(&db, &bid, 16384, 0.75, false).unwrap();
    let texts: Vec<String> = msgs.iter().map(|m| m.content.clone()).collect();
    assert_eq!(texts, vec!["ORIGINAL-0", "ORIGINAL-1", "ORIGINAL-2"], "early fork lost history");
}

#[tokio::test]
async fn engine_status_no_longer_claims_interleaved_thinking() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(test_state(dir.path()));
    let (_, body) = call(&app, authed("GET", "/api/harness/engine", None)).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["reasoning_replay"]["replayed_to"], serde_json::json!(["claude"]));
    // No fixed list of features that are said to be active.
    assert!(v.get("optimizations").is_none(), "{v}");
    assert!(v["core_tools"].is_array() && v["quota_reserve_status"].is_object(), "{v}");
}

#[tokio::test]
async fn the_audit_route_reads_the_gateway_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = test_state(dir.path());
    state.config.host = "0.0.0.0".into();
    state.config.telemetry_enabled = true;
    let app = build_router(state);
    let (status, body) = call(&app, authed("GET", "/api/hardening/audit", None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["checks"][0]["status"], "failed", "{v}");
    assert_eq!(v["checks"][1]["status"], "failed", "{v}");
    assert_eq!(v["passed"], false, "{v}");
}

#[tokio::test]
async fn removed_routes_are_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(test_state(dir.path()));
    for uri in ["/api/catalog/v2", "/api/autotune", "/api/packages", "/api/inference/spec-pairs"] {
        let (status, body) = call(&app, authed("GET", uri, None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    // A POST can be answered 405 by the file server behind the API, when
    // the built page is there. No handler takes it either way.
    for uri in ["/api/inference/spec-pairs/validate", "/api/inference/spec-pairs/metrics"] {
        let (status, body) = call(&app, authed("POST", uri, Some(serde_json::json!({})))).await;
        assert!(matches!(status, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED), "{uri}: {status} {body}");
    }
    // The same requests do reach a route that stayed.
    let (status, _) = call(&app, authed("GET", "/api/hardening/audit", None)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, authed("GET", "/api/host/state", None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("active_optimizations"), "{body}");
}
