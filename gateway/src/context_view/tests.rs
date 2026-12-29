use super::compose::{claude_wire, compose, finish, Part};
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
    db: Database,
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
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
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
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
        limit_stated: true,
        composition: finish(&[(Part::CurrentMessage, 10)], total, vec![]),
        usage: None,
        model_served: None,
        declined: false,
        decline_category: None,
        cut_off: false,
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
        model_answered: None,
        cut_off: false,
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

/// Bytes the tucked-away messages took in the prompt, from the chat itself.
fn tucked_text_bytes(e: &Env, sid: &str) -> i64 {
    e.db.list_events_since(sid, 0)
        .unwrap()
        .iter()
        .filter(|ev| ev.compacted && ev.event_type == "message")
        .map(|ev| ev.payload["text"].as_str().unwrap().len() as i64)
        .sum()
}

fn summary_bytes(e: &Env, sid: &str) -> i64 {
    e.db.list_events_since(sid, 0)
        .unwrap()
        .iter()
        .find(|ev| ev.event_type == "compaction_summary")
        .map(|ev| ev.payload["text"].as_str().unwrap().len() as i64)
        .unwrap()
}

#[tokio::test]
async fn tucked_away_numbers_compare_prompt_text_with_the_summary() {
    let e = env();
    let (sid, done) = compacted(&e);
    let (before, summary) = (tucked_text_bytes(&e, &sid), summary_bytes(&e, &sid));
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["full_text_bytes"], before, "{item}");
    assert_eq!(item["summary_bytes"], summary);
    assert_eq!(item["difference_bytes"], before - summary);
    assert_eq!(item["stored_bytes"], done.bytes_offloaded);
    assert!(done.bytes_offloaded > before, "the stored copy includes metadata");
    assert_eq!(item["stored_copies"], "intact");
    assert!(item["input_tokens_after"].is_null());
}

#[tokio::test]
async fn a_summary_longer_than_the_messages_shows_the_prompt_grew() {
    let e = env();
    let sid = chat(&e);
    for i in 0..6 {
        say(&e, &sid, if i % 2 == 0 { "user" } else { "assistant" }, "hi");
    }
    crate::runtime::compile_context_and_maybe_compact(&e.db, &sid, 300, 0.5, true).unwrap().1.unwrap();
    let (before, summary) = (tucked_text_bytes(&e, &sid), summary_bytes(&e, &sid));
    let item = tucked(&e, &sid).await[0].clone();
    assert!(summary > before);
    assert_eq!(item["difference_bytes"], before - summary, "{item}");
}

#[tokio::test]
async fn an_offloaded_output_counts_as_its_pointer() {
    let e = env();
    let sid = chat(&e);
    let output = "line\n".repeat(3000);
    let ev = e.db.append_event(&sid, "system", "tool", "tool_output", json!({ "tool": "shell", "text": output }), false).unwrap();
    for i in 0..6 {
        say(&e, &sid, if i % 2 == 0 { "user" } else { "assistant" }, "hi");
    }
    crate::runtime::compile_context_and_maybe_compact(&e.db, &sid, 300, 0.5, true).unwrap().1.unwrap();
    let events = e.db.list_events_since(&sid, 0).unwrap();
    let mut first = events.iter().find(|x| x.id == ev.id).unwrap().clone();
    assert!(first.compacted);
    first.compacted = false;
    let pointer = crate::runtime::offload::offload_oversized(&e.db, &sid, &[first], u64::MAX)[&ev.id].len() as i64;
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["full_text_bytes"], pointer + tucked_text_bytes(&e, &sid), "{item}");
    assert!(item["stored_bytes"].as_i64().unwrap() > output.len() as i64);
}

#[tokio::test]
async fn a_damaged_or_missing_copy_is_not_intact() {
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
    assert_eq!(item["stored_copies"], "damaged", "{item}");
    assert!(item["reason"].as_str().unwrap().contains("hash"), "{item}");

    e.db.with_conn(|c| Ok(c.execute("UPDATE compaction_members SET blob_id = 'gone' WHERE blob_id = 'damaged'", [])?))
        .unwrap();
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["stored_copies"], "damaged", "{item}");
    assert!(item["full_text_bytes"].is_null() && item["difference_bytes"].is_null(), "{item}");
}

