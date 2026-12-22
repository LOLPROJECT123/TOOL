use super::compose::{finish, Part};
use super::store::{self, NewRequest, Usage};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{AgentPrincipal, Principal};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
/// Planted in every message; it must never reach the table or a response.
const MARKER: &str = "PLANTEDMESSAGETEXT";

fn secret() -> String {
    ["sk-ant-", "api03-contextplanted0123456789"].concat()
}

struct Env {
    _dir: tempfile::TempDir,
    db: Database,
    state: AppState,
    app: Router,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    Env { _dir: dir, db: state.db.clone(), app: crate::api::build_router(state.clone()), state }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn chat(e: &Env) -> String {
    e.db.create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

/// A local engine that keeps every request body. It never reports usage when
/// streaming, and reports it when asked for one whole reply.
async fn fake_engine() -> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let seen = seen_bg.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = vec![0u8; 8192];
                let mut start = 0;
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
                        start = h + 4;
                        if req.len() >= start + len {
                            break;
                        }
                    }
                }
                let body: Value = serde_json::from_slice(&req[start..]).unwrap_or(Value::Null);
                let streaming = body["stream"] == true;
                seen.lock().unwrap().push(body);
                let (kind, out) = if streaming {
                    let chunk = json!({ "choices": [ { "delta": { "content": "ok" } } ] });
                    ("text/event-stream", format!("data: {chunk}\n\ndata: [DONE]\n\n"))
                } else {
                    let whole = json!({ "model": "qwen3",
                        "choices": [ { "message": { "content": "ok" } } ],
                        "usage": { "prompt_tokens": 41, "completion_tokens": 1 } });
                    ("application/json", whole.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            });
        }
    });
    (addr, seen)
}

async fn send(e: &Env, sid: &str, addr: std::net::SocketAddr, stream: bool, text: &str) -> (StatusCode, Value) {
    let tail = if stream { "/stream" } else { "" };
    call(
        &e.app,
        "POST",
        &format!("/api/sessions/{sid}/messages{tail}"),
        ROOT,
        Some(json!({ "text": text, "provider": "ollama", "model_id": "qwen3",
            "endpoint": format!("http://{addr}"), "privacy_class": "local_only", "context_limit": 8192 })),
    )
    .await
}

fn say(e: &Env, sid: &str, actor: &str, text: &str) {
    e.db.append_event(sid, actor, actor, "message", json!({ "text": text }), false).unwrap();
}

