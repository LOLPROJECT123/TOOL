//! Context offload + reversible compaction over HTTP (#34). Loopback only:
//! the "model" is a local mock engine; no real provider is called.
use super::*;
use crate::runtime::offload;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const TOKEN: &str = "test-token-0123456789abcdef0123456789";
const SECRET: &str = "sk-ant-api03-CTXFIXTURExSECRETx0123456789abcdef";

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

fn req(method: &str, uri: &str, token: &str, body: Option<serde_json::Value>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {}", token))
        .header("content-type", "application/json")
        .body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty))
        .unwrap()
}

async fn call(app: &Router, r: Request<Body>) -> (StatusCode, serde_json::Value) {
    let res = app.clone().oneshot(r).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn big_output() -> String {
    let mut s = format!("{SECRET} first line\n");
    for i in 0..400 {
        s.push_str(&format!("row {i} MIDDLEMARKER payload payload payload\n"));
    }
    s.push_str("last line DONE");
    s
}

fn seed(db: &Database, n: usize) -> String {
    let s = db.create_session("ctx", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    for i in 0..n {
        let kind = if i % 2 == 0 { "user" } else { "assistant" };
        db.append_event(&s.id, kind, "x", "message", serde_json::json!({ "text": format!("turn {i}") }), false).unwrap();
    }
    s.id
}

fn agent_token(db: &Database, session_id: &str) -> String {
    crate::principal::issue_agent(
        db,
        &crate::principal::IssueAgent {
            agent_id: "helper".into(),
            session_id: session_id.into(),
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap()
    .1
}

/// Local OpenAI-compatible streaming engine that records each request.
async fn mock_engine(turns: usize) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    tokio::spawn(async move {
        for _ in 0..turns {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 65536];
            loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let s = String::from_utf8_lossy(&buf).to_string();
                if let Some(h) = s.find("\r\n\r\n") {
                    let len = s[..h]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if buf.len() >= h + 4 + len {
                        break;
                    }
                }
            }
            seen_bg.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
            let frame = format!("data: {}\n\n", serde_json::json!({ "choices": [ { "delta": { "content": "ok" } } ] }));
            let body = format!("{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n", frame.len(), frame, 14, "data: [DONE]\n\n");
            let _ = sock
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{body}").as_bytes())
                .await;
            let _ = sock.flush().await;
        }
    });
    (addr, seen)
}

/// End to end: an oversized tool output reaches the (mock) model as a
/// pointer, never in full and never with the fixture secret.
#[tokio::test]
async fn chat_turn_sends_pointer_not_the_tool_output() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 2);
    let ev = db
        .append_event(&sid, "tool", "bash", "tool_output", serde_json::json!({ "tool": "bash", "text": big_output() }), false)
        .unwrap();
    let (addr, seen) = mock_engine(1).await;
    let (st, _) = call(
        &app,
        req(
            "POST",
            &format!("/api/sessions/{sid}/messages/stream"),
            TOKEN,
            Some(serde_json::json!({
                "text": "what did the tool say?",
                "provider": "ollama",
                "model_id": "qwen3",
                "endpoint": format!("http://{addr}"),
                "privacy_class": "local_only"
            })),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    for _ in 0..200 {
        if !seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let sent = seen.lock().unwrap().first().cloned().expect("the mock engine got no request");
    let blob = db.with_conn(|c| Ok(c.query_row("SELECT id FROM context_blobs WHERE event_id = ?1", rusqlite::params![ev.id], |r| r.get::<_, String>(0))?)).unwrap();
    assert!(sent.contains("Tool output stored outside the prompt"), "no pointer in the request");
    assert!(sent.contains(&blob), "pointer does not name the blob");
    assert!(sent.matches("MIDDLEMARKER").count() < 50, "the full tool output was sent");
    assert!(!sent.contains(SECRET), "the fixture secret was sent");
    assert!(sent.contains("what did the tool say?"));

    // The owner can expand it, hash-verified.
    let (st, body) = call(&app, req("GET", &format!("/api/context/blobs/{blob}"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["verified"], true);
    assert_eq!(body["payload"]["text"], big_output());
}

#[tokio::test]
async fn compact_and_put_back_over_http_owner_only() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 10);
    let agent = agent_token(&db, &sid);

    // Agents: no compact, no undo, no blob read (not on the agent allowlist).
    let (st, _) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), &agent, None)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, Some(serde_json::json!({ "context_limit": 0 })))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, Some(serde_json::json!({ "limit": 5 })))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "unknown fields are refused");
    let (st, _) = call(&app, req("POST", "/api/sessions/nope/compact", TOKEN, None)).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, body) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, Some(serde_json::json!({ "context_limit": 4096 })))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let snap = body["compaction"]["snapshot_id"].as_str().unwrap().to_string();
    assert_eq!(body["compaction"]["events_compacted"], 6);
    let blob = body["compaction"]["blob_ids"][0].as_str().unwrap().to_string();

    let (st, _) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), &agent, None)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(&app, req("GET", &format!("/api/context/blobs/{blob}"), &agent, None)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(db.list_events_since(&sid, 0).unwrap()[0].compacted, "an agent request changed the log");

    // Tamper with one blob: 409, nothing changes.
    db.with_conn(|c| {
        c.execute_batch("DROP TRIGGER context_blobs_no_update;")?;
        c.execute("UPDATE context_blobs SET body = CAST('{}' AS BLOB) WHERE id = ?1", rusqlite::params![blob])?;
        Ok(())
    })
    .unwrap();
    let (st, body) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "blob_hash_mismatch");
    let (st, _) = call(&app, req("GET", &format!("/api/context/blobs/{blob}"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let evs = db.list_events_since(&sid, 0).unwrap();
    assert!(evs[0].compacted);
    assert!(evs.iter().any(|e| e.event_type == "compaction_summary" && !e.compacted), "summary must stay active");

    let (st, _) = call(&app, req("POST", "/api/compaction/nope/undo", TOKEN, None)).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn put_back_restores_and_is_idempotent() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 10);
    let (_, body) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, None)).await;
    let snap = body["compaction"]["snapshot_id"].as_str().unwrap().to_string();
    let (st, body) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["restored"]["events_restored"], 6);
    assert_eq!(body["restored"]["blobs_verified"], 6);
    let (st, body) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["restored"]["already_restored"], true);
    let evs = db.list_events_since(&sid, 0).unwrap();
    assert!(evs.iter().filter(|e| e.event_type == "message").all(|e| !e.compacted));
}