#[tokio::test]
async fn an_older_tucking_away_is_unknown() {
    let e = env();
    let (sid, _) = compacted(&e);
    e.db.with_conn(|c| Ok(c.execute("UPDATE compaction_snapshots SET format = NULL", [])?)).unwrap();
    let item = tucked(&e, &sid).await[0].clone();
    assert_eq!(item["stored_copies"], "unknown", "{item}");
    assert_eq!(item["reason"], "unknown (older version)");
    assert!(item["full_text_bytes"].is_null());
}

fn audit_by(e: &Env, sid: &str, actor: &str, tool: &str, outcome: &str, approval: Option<&str>) {
    e.db.record_audit(sid, actor, tool, &format!("run {MARKER} {}", secret()), "ReadOnly", approval, None, outcome, MARKER)
        .unwrap();
}

fn audit(e: &Env, sid: &str, tool: &str, outcome: &str, approval: Option<&str>) {
    audit_by(e, sid, "agent:coder", tool, outcome, approval);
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
    audit(&e, &sid, "early", "executed", None);
    audit(&e, before_chat, "stray", "executed", None);
    say(&e, &sid, "user", "first");
    say(&e, &sid, "assistant", "I ran the tests and they passed.");
    say(&e, &sid, "user", "second");
    // Recorded during a turn, but naming no chat: it stays unlinked.
    audit(&e, before_chat, "stray_later", "executed", None);
    audit(&e, &sid, "shell", "executed", None);
    audit(&e, &sid, "file_write", "error", None);
    audit(&e, &sid, "network_fetch", "blocked_policy", None);
    audit(&e, &sid, "shell_exec", "approval_required", Some("a1"));
    audit(&e, &sid, "mystery", "something_new", None);
    e.db.append_event(&sid, "system", "tool", "tool_output", json!({ "tool": "search", "text": MARKER }), false).unwrap();

    let v = context(&e, &sid).await;
    assert!(!v.to_string().contains(MARKER) && !v.to_string().contains(&secret()), "{v}");
    let (second, first) = (&v["turns"][0], &v["turns"][1]);
    assert_eq!(first["actions"].as_array().unwrap().len(), 0, "{first}");
    assert_eq!(first["note"], super::evidence::NOTHING);
    let want: Vec<(String, String)> = [
        ("shell", "done"), ("file_write", "failed"), ("network_fetch", "refused"), ("shell_exec", "waiting"),
        ("mystery", "unknown"), ("search", "done"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(statuses(second), want);
    assert!(second["note"].is_null());
    let mut loose: Vec<&str> = v["not_linked"].as_array().unwrap().iter().map(|a| a["tool"].as_str().unwrap()).collect();
    loose.sort();
    assert_eq!(loose, ["early", "stray", "stray_later"]);
    assert_eq!(v["more_not_linked"], false);
}

#[tokio::test]
async fn an_approval_request_shows_what_answered_it() {
    for (answer, want) in [
        ("executed", "done"), ("error", "failed"), ("refused", "refused"), ("blocked_confinement", "refused"),
        ("blocked_approval_mismatch", "waiting"),
    ] {
        let e = env();
        let sid = chat(&e);
        say(&e, &sid, "user", "q");
        audit(&e, &sid, "asked", "approval_required", Some("a1"));
        audit(&e, &sid, "answer", answer, Some("a1"));
        let v = context(&e, &sid).await;
        assert_eq!(statuses(&v["turns"][0])[0].1, want, "{answer}: {v}");
    }
}

#[tokio::test]
async fn every_action_names_who_did_it() {
    use super::evidence::{NOTHING_BY_ASSISTANT, NOTHING_UNCLEAR};
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "one");
    audit_by(&e, &sid, "owner", "shell", "executed", None);
    audit_by(&e, &sid, "gateway", "model_integrity", "executed", None);
    say(&e, &sid, "user", "two");
    audit_by(&e, &sid, "somebody", "shell", "executed", None);
    say(&e, &sid, "user", "three");
    audit_by(&e, &sid, "agent", "shell", "executed", None);
    audit_by(&e, &sid, &format!("agent:{}{}", secret(), "x".repeat(200)), "shell", "executed", None);
    let v = context(&e, &sid).await;
    let turns = v["turns"].as_array().unwrap();
    let who = |t: &Value| -> Vec<(String, String)> {
        t["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| (a["by"].as_str().unwrap().into(), a["actor"].as_str().unwrap().into()))
            .collect()
    };
    assert_eq!(who(&turns[2]), [("you".into(), "owner".into()), ("tool".into(), "gateway".into())]);
    assert_eq!(turns[2]["note"], NOTHING_BY_ASSISTANT);
    assert_eq!(who(&turns[1]), [("unclear".into(), "somebody".into())]);
    assert_eq!(turns[1]["note"], NOTHING_UNCLEAR);
    assert!(turns[0]["note"].is_null());
    let long = &who(&turns[0])[1];
    assert!(long.0 == "agent" && !long.1.contains(&secret()) && long.1.len() <= 60, "{long:?}");
}

#[tokio::test]
async fn cut_lists_say_more_is_not_shown() {
    let e = env();
    let sid = chat(&e);
    for _ in 0..super::evidence::MAX_NOT_LINKED + 1 {
        audit(&e, "not-a-chat", "stray", "executed", None);
    }
    say(&e, &sid, "user", "q");
    for _ in 0..super::evidence::MAX_ACTIONS + 1 {
        audit(&e, &sid, "shell", "executed", None);
    }
    let v = context(&e, &sid).await;
    assert_eq!(v["turns"][0]["actions"].as_array().unwrap().len(), super::evidence::MAX_ACTIONS);
    assert_eq!(v["turns"][0]["more_actions"], true);
    assert_eq!(v["not_linked"].as_array().unwrap().len(), super::evidence::MAX_NOT_LINKED);
    assert_eq!(v["more_not_linked"], true);
}

#[tokio::test]
async fn an_old_unanswered_approval_is_unknown() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "q");
    audit(&e, &sid, "shell_exec", "approval_required", Some("a1"));
    let later = chrono::Utc::now() + chrono::Duration::hours(1);
    let mut records = super::evidence::Records::default();
    e.db.with_conn(|c| Ok(super::evidence::read_audit_range(c, &sid, "2000", None, &mut records)?)).unwrap();
    assert_eq!(records.window("2000", None, later).0[0].status, super::evidence::Status::Unknown);
}