async fn context(e: &Env, sid: &str) -> Value {
    let (st, v) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

async fn tucked(e: &Env, sid: &str) -> Value {
    let (st, v) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context/tucked"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["tucked"].clone()
}

fn part(request: &Value, name: &str) -> u64 {
    request["parts"].as_array().unwrap().iter().find(|p| p["part"] == name).map_or(0, |p| p["bytes"].as_u64().unwrap())
}

fn wire_bytes(body: &Value) -> u64 {
    body["messages"].as_array().unwrap().iter().map(|m| m["content"].as_str().unwrap().len() as u64).sum()
}

/// One approved note and one active skill for this chat.
async fn add_note_and_skill(e: &Env, sid: &str) {
    let (st, v) = call(&e.app, "POST", "/api/memory/curated/propose", ROOT, Some(json!({ "content": "deploys go to staging" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap();
    let (st, v) = call(&e.app, "POST", &format!("/api/memory/curated/{id}/decide"), ROOT, Some(json!({ "approve": true }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");

    let body = "---\nname: tidy\ndescription: keep it tidy\n---\nKeep answers tidy.\n";
    let hash = crate::skill_packs::store::content_sha256(std::iter::once(("SKILL.md", body)));
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO skill_pack_versions VALUES ('v1','tidy',1,'d','r','p','c','MIT','b',?1,1,'[]','f',0,'approved','owner','owner','t','t')",
            params![hash],
        )?;
        c.execute("INSERT INTO skill_pack_files VALUES ('v1','SKILL.md','x',1,?1)", params![body])?;
        c.execute("INSERT INTO skill_packs VALUES ('tidy','v1')", [])?;
        c.execute("INSERT INTO skill_pack_sessions (session_id, name) VALUES (?1,'tidy')", params![sid])?;
        Ok(())
    })
    .unwrap();
}

/// Old turns that will be tucked away, then a large tool result and a long
/// message that stay: with the next message, every kind of part is present.
fn long_history(e: &Env, sid: &str) {
    for i in 0..6 {
        say(e, sid, if i % 2 == 0 { "user" } else { "assistant" }, &format!("{MARKER} turn {i} {} {}", secret(), "word ".repeat(1200)));
    }
    e.db.append_event(sid, "system", "tool", "tool_output", json!({ "tool": "shell", "text": "line\n".repeat(3000) }), false).unwrap();
    say(e, sid, "user", &"a long earlier question\n".repeat(400));
    say(e, sid, "assistant", "a short earlier reply");
}

#[tokio::test]
async fn parts_add_up_to_the_bytes_the_engine_received() {
    for stream in [false, true] {
        let e = env();
        let sid = chat(&e);
        let (addr, seen) = fake_engine().await;
        add_note_and_skill(&e, &sid).await;
        long_history(&e, &sid);
        let question = format!("{MARKER} now {}", secret());
        let (st, v) = send(&e, &sid, addr, stream, &question).await;
        assert_eq!(st, StatusCode::OK, "{v}");

        let body = seen.lock().unwrap().last().unwrap().clone();
        let v = context(&e, &sid).await;
        let request = &v["turns"][0]["request"];
        assert_eq!((&request["provider"], &request["model_asked"]), (&json!("ollama"), &json!("qwen3")));
        assert_eq!(request["total_bytes"].as_u64().unwrap(), wire_bytes(&body), "stream={stream}");
        assert_eq!(request["adds_up"], true, "stream={stream}: {request}");
        let sum: u64 = request["parts"].as_array().unwrap().iter().map(|p| p["bytes"].as_u64().unwrap()).sum();
        assert_eq!(sum, wire_bytes(&body));
        for name in [
            "base_instructions", "preamble", "skills", "notes", "summaries", "tool_pointers",
            "earlier_user", "earlier_replies", "current_message",
        ] {
            assert!(part(request, name) > 0, "stream={stream}: no {name} in {request}");
        }
        assert_eq!(part(request, "other"), 0, "{request}");

        // Not reported stays null, never 0.
        if stream {
            assert!(request["input_tokens"].is_null(), "{request}");
        } else {
            assert_eq!(request["input_tokens"], 41);
        }
        assert!(request["cached_tokens"].is_null(), "{request}");

        // Neither the table nor any answer holds message text or a secret.
        let stored: String = e
            .db
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT group_concat(provider || model_asked || ifnull(model_served,'') || parts_json || summary_seqs || ifnull(prefix_reason,'')) FROM context_requests",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        for text in [stored, v.to_string(), tucked(&e, &sid).await.to_string()] {
            assert!(!text.contains(MARKER) && !text.contains(&secret()) && !text.contains("staging"), "{text}");
        }
    }
}

#[tokio::test]
async fn an_unknown_message_kind_is_other() {
    let e = env();
    let sid = chat(&e);
    let (addr, seen) = fake_engine().await;
    say(&e, &sid, "gateway", "something new");
    send(&e, &sid, addr, false, "hello").await;
    let v = context(&e, &sid).await;
    let request = &v["turns"][0]["request"];
    assert!(part(request, "other") > 0, "{request}");
    assert_eq!(request["adds_up"], true, "{request}");
    assert_eq!(request["total_bytes"].as_u64().unwrap(), wire_bytes(seen.lock().unwrap().last().unwrap()));
}

fn row(sid: &str, user_seq: i64, total: u64) -> NewRequest {
    NewRequest {
        session_id: sid.into(),
        user_seq,
        provider: "ollama".into(),
        model_asked: "qwen3".into(),
        context_limit: 8192,
        composition: finish(&[(Part::CurrentMessage, 10)], total, vec![]),
        usage: None,
        model_served: None,
        prefix: None,
    }
}

#[tokio::test]
async fn parts_that_do_not_add_up_are_shown_as_such() {
    assert!(finish(&[(Part::Notes, 4), (Part::Other, 6)], 10, vec![]).adds_up);
    assert!(!finish(&[(Part::Notes, 4)], 10, vec![]).adds_up);

    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "q");
    store::insert(&e.db, &row(&sid, 1, 11), store::MAX_ROWS_PER_SESSION).unwrap();
    let request = context(&e, &sid).await["turns"][0]["request"].clone();
    assert_eq!(request["adds_up"], false);
    assert_eq!(part(&request, "current_message"), 10, "a part was changed to fit");
}

#[test]
fn unreported_usage_is_unknown() {
    let metrics = crate::providers::GenerationMetrics { input_tokens: 7, ..Default::default() };
    assert_eq!(Usage::from_metrics(&metrics, "ollama"), Usage::default());
    let metrics = crate::providers::GenerationMetrics {
        input_tokens: 7,
        usage_reported: true,
        cache_reported: true,
        ..Default::default()
    };
    let usage = Usage::from_metrics(&metrics, "openai");
    assert_eq!((usage.input_tokens, usage.cached_tokens, usage.cache_write_tokens), (Some(7), Some(0), None));
}

/// A chat with one tucking-away made by the real compactor.
fn compacted(e: &Env) -> (String, crate::runtime::CompactionResult) {
    let sid = chat(e);
    for i in 0..8 {
        say(e, &sid, if i % 2 == 0 { "user" } else { "assistant" }, &format!("turn {i} {}", "word ".repeat(200)));
    }
    let done = crate::runtime::compile_context_and_maybe_compact(&e.db, &sid, 300, 0.5, true).unwrap().1.unwrap();
    (sid, done)
}

#[tokio::test]
async fn tucked_away_numbers_match_the_stored_originals() {
    let e = env();
    let (sid, done) = compacted(&e);
    let summary: i64 = e
        .db
        .list_events_since(&sid, 0)
        .unwrap()
        .iter()
        .find(|ev| ev.event_type == "compaction_summary")
        .map(|ev| ev.payload["text"].as_str().unwrap().len() as i64)
        .unwrap();
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["original_bytes"], done.bytes_offloaded, "{item}");
    assert_eq!(item["summary_bytes"], summary);
    assert_eq!(item["saved_bytes"], done.bytes_offloaded - summary);
    assert_eq!(item["can_put_back"], "yes");
    assert!(item["input_tokens_after"].is_null());
}

#[tokio::test]
async fn a_damaged_or_missing_copy_cannot_be_put_back() {
    let e = env();
    let (sid, done) = compacted(&e);
    // A copy whose bytes do not match its recorded hash.
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO context_blobs (id, session_id, event_id, seq, sha256, size, body, created_at)
             VALUES ('damaged', ?1, 'none', 1, 'not-its-hash', 3, x'616263', 't')",
            params![sid],
        )?;
        c.execute("UPDATE compaction_members SET blob_id = 'damaged' WHERE blob_id = ?1", params![done.blob_ids[0]])?;
        Ok(())
    })
    .unwrap();
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["can_put_back"], "no", "{item}");
    assert!(item["reason"].as_str().unwrap().contains("hash"), "{item}");

    e.db.with_conn(|c| Ok(c.execute("UPDATE compaction_members SET blob_id = 'gone' WHERE blob_id = 'damaged'", [])?))
        .unwrap();
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["can_put_back"], "no", "{item}");
    assert!(item["original_bytes"].is_null() && item["saved_bytes"].is_null(), "{item}");
}