/// A branch made after "Put back" sends the originals, not the retired summary.
#[tokio::test]
async fn branch_after_put_back_matches_parent() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 10);
    let (_, body) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, None)).await;
    let snap = body["compaction"]["snapshot_id"].as_str().unwrap().to_string();
    let (st, _) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, b) = call(&app, req("POST", &format!("/api/sessions/{sid}/branch"), TOKEN, Some(serde_json::json!({})))).await;
    let bid = b["branch_id"].as_str().unwrap().to_string();
    let texts = |s: &str| {
        crate::runtime::compile_context_for_replay(&db, s, 16384, 0.75, false)
            .unwrap()
            .0
            .into_iter()
            .map(|m| m.content)
            .collect::<Vec<_>>()
    };
    let parent = texts(&sid);
    assert_eq!(parent.len(), 10);
    assert_eq!(texts(&bid), parent);
}

/// "Put back" on a branch's copied summary is refused (409), so it never
/// silently restores the parent chat.
#[tokio::test]
async fn put_back_from_a_branch_is_refused_not_applied_to_the_parent() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 10);
    let (_, body) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, None)).await;
    let snap = body["compaction"]["snapshot_id"].as_str().unwrap().to_string();
    let (_, b) = call(&app, req("POST", &format!("/api/sessions/{sid}/branch"), TOKEN, Some(serde_json::json!({})))).await;
    let bid = b["branch_id"].as_str().unwrap().to_string();
    let (st, body) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, Some(serde_json::json!({ "session_id": bid })))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["code"], "other_chat");
    assert!(db.list_events_since(&sid, 0).unwrap()[0].compacted, "the parent chat was changed");
    let (st, _) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, Some(serde_json::json!({ "session_id": sid })))).await;
    assert_eq!(st, StatusCode::OK);
}