#[tokio::test]
async fn copied_messages_point_to_the_other_chat() {
    let e = env();
    let parent = chat(&e);
    say(&e, &parent, "user", "q");
    say(&e, &parent, "assistant", "a");
    let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{parent}/branch"), ROOT, Some(json!({}))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let branch = v["branch_id"].as_str().unwrap().to_string();
    say(&e, &branch, "user", "new");
    let v = context(&e, &branch).await;
    assert_eq!(v["turns"][0]["note"], super::evidence::NOTHING);
    assert_eq!(v["turns"][1]["note"], super::routes::COPIED);
}

/// The request before is found even when it is on the next page.
#[tokio::test]
async fn the_last_turn_on_a_page_still_compares() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "one");
    say(&e, &sid, "user", "two");
    for seq in [1, 2] {
        store::insert(&e.db, &row(&sid, seq, 10), store::MAX_ROWS_PER_SESSION).unwrap();
    }
    let (_, v) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context?limit=1"), ROOT, None).await;
    assert_eq!(v["turns"][0]["previous"]["total_bytes"], 10, "{v}");
}

#[tokio::test]
async fn after_restart_needs_an_earlier_compared_request() {
    let e = env();
    let sid = chat(&e);
    let first = || Some(crate::providers::prefix::PrefixReport {
        status: crate::providers::prefix::FIRST.into(),
        stable_messages: 0,
        divergence_index: None,
        reason: None,
        sent_messages: 0,
    });
    for (seq, prefix, after) in [(1, None, false), (2, first(), false), (3, first(), true)] {
        say(&e, &sid, "user", "q");
        let mut r = row(&sid, seq, 10);
        r.prefix = prefix;
        store::insert(&e.db, &r, store::MAX_ROWS_PER_SESSION).unwrap();
        let v = context(&e, &sid).await;
        assert_eq!(v["turns"][0]["request"]["after_restart"], after, "{seq}: {v}");
    }
}