#[tokio::test]
async fn an_older_tucking_away_is_unknown() {
    let e = env();
    let (sid, _) = compacted(&e);
    e.db.with_conn(|c| Ok(c.execute("UPDATE compaction_snapshots SET format = NULL", [])?)).unwrap();
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["can_put_back"], "unknown", "{item}");
    assert_eq!(item["reason"], "unknown (older version)");
    assert!(item["original_bytes"].is_null());
}

fn audit(e: &Env, sid: &str, tool: &str, outcome: &str, approval: Option<&str>, approver: Option<&str>) {
    e.db.record_audit(sid, "owner", tool, &format!("run {MARKER} {}", secret()), "ReadOnly", approval, approver, outcome, MARKER)
        .unwrap();
}

fn statuses(turn: &Value) -> Vec<(String, String)> {
    turn["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["tool"].as_str().unwrap().into(), a["status"].as_str().unwrap().into()))
        .collect()
}

#[tokio::test]
async fn said_versus_recorded_uses_records_only() {
    let e = env();
    let before_chat = "not-a-chat";
    let sid = chat(&e);
    audit(&e, &sid, "early", "executed", None, None);
    audit(&e, before_chat, "stray", "executed", None, None);
    say(&e, &sid, "user", "first");
    say(&e, &sid, "assistant", "I ran the tests and they passed.");
    say(&e, &sid, "user", "second");
    // Recorded during a turn, but naming no chat: it stays unlinked.
    audit(&e, before_chat, "stray_later", "executed", None, None);
    audit(&e, &sid, "shell", "executed", None, None);
    audit(&e, &sid, "file_write", "error", None, None);
    audit(&e, &sid, "network_fetch", "blocked_policy", None, None);
    audit(&e, &sid, "shell_exec", "approval_required", Some("a1"), None);
    audit(&e, &sid, "file_edit", "approval_required", Some("a2"), None);
    audit(&e, &sid, "file_edit", "executed", Some("a2"), Some("owner"));
    audit(&e, &sid, "mystery", "something_new", None, None);
    e.db.append_event(&sid, "system", "tool", "tool_output", json!({ "tool": "search", "text": MARKER }), false).unwrap();

    let v = context(&e, &sid).await;
    assert!(!v.to_string().contains(MARKER) && !v.to_string().contains(&secret()), "{v}");
    let (second, first) = (&v["turns"][0], &v["turns"][1]);
    assert_eq!(first["actions"].as_array().unwrap().len(), 0, "{first}");
    assert_eq!(first["no_actions_note"], super::evidence::NOTHING);
    let want: Vec<(String, String)> = [
        ("shell", "done"), ("file_write", "failed"), ("network_fetch", "refused"), ("shell_exec", "waiting"),
        ("file_edit", "done"), ("file_edit", "done"), ("mystery", "unknown"), ("search", "done"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(statuses(second), want);
    assert!(second["no_actions_note"].is_null());
    let mut loose: Vec<&str> = v["not_linked"].as_array().unwrap().iter().map(|a| a["tool"].as_str().unwrap()).collect();
    loose.sort();
    assert_eq!(loose, ["early", "stray", "stray_later"]);
}

#[tokio::test]
async fn an_old_unanswered_approval_is_unknown() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "q");
    audit(&e, &sid, "shell_exec", "approval_required", Some("a1"), None);
    let later = chrono::Utc::now() + chrono::Duration::hours(1);
    let turn_at = "2000";
    let actions = e
        .db
        .with_conn(|c| Ok(super::evidence::in_window(c, &sid, turn_at, None, later)?))
        .unwrap();
    assert_eq!(actions[0].status, super::evidence::Status::Unknown);
}

fn agent(sid: &str) -> Principal {
    Principal::Agent(AgentPrincipal {
        id: "p".into(),
        agent_id: "coder".into(),
        session_id: sid.into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    })
}

#[tokio::test]
async fn only_the_owner_reads_the_context_view() {
    let e = env();
    let sid = chat(&e);
    let (st, v) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(json!({ "agent_id": "coder", "session_id": sid, "caps": [] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let agent_token = v["token"].as_str().unwrap().to_string();
    let (st, v) = call(&e.app, "POST", "/api/principals/devices", ROOT, Some(json!({ "name": "p", "scopes": ["read_approvals"] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let phone_token = v["token"].as_str().unwrap().to_string();

    // The routes themselves refuse an agent, without the middleware in front.
    let bare = super::routes().with_state(e.state.clone()).layer(axum::Extension(agent(&sid)));
    for tail in ["context", "context/tucked"] {
        let uri = format!("/api/sessions/{sid}/{tail}");
        for token in [&agent_token, &phone_token] {
            assert_eq!(call(&e.app, "GET", &uri, token, None).await.0, StatusCode::FORBIDDEN);
        }
        assert_eq!(call(&bare, "GET", &format!("/sessions/{sid}/{tail}"), "x", None).await.0, StatusCode::FORBIDDEN);
        let missing = format!("/api/sessions/no-such-chat/{tail}");
        assert_eq!(call(&e.app, "GET", &missing, ROOT, None).await.0, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn pages_are_bounded() {
    let e = env();
    let sid = chat(&e);
    for i in 0..60 {
        say(&e, &sid, "user", &format!("q{i}"));
    }
    let (_, v) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context?limit=100000"), ROOT, None).await;
    assert_eq!(v["turns"].as_array().unwrap().len(), 50);
    let older = v["next_before"].as_i64().unwrap();
    let (_, v) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context?before={older}"), ROOT, None).await;
    assert_eq!(v["turns"].as_array().unwrap().len(), 10);
    assert!(v["next_before"].is_null());
}

#[tokio::test]
async fn at_the_limit_nothing_more_is_written_and_the_screen_says_so() {
    let e = env();
    let sid = chat(&e);
    for i in 0..store::MAX_ROWS_PER_SESSION {
        store::insert(&e.db, &row(&sid, -i - 1, 10), store::MAX_ROWS_PER_SESSION).unwrap();
    }
    let count = |e: &Env| e.db.with_conn(|c| Ok(store::row_count(c, &sid)?)).unwrap();
    assert_eq!(count(&e), store::MAX_ROWS_PER_SESSION);
    let (addr, _) = fake_engine().await;
    let (st, v) = send(&e, &sid, addr, false, "one more").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["assistant_event"]["payload"]["text"], "ok");
    assert_eq!(count(&e), store::MAX_ROWS_PER_SESSION);
    let v = context(&e, &sid).await;
    assert_eq!(v["limit_note"], "Recording stopped after 2,000 requests in this chat. Newer requests are not shown.");
    assert!(v["turns"][0]["request"].is_null(), "{v}");
}

#[tokio::test]
async fn a_failing_recorder_leaves_the_reply_unchanged() {
    for stream in [false, true] {
        let e = env();
        let sid = chat(&e);
        let (addr, _) = fake_engine().await;
        e.db.with_conn(|c| {
            c.execute_batch(
                "CREATE TRIGGER context_refuses BEFORE INSERT ON context_requests
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        let (st, v) = send(&e, &sid, addr, stream, "hello").await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let shown = v.to_string();
        assert!(shown.contains("ok") && !shown.contains("refused"), "{shown}");
        assert_eq!(context(&e, &sid).await["turns"][0]["request"], Value::Null);
        assert_eq!(e.db.list_events_since(&sid, 0).unwrap().last().unwrap().payload["text"], "ok");
        assert_eq!(e.db.get_session(&sid).unwrap().unwrap().status, "idle");
    }
}