/// The handler's own scope check (behind the middleware): an agent principal
/// reads only blobs of its own chat.
#[tokio::test]
async fn blob_handler_scopes_agents_to_their_own_chat() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let mine = seed(&db, 0);
    let other = seed(&db, 0);
    db.append_event(&mine, "tool", "bash", "tool_output", serde_json::json!({ "tool": "bash", "text": big_output() }), false).unwrap();
    let evs = db.list_events_since(&mine, 0).unwrap();
    offload::offload_oversized(&db, &mine, &evs, offload::DEFAULT_SESSION_BLOB_CAP_BYTES);
    let blob = db.with_conn(|c| Ok(c.query_row("SELECT id FROM context_blobs", [], |r| r.get::<_, String>(0))?)).unwrap();

    let as_principal = |p: crate::principal::Principal| {
        Router::new().merge(context::routes()).with_state(state.clone()).layer(axum::Extension(p))
    };
    let get = |app: Router| {
        let blob = blob.clone();
        async move {
            app.oneshot(Request::builder().uri(format!("/context/blobs/{blob}")).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
        }
    };
    use crate::runtime::offload::tests::{agent, owner};
    assert_eq!(get(as_principal(owner())).await, StatusCode::OK);
    assert_eq!(get(as_principal(agent(&mine))).await, StatusCode::OK);
    assert_eq!(get(as_principal(agent(&other))).await, StatusCode::FORBIDDEN);
    // Undo through the handler with an agent principal: refused by restore itself.
    let app = as_principal(agent(&mine));
    let st = app
        .oneshot(Request::builder().method("POST").uri("/compaction/x/undo").body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn edit_summary_http_happy_path_redaction_and_undo() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 10);

    let (st, body) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let snap = body["compaction"]["snapshot_id"].as_str().unwrap().to_string();

    let (st, body) = call(
        &app,
        req(
            "PUT",
            &format!("/api/compaction/{snap}/summary"),
            TOKEN,
            Some(serde_json::json!({
                "summary": format!("Summary line with {SECRET}\nSecond line"),
                "session_id": sid,
            })),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["edited"], true);
    assert_eq!(body["redacted"], true);
    assert_eq!(body["snapshot_id"], snap);
    assert_eq!(body["session_id"], sid);
    let edited_text = body["text"].as_str().unwrap();
    assert!(!edited_text.contains(SECRET));
    assert!(edited_text.contains("[REDACTED_SECRET]"));
    let first_ev_id = body["summary_event_id"].as_str().unwrap().to_string();

    // Second edit supersedes the first summary event.
    let (st, body) = call(
        &app,
        req(
            "PUT",
            &format!("/api/compaction/{snap}/summary"),
            TOKEN,
            Some(serde_json::json!({ "summary": "Updated summary text" })),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["redacted"], false);
    assert_ne!(body["summary_event_id"].as_str().unwrap(), first_ev_id);

    let replay_texts: Vec<String> = crate::runtime::compile_context_for_replay(&db, &sid, 16384, 0.75, false)
        .unwrap()
        .0
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert!(replay_texts.iter().any(|t| t.contains("Updated summary text")), "{replay_texts:?}");

    // Undo still verifies the hash chain and restores originals byte-for-byte.
    let (st, body) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["restored"]["events_restored"], 6);
    let restored: Vec<String> = crate::runtime::compile_context_for_replay(&db, &sid, 16384, 0.75, false)
        .unwrap()
        .0
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert_eq!(restored.len(), 10);
    assert_eq!(restored[0], "turn 0");
    assert_eq!(restored[9], "turn 9");
}

#[tokio::test]
async fn edit_summary_http_auth_validation_and_conflicts() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = test_state(dir.path());
    let db = state.db.clone();
    let app = build_router(state);
    let sid = seed(&db, 10);
    let agent = agent_token(&db, &sid);

    let (_, body) = call(&app, req("POST", &format!("/api/sessions/{sid}/compact"), TOKEN, None)).await;
    let snap = body["compaction"]["snapshot_id"].as_str().unwrap().to_string();

    // Agent token rejected with 403.
    let (st, _) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), &agent, Some(serde_json::json!({ "summary": "nope" })))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Empty / whitespace rejected with 400.
    let (st, body) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), TOKEN, Some(serde_json::json!({ "summary": "   " })))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // Oversize summary text (> 16 KiB) rejected with 400.
    let big_summary = "x".repeat(offload::MAX_SUMMARY_EDIT_BYTES + 1);
    let (st, body) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), TOKEN, Some(serde_json::json!({ "summary": big_summary })))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // Unknown field rejected with 400.
    let (st, _) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), TOKEN, Some(serde_json::json!({ "summary": "ok", "extra": 1 })))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Body > 32 KiB rejected with 413.
    let huge_body = format!(r#"{{"summary":"{}"}}"#, "a".repeat(33 * 1024));
    let req_huge = Request::builder()
        .method("PUT")
        .uri(format!("/api/compaction/{snap}/summary"))
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(huge_body))
        .unwrap();
    let (st, _) = call(&app, req_huge).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // Unknown snapshot -> 404.
    let (st, _) = call(&app, req("PUT", "/api/compaction/does-not-exist/summary", TOKEN, Some(serde_json::json!({ "summary": "ok" })))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Mismatched session_id -> 409.
    let (st, body) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), TOKEN, Some(serde_json::json!({ "summary": "ok", "session_id": "other" })))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "session_mismatch");

    // Running chat -> 409 working.
    db.with_conn(|c| Ok(c.execute("UPDATE sessions SET status = 'running' WHERE id = ?1", rusqlite::params![sid])?)).unwrap();
    let (st, body) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), TOKEN, Some(serde_json::json!({ "summary": "ok" })))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "working");
    db.with_conn(|c| Ok(c.execute("UPDATE sessions SET status = 'idle' WHERE id = ?1", rusqlite::params![sid])?)).unwrap();

    // Already undone -> 409 already_undone.
    let (st, _) = call(&app, req("POST", &format!("/api/compaction/{snap}/undo"), TOKEN, None)).await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call(&app, req("PUT", &format!("/api/compaction/{snap}/summary"), TOKEN, Some(serde_json::json!({ "summary": "late" })))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_undone");
}