#[tokio::test]
async fn stored_parts_from_another_version_are_never_shown_as_adding_up() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "q");
    store::insert(&e.db, &row(&sid, 1, 10), store::MAX_ROWS_PER_SESSION).unwrap();
    e.db.with_conn(|c| {
        Ok(c.execute("UPDATE context_requests SET parts_json = replace(parts_json, 'current_message', 'novel_thing')", [])?)
    })
    .unwrap();
    let request = context(&e, &sid).await["turns"][0]["request"].clone();
    assert_eq!((part(&request, "other"), &request["unreadable"]), (10, &json!(false)), "{request}");
    e.db.with_conn(|c| Ok(c.execute("UPDATE context_requests SET format = 99", [])?)).unwrap();
    let request = context(&e, &sid).await["turns"][0]["request"].clone();
    assert_eq!((&request["unreadable"], &request["adds_up"]), (&json!(true), &json!(false)), "{request}");
}

/// A table made by the first version of this feature gains the new columns.
#[tokio::test]
async fn an_earlier_table_is_brought_up_to_date() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "one");
    say(&e, &sid, "user", "two");
    e.db.with_conn(|c| {
        c.execute_batch(
            "DROP TABLE context_requests;
             CREATE TABLE context_requests (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id),
                user_seq INTEGER NOT NULL, created_at TEXT NOT NULL, provider TEXT NOT NULL,
                model_asked TEXT NOT NULL, model_served TEXT, context_limit INTEGER NOT NULL,
                parts_json TEXT NOT NULL, total_bytes INTEGER NOT NULL, adds_up INTEGER NOT NULL,
                summary_seqs TEXT NOT NULL, replied INTEGER NOT NULL, input_tokens INTEGER,
                cached_tokens INTEGER, cache_write_tokens INTEGER, prefix_status TEXT,
                prefix_index INTEGER, prefix_reason TEXT);",
        )?;
        c.execute(
            "INSERT INTO context_requests (session_id, user_seq, created_at, provider, model_asked, context_limit,
             parts_json, total_bytes, adds_up, summary_seqs, replied)
             VALUES (?1, 1, 't', 'ollama', 'qwen3', 8192,
             '[{\"part\":\"current_message\",\"bytes\":10,\"messages\":1,\"est_tokens\":3}]', 10, 1, '[]', 1)",
            params![sid],
        )?;
        store::migrate(c)?;
        store::migrate(c)?;
        Ok(())
    })
    .unwrap();
    store::insert(&e.db, &row(&sid, 2, 10), store::MAX_ROWS_PER_SESSION).unwrap();
    let v = context(&e, &sid).await;
    let (new, old) = (&v["turns"][0]["request"], &v["turns"][1]["request"]);
    assert_eq!((part(old, "current_message"), &old["unreadable"], &old["limit_stated"]), (10, &json!(false), &json!(false)), "{v}");
    assert_eq!((part(new, "current_message"), &new["limit_stated"]), (10, &json!(true)), "{v}");
}

#[tokio::test]
async fn a_registered_secret_with_a_colon_is_not_shown_as_a_name() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", "q");
    let registered = ["colonsecret", "partone:parttwo0123456789"].concat();
    audit_by(&e, &sid, &format!("agent:{registered}"), &registered, "executed", None);
    crate::sandbox::register_secret_value(&registered);
    let shown = context(&e, &sid).await.to_string();
    assert!(!shown.contains("colonsecretpartone") && !shown.contains("parttwo0123456789"), "{shown}");
}

#[test]
fn a_trimmed_text_does_not_add_up() {
    let message = |content: &str| crate::providers::ChatMessage { role: "assistant".into(), content: content.into() };
    let body = json!({ "system": "", "messages": [ { "role": "assistant", "content": "trimmed" } ] });
    let (total, instead) = claude_wire(&[message("trimmed   ")], &body);
    assert_eq!((total, instead.clone()), (7, vec![None]));
    assert!(!finish(&[(Part::EarlierReplies, instead[0].unwrap_or(10))], total, vec![]).adds_up);

    let body = json!({ "system": "", "messages": [ { "role": "assistant", "content": [ { "type": "text", "text": "x" } ] } ] });
    let (total, instead) = claude_wire(&[message("x")], &body);
    assert_eq!(instead, vec![Some(total)]);
}

/// Exact sizes, so that no part can stand in for another.
#[test]
fn each_part_is_given_its_own_bytes() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, "user", &"u".repeat(50));
    say(&e, &sid, "assistant", &"a".repeat(70));
    let current = e.db.append_event(&sid, "user", "owner", "message", json!({ "text": "c".repeat(90) }), false).unwrap();
    let message = |role: &str, letter: &str, n: usize| crate::providers::ChatMessage { role: role.into(), content: letter.repeat(n) };
    let req = crate::providers::GenerationRequest {
        provider: "ollama".into(),
        messages: vec![
            message("system", "n", 100),
            message("system", "s", 300),
            message("user", "u", 50),
            message("assistant", "a", 70),
            message("user", "c", 90),
        ],
        model_id: "m".into(),
        endpoint: None,
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        temperature: 0.0,
        max_tokens: 1,
        context_limit: 8192,
    };
    let injected = super::Injected { notes: 1, skills: 1, preamble: None, limit_stated: true };
    let got = compose(&e.db, &sid, &current, &req, &Default::default(), &injected).unwrap();
    let bytes = |p: Part| got.parts.iter().find(|x| x.part == p).map_or(0, |x| x.bytes);
    assert_eq!(
        [bytes(Part::Notes), bytes(Part::Skills), bytes(Part::EarlierUser), bytes(Part::EarlierReplies), bytes(Part::CurrentMessage)],
        [102, 302, 50, 70, 90]
    );
    assert!(got.adds_up);
}

/// A request refused before it leaves is not recorded as sent, on either path.
#[tokio::test]
async fn a_request_that_never_left_is_not_recorded() {
    for (privacy, why) in [("local_only", "Local Only"), ("api_ok", "API key")] {
        for stream in [false, true] {
            let mut e = env();
            e.state.vault = crate::providers::SecretVault::with_backend(Arc::new(
                crate::providers::keychain::MemoryFallbackKeychain::default(),
            ));
            e.app = crate::api::build_router(e.state.clone());
            let sid = e.db.create_session("c", privacy, "deepseek-v4-flash", "deepseek", "Auto", "Standard", "native").unwrap().id;
            let (addr, seen) = fake_engine().await;
            // A key in this machine's environment would make this a real call.
            assert!(e.state.vault.get_key("deepseek").is_none());
            // The missing key is reached only on the provider's own address.
            let endpoint = (privacy == "local_only").then(|| format!("http://{addr}"));
            let tail = if stream { "/stream" } else { "" };
            let (_, v) = call(
                &e.app,
                "POST",
                &format!("/api/sessions/{sid}/messages{tail}"),
                ROOT,
                Some(json!({ "text": "hello", "endpoint": endpoint, "privacy_class": privacy })),
            )
            .await;
            assert!(v.to_string().contains(why), "{privacy} stream={stream}: {v}");
            assert!(seen.lock().unwrap().is_empty());
            // The non-streamed reply can come back before the row would be written.
            for _ in 0..20 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                assert_eq!(e.db.with_conn(|c| Ok(store::row_count(c, &sid)?)).unwrap(), 0, "{privacy} stream={stream}");
            }
        }
    }
}

/// A model refused because it runs elsewhere is not recorded as sent either.
#[tokio::test]
async fn a_model_that_runs_elsewhere_is_not_recorded() {
    for stream in [false, true] {
        let e = env();
        let sid = chat(&e);
        let (addr, seen) = fake_engine().await;
        let tail = if stream { "/stream" } else { "" };
        let (_, v) = call(
            &e.app,
            "POST",
            &format!("/api/sessions/{sid}/messages{tail}"),
            ROOT,
            Some(json!({ "text": "hello", "provider": "ollama", "model_id": "qwen3:cloud",
                "endpoint": format!("http://{addr}"), "privacy_class": "local_only" })),
        )
        .await;
        // The refusal reaches the caller of the stream as an event.
        let why = "runs on another company's computer";
        assert!(v.to_string().contains(why), "stream={stream}: {v}");
        assert!(seen.lock().unwrap().is_empty());
        // The non-streamed reply can come back before the row would be written.
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            assert_eq!(e.db.with_conn(|c| Ok(store::row_count(c, &sid)?)).unwrap(), 0, "stream={stream}");
        }
    }
}

/// Nothing is sent to an engine that is not running, so nothing is recorded.
#[tokio::test]
async fn a_dead_engine_is_not_recorded() {
    for stream in [false, true] {
        let e = env();
        let sid = chat(&e);
        let closed = crate::providers::DEAD_ADDRESS.trim_start_matches("http://").parse().unwrap();
        let (_, v) = send(&e, &sid, closed, stream, "hello").await;
        assert!(v.to_string().contains("could not be reached"), "stream={stream}: {v}");
        // The non-streamed reply can come back before the row would be written.
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            assert_eq!(e.db.with_conn(|c| Ok(store::row_count(c, &sid)?)).unwrap(), 0, "stream={stream}");
        }
    }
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

#[test]
fn prefix_sha256_is_length_prefixed_and_metadata_only() {
    use super::compose::compute_prefix_sha256;

    assert!(compute_prefix_sha256(&[]).is_none());
    assert!(compute_prefix_sha256(&[(Part::CurrentMessage, b"hello")]).is_none());

    let a = compute_prefix_sha256(&[(Part::Preamble, b"ab"), (Part::Notes, b"c")]).unwrap();
    let b = compute_prefix_sha256(&[(Part::Preamble, b"a"), (Part::Notes, b"bc")]).unwrap();
    let c = compute_prefix_sha256(&[(Part::Preamble, b"ab"), (Part::Notes, b"c"), (Part::CurrentMessage, b"ignored")]).unwrap();

    assert_eq!(a.len(), 64);
    assert!(a.chars().all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()), "{a}");
    assert_ne!(a, b, "moving text between parts must change prefix_sha256");
    assert_eq!(a, c, "non-static parts must not affect prefix_sha256");
    assert!(!a.contains("ab") || a.len() == 64);
}

#[tokio::test]
async fn prefix_changed_tracks_turns_legacy_rows_and_page_boundaries() {
    let e = env();
    let sid = chat(&e);
    let h1 = "a".repeat(64);
    let h2 = "b".repeat(64);

    let insert_with = |seq: i64, hash: Option<&str>| {
        say(&e, &sid, "user", &format!("turn {seq}"));
        let mut r = row(&sid, seq, 10);
        r.composition.prefix_sha256 = hash.map(str::to_string);
        store::insert(&e.db, &r, store::MAX_ROWS_PER_SESSION).unwrap();
    };

    // Turn 1 (first), Turn 2 (same), Turn 3 (changed), Turn 4 (legacy None), Turn 5 (after legacy)
    insert_with(1, Some(&h1));
    insert_with(2, Some(&h1));
    insert_with(3, Some(&h2));
    insert_with(4, None);
    insert_with(5, Some(&h2));

    let v = context(&e, &sid).await;
    let turns = v["turns"].as_array().unwrap();
    // Newest first: 5, 4, 3, 2, 1
    assert!(turns[0]["prefix_changed"].is_null(), "turn 5 after legacy row: {}", turns[0]);
    assert!(turns[1]["prefix_changed"].is_null(), "turn 4 legacy row: {}", turns[1]);
    assert_eq!(turns[2]["prefix_changed"], json!(true), "turn 3 changed: {}", turns[2]);
    assert_eq!(turns[3]["prefix_changed"], json!(false), "turn 2 unchanged: {}", turns[3]);
    assert!(turns[4]["prefix_changed"].is_null(), "turn 1 first turn: {}", turns[4]);

    // Page boundary: limit=1 walking newest -> oldest must still compare with previous row.
    let (_, p1) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context?limit=1&before=4"), ROOT, None).await;
    assert_eq!(p1["turns"][0]["seq"], 3);
    assert_eq!(p1["turns"][0]["prefix_changed"], json!(true), "{p1}");

    let (_, p2) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context?limit=1&before=3"), ROOT, None).await;
    assert_eq!(p2["turns"][0]["seq"], 2);
    assert_eq!(p2["turns"][0]["prefix_changed"], json!(false), "{p2}");

    let (_, p3) = call(&e.app, "GET", &format!("/api/sessions/{sid}/context?limit=1&before=2"), ROOT, None).await;
    assert_eq!(p3["turns"][0]["seq"], 1);
    assert!(p3["turns"][0]["prefix_changed"].is_null(), "{p3}");
}

#[tokio::test]
async fn cache_hit_ratio_is_honest_when_unreported_or_zero() {
    let e = env();
    let sid = chat(&e);
    let cases = [
        (None, None, Value::Null),
        (Some(100), None, Value::Null),
        (None, Some(25), Value::Null),
        (Some(0), Some(0), Value::Null),
        (Some(100), Some(-5), Value::Null),
        (Some(100), Some(0), json!(0.0)),
        (Some(100), Some(25), json!(0.25)),
        (Some(3), Some(1), json!(0.3333)),
        (Some(100), Some(150), json!(1.0)),
    ];
    for (i, (input, cached, _)) in cases.iter().enumerate() {
        let seq = (i + 1) as i64;
        say(&e, &sid, "user", &format!("q{seq}"));
        let mut r = row(&sid, seq, 10);
        r.usage = Some(Usage { input_tokens: *input, cached_tokens: *cached, cache_write_tokens: None });
        store::insert(&e.db, &r, store::MAX_ROWS_PER_SESSION).unwrap();
    }
    let v = context(&e, &sid).await;
    let turns = v["turns"].as_array().unwrap();
    let total = cases.len();
    for (i, (_, _, want)) in cases.into_iter().enumerate() {
        let turn = &turns[total - 1 - i];
        assert_eq!(turn["cache_hit_ratio"], want, "case {i}: {turn}");
    }
}

#[tokio::test]
async fn prefix_digest_is_opaque_and_changes_with_skill_or_note() {
    let e = env();
    let sid = chat(&e);
    let (addr, _) = fake_engine().await;

    let (st, v) = send(&e, &sid, addr, false, &format!("{MARKER} first {}", secret())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let v1 = context(&e, &sid).await;
    let h1 = v1["turns"][0]["request"]["prefix_sha256"].as_str().unwrap().to_string();
    assert_eq!(h1.len(), 64);
    assert!(h1.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert!(v1["turns"][0]["prefix_changed"].is_null());

    // Identical static prefix on turn 2 -> prefix_changed == false
    let (st, v) = send(&e, &sid, addr, false, &format!("{MARKER} second {}", secret())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let v2 = context(&e, &sid).await;
    assert_eq!(v2["turns"][0]["request"]["prefix_sha256"].as_str(), Some(h1.as_str()));
    assert_eq!(v2["turns"][0]["prefix_changed"], json!(false));

    // Add a note and skill -> prefix_changed == true, and no raw text stored
    add_note_and_skill(&e, &sid).await;
    let (st, v) = send(&e, &sid, addr, false, &format!("{MARKER} third {}", secret())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let v3 = context(&e, &sid).await;
    let h3 = v3["turns"][0]["request"]["prefix_sha256"].as_str().unwrap();
    assert_eq!(h3.len(), 64);
    assert_ne!(h3, h1);
    assert_eq!(v3["turns"][0]["prefix_changed"], json!(true));

    let raw_all = v3.to_string();
    assert!(!raw_all.contains(MARKER) && !raw_all.contains(&secret()) && !raw_all.contains("staging") && !raw_all.contains("tidy"));
}
