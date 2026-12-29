//! Tracing over HTTP. Engines are loopback mocks; no real provider is called.

use super::store::{self, Recorder, Row};
use super::{clean_model, export, Attrs, Kind, Span, Status};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::Principal;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tower::ServiceExt;

pub(super) const ROOT: &str = "test-token-0123456789abcdef0123456789";

pub(super) struct Env {
    pub(super) db: Database,
    pub(super) state: AppState,
    pub(super) app: Router,
    _dir: tempfile::TempDir,
}

pub(super) fn env() -> Env {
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
        vault: crate::providers::SecretVault::with_backend(Arc::new(
            crate::providers::keychain::MemoryFallbackKeychain::default(),
        )),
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

pub(super) fn request(method: &str, uri: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

pub(super) async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, String) {
    let res = app.clone().oneshot(request(method, uri, token, body)).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Engine {
    /// Answers; reports usage only for a whole reply.
    Replies,
    /// Sends one piece of the reply, then holds the connection open.
    Hangs,
    /// HTTP 500 with the given text.
    Fails,
    /// The provider's filter declines the request.
    Declines,
}

/// Reply text, reasoning and error text all carry `marker`.
pub(super) async fn engine(kind: Engine, marker: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            tokio::spawn(async move {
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
                let streaming = String::from_utf8_lossy(&req).contains("\"stream\":true");
                let text = format!("<think>{marker} thought</think>{marker} reply");
                let piece = json!({ "choices": [ { "delta": { "content": text } } ] });
                let out = match kind {
                    // The "where does this model run" check is answered, so the call itself fails.
                    Engine::Fails | Engine::Declines if String::from_utf8_lossy(&req).contains("/api/show ") => {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_string()
                    }
                    Engine::Fails => {
                        let body = format!("{{\"error\":{{\"message\":\"{marker} error\"}}}}");
                        format!("HTTP/1.1 500 Oops\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    }
                    Engine::Declines => {
                        let (ct, body) = if streaming {
                            let last = json!({ "choices": [ { "delta": {}, "finish_reason": "content_filter" } ] });
                            ("text/event-stream", format!("data: {last}\n\ndata: [DONE]\n\n"))
                        } else {
                            let whole = json!({ "choices": [
                                { "message": { "content": "" }, "finish_reason": "content_filter" } ] });
                            ("application/json", whole.to_string())
                        };
                        format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    }
                    Engine::Hangs => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {piece}\n\n"
                    ),
                    Engine::Replies => {
                        let (ct, body) = if streaming {
                            ("text/event-stream", format!("data: {piece}\n\ndata: [DONE]\n\n"))
                        } else {
                            // A provider's own name for the model: it could say anything.
                            let served = if marker == "x" { "qwen3".into() } else { format!("{marker},what-is-my-salary") };
                            let whole = json!({ "model": served,
                                "choices": [ { "message": { "content": text } } ],
                                "usage": { "prompt_tokens": 41, "completion_tokens": 1 } });
                            ("application/json", whole.to_string())
                        };
                        format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    }
                };
                let _ = sock.write_all(out.as_bytes()).await;
                let _ = sock.flush().await;
                if kind == Engine::Hangs {
                    let _ = sock.read(&mut buf).await;
                }
            });
        }
    });
    format!("http://{addr}")
}

pub(super) fn chat(e: &Env, title: &str) -> String {
    e.db.create_session(title, "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

fn message(text: &str, endpoint: &str) -> Value {
    json!({ "text": text, "provider": "ollama", "model_id": "qwen3", "endpoint": endpoint,
        "privacy_class": "local_only", "context_limit": 8192 })
}

async fn send(e: &Env, sid: &str, endpoint: &str, stream: bool, text: &str) -> (StatusCode, String) {
    let tail = if stream { "/stream" } else { "" };
    call(&e.app, "POST", &format!("/api/sessions/{sid}/messages{tail}"), ROOT, Some(message(text, endpoint))).await
}

/// Everything recorded for a chat, once the writer has caught up. A turn is
/// only closed when its task has ended, which may be just after the reply.
async fn recorded(e: &Env, sid: &str) -> Vec<Row> {
    for _ in 0..3000 {
        Recorder::global().flush();
        let rows = store::spans(&e.db, Some(sid), 0, i64::MAX).unwrap();
        if !rows.is_empty() && rows.iter().all(|r| r.status != "running") {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("spans never finished: {:?}", store::spans(&e.db, Some(sid), 0, i64::MAX).unwrap());
}

fn of<'a>(rows: &'a [Row], kind: &str) -> &'a Row {
    rows.iter().find(|r| r.kind == kind).unwrap_or_else(|| panic!("no {kind} span in {rows:?}"))
}

fn assert_nested(rows: &[Row]) {
    let turn = of(rows, "turn");
    assert_eq!(turn.parent_id, None);
    for r in rows.iter().filter(|r| r.kind != "turn") {
        assert_eq!(r.trace_id, turn.trace_id);
        assert_eq!(r.parent_id.as_deref(), Some(turn.span_id.as_str()));
        assert!(r.start_ns >= turn.start_ns, "{r:?}");
        assert!(r.start_ns + r.duration_ns.unwrap() <= turn.start_ns + turn.duration_ns.unwrap(), "{r:?}");
    }
}

#[tokio::test]
async fn a_whole_reply_records_a_turn_and_its_model_call() {
    let e = env();
    let sid = chat(&e, "c");
    let url = engine(Engine::Replies, "x").await;
    let (st, body) = send(&e, &sid, &url, false, "hi").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let rows = recorded(&e, &sid).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_nested(&rows);
    let call = of(&rows, "model_call");
    assert_eq!((call.status.as_str(), of(&rows, "turn").status.as_str()), ("ok", "ok"));
    assert_eq!(call.provider.as_deref(), Some("ollama"));
    assert_eq!(call.model_asked.as_deref(), Some("qwen3"));
    // The engine named the model it was asked for; the name is kept as reported (#48).
    assert_eq!(call.model_served.as_deref(), Some("qwen3"));
    assert_eq!((call.input_tokens, call.output_tokens), (Some(41), Some(1)));
    assert_eq!(call.cached_tokens, None);
    assert_eq!(call.ttft_source.as_deref(), Some("upper_bound_full_response"));
    assert_eq!(call.retry_count, Some(0));
    assert_eq!(call.left_computer, Some(false));
    assert_eq!(call.privacy_class.as_deref(), Some("local_only"));
}

#[tokio::test]
async fn a_streamed_reply_leaves_unreported_numbers_unreported() {
    let e = env();
    let sid = chat(&e, "c");
    let url = engine(Engine::Replies, "x").await;
    assert_eq!(send(&e, &sid, &url, true, "hi").await.0, StatusCode::OK);
    let rows = recorded(&e, &sid).await;
    assert_nested(&rows);
    let call = of(&rows, "model_call");
    assert_eq!(call.status, "ok");
    assert_eq!((call.input_tokens, call.output_tokens, call.cached_tokens), (None, None, None));
    assert_eq!(call.ttft_source.as_deref(), Some("measured"));
    assert!(call.ttft_ms.is_some());

    let doc = export::otlp(&rows).to_string();
    assert!(!doc.contains("gen_ai.usage."), "{doc}");
    assert!(doc.contains("harness.ttft_ms") && !doc.contains("time_to_first_chunk"), "{doc}");
}

#[tokio::test]
async fn compaction_is_a_span_inside_the_turn() {
    let e = env();
    let sid = chat(&e, "c");
    for i in 0..12 {
        let who = if i % 2 == 0 { "user" } else { "assistant" };
        e.db.append_event(&sid, who, who, "message", json!({ "text": "words ".repeat(400) }), false).unwrap();
    }
    let url = engine(Engine::Replies, "x").await;
    let mut body = message("next", &url);
    body["context_limit"] = json!(2048);
    let (st, out) = call(&e.app, "POST", &format!("/api/sessions/{sid}/messages"), ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let rows = recorded(&e, &sid).await;
    assert_nested(&rows);
    assert_eq!(of(&rows, "compaction").status, "ok");
}

/// Every text column of the table, for searching.
pub(super) fn table_text(db: &Database) -> String {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT * FROM trace_spans")?;
        let n = st.column_count();
        let mut rows = st.query([])?;
        let mut out = String::new();
        while let Some(r) = rows.next()? {
            for i in 0..n {
                out.push_str(&format!("{:?}|", r.get_ref(i)?));
                if let Ok(s) = r.get::<_, String>(i) {
                    out.push_str(&s);
                }
            }
        }
        Ok(out)
    })
    .unwrap()
}

#[tokio::test]
async fn no_content_reaches_the_table_the_export_the_logs_or_the_audit() {
    const CANARY: &str = "ZQXCANARY";
    let logs = crate::trace_log::capture::capture();

    let e = env();
    let sid = chat(&e, "ZQXCANARY title");
    let (st, v) = call(&e.app, "POST", "/api/memory/curated/propose", ROOT, Some(json!({ "content": "ZQXCANARY note" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let id = serde_json::from_str::<Value>(&v).unwrap()["id"].as_str().unwrap().to_string();
    let uri = format!("/api/memory/curated/{id}/decide");
    assert_eq!(call(&e.app, "POST", &uri, ROOT, Some(json!({ "approve": true }))).await.0, StatusCode::OK);

    let good = format!("{}/ZQXCANARY/v1", engine(Engine::Replies, CANARY).await);
    let bad = format!("{}/ZQXCANARY/v1", engine(Engine::Fails, CANARY).await);
    assert_eq!(send(&e, &sid, &good, false, "ZQXCANARY message").await.0, StatusCode::OK);
    assert_eq!(send(&e, &sid, &good, true, "ZQXCANARY message").await.0, StatusCode::OK);
    recorded(&e, &sid).await;
    let (st, err) = send(&e, &sid, &bad, false, "again").await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    send(&e, &sid, &bad, true, "again").await;
    // An error text that quotes the far end: only the chosen API route does.
    e.state.vault.set_key("openai_compat", "sk-test-not-real".into());
    let remote = e.db.create_session("r", "api_ok", "m", "openai_compat", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "text": "hi", "provider": "openai_compat", "model_id": "m", "privacy_class": "api_ok",
        "endpoint": format!("{}/v1", engine(Engine::Fails, CANARY).await) });
    let (_, err) = call(&e.app, "POST", &format!("/api/sessions/{remote}/messages"), ROOT, Some(body)).await;
    assert!(err.contains(CANARY), "the error must quote the far end for this to test anything: {err}");
    assert!(recorded(&e, &remote).await.iter().all(|r| r.status == "failed"));
    // A server can answer with any text as the model's name.
    let named = e.db.create_session("n", "api_ok", "m", "openai_compat", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "text": "hi", "provider": "openai_compat", "model_id": "m", "privacy_class": "api_ok",
        "endpoint": format!("{}/v1", engine(Engine::Replies, CANARY).await) });
    let (st, out) = call(&e.app, "POST", &format!("/api/sessions/{named}/messages"), ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(out.contains("ZQXCANARY,what-is-my-salary"), "the server's name must be passed on: {out}");
    recorded(&e, &named).await;
    // A model named by a path keeps only the file name.
    let mut body = message("again", &good);
    body["model_id"] = json!("/home/ZQXCANARY/models/qwen3");
    call(&e.app, "POST", &format!("/api/sessions/{sid}/messages"), ROOT, Some(body)).await;

    for _ in 0..3000 {
        if recorded(&e, &sid).await.iter().filter(|r| r.kind == "turn").count() == 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rows = recorded(&e, &sid).await;
    assert_eq!(rows.iter().filter(|r| r.kind == "turn").count(), 5);
    assert!(rows.iter().any(|r| r.status == "failed" && r.error_class.as_deref() == Some("call_failed")), "{rows:?}");

    let table = table_text(&e.db);
    assert!(table.contains("qwen3") && !table.contains(CANARY), "{table}");
    let (st, doc) = call(&e.app, "GET", &format!("/api/trace/export?session_id={sid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!doc.contains(CANARY), "{doc}");
    let (_, screen) = call(&e.app, "GET", &format!("/api/trace/turns?session_id={sid}"), ROOT, None).await;
    assert!(!screen.contains(CANARY), "{screen}");
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("trace_log_export"), "{audit}");
    let trace_audit: Vec<Value> =
        e.db.list_audit_log().unwrap().into_iter().filter(|a| a["tool_name"].as_str().unwrap().starts_with("trace_log")).collect();
    assert!(!serde_json::to_string(&trace_audit).unwrap().contains(CANARY));
    let logged = logs.text();
    assert!(logged.contains("small_window_profile_applied"), "the turns were not logged: {logged}");
    let ours: Vec<&str> = logged.lines().filter(|l| l.contains("trac")).collect();
    assert!(ours.iter().all(|l| !l.contains(CANARY)), "{ours:?}");
}

#[test]
fn a_name_from_an_address_that_still_has_an_at_sign_is_dropped() {
    let login = ["made-up-user", ":", "made-up-word"].concat();
    let addresses = [
        format!("https://{login}@localhost"),
        format!("http://{login}@buildbox/"),
        format!("//{login}@localhost"),
        format!("https://{login}@localhost?x=1"),
        // A login that holds the mark that starts a query or a fragment.
        format!("https://{login}?more@localhost"),
        format!("https://{login}#more@localhost"),
        format!("https://{login}?more@localhost/v1/model-x"),
        format!("https://{login}#more@localhost/v1/model-x"),
    ];
    for (n, address) in addresses.iter().enumerate() {
        assert!(clean_model(address).is_none(), "address {n} was kept");
    }
    let named = clean_model(&format!("https://{login}@localhost/v1/model-x"));
    assert!(named.as_deref() == Some("model-x"), "the name after the address is not kept");
    assert_eq!(clean_model("model@version").as_deref(), Some("model@version"));
}

#[test]
fn model_names_that_look_like_paths_or_addresses_keep_only_the_last_part() {
    for (raw, want) in [
        ("qwen3:8b", Some("qwen3:8b")),
        ("meta-llama/Llama-3-8B", Some("meta-llama/Llama-3-8B")),
        ("/home/someone/models/a.gguf", Some("a.gguf")),
        (r"C:\Users\someone\MyModel.gguf", Some("MyModel.gguf")),
        (r"C:\Users\someone\My Model.gguf", None),
        ("gpuhost.corp.example/a", Some("a")),
        ("localhost/a", Some("a")),
        ("jane.doe/private-model", Some("private-model")),
        ("ft:gpt-4o:my-company:custom:abc", Some("ft:gpt-4o:my-company:custom:abc")),
        ("arn:aws:bedrock:us-east-1:123456789012:custom-model/x", None),
        ("jane@corp.example", None),
        ("a\u{202e}b", None),
        ("what_is_my_salary?", None),
        ("two words", None),
        ("~/models/a", Some("a")),
        ("models/a.gguf", Some("a.gguf")),
        ("http://10.0.0.5:8080/v1/a?key=zzz", Some("a")),
        ("10.0.0.5:8080/a", Some("a")),
        ("10.0.0.5", None),
        ("", None),
    ] {
        assert_eq!(clean_model(raw).as_deref(), want, "{raw}");
    }
    assert_eq!(clean_model(&"m".repeat(101)), None);
    assert!(clean_model(&"m".repeat(100)).is_some());
}

#[tokio::test]
async fn switched_off_nothing_is_written() {
    let e = env();
    let sid = chat(&e, "c");
    let url = engine(Engine::Replies, "x").await;
    let (_, v) = call(&e.app, "GET", "/api/trace/status", ROOT, None).await;
    assert!(v.contains("\"enabled\":true"), "{v}");
    let (st, v) = call(&e.app, "PUT", "/api/trace/enabled", ROOT, Some(json!({ "enabled": false }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(send(&e, &sid, &url, false, "hi").await.0, StatusCode::OK);
    assert_eq!(send(&e, &sid, &url, true, "hi").await.0, StatusCode::OK);
    Recorder::global().flush();
    assert_eq!(store::count(&e.db).unwrap(), 0);
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("trace_log_switch") && audit.contains("enabled=false"), "{audit}");
}

fn span(n: i64) -> Span {
    Span {
        trace_id: format!("{n:032x}"),
        span_id: format!("{n:016x}"),
        parent_id: None,
        session_id: "s".into(),
        kind: Kind::Turn,
        status: Status::Running,
        start_ns: n,
        duration_ns: None,
        attrs: Attrs::default(),
    }
}

fn file(e: &Env) -> Arc<Path> {
    store::file_if_enabled(&e.db).expect("tracing is on")
}

/// Another process in the middle of a write: the file cannot be written until
/// this is committed.
fn hold_write_lock(e: &Env) -> rusqlite::Connection {
    let other = rusqlite::Connection::open(e._dir.path().join("harness.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    other
}

const LONG: Duration = Duration::from_secs(120);

/// Only Windows can turn this red: it cannot delete a database that is still
/// open.
#[test]
fn the_writer_does_not_keep_a_test_database_open() {
    let e = env();
    let recorder = Recorder::new(8, store::MAX_SPANS, LONG);
    recorder.record(&file(&e), span(1));
    recorder.flush();
    let folder = e._dir.path().to_path_buf();
    drop(e);
    assert!(!folder.exists(), "the test's folder was left behind");
}

/// The writer's loop lets go after each span in test builds, so what reuses a
/// connection for the same file is held here.
#[test]
fn a_second_span_for_the_same_file_uses_the_same_connection() {
    let e = env();
    let file = file(&e);
    let mut open = None;
    store::write_to(&mut open, &file, &span(1), store::MAX_SPANS, LONG).unwrap();
    // A temporary table lasts only as long as its connection.
    open.as_ref().unwrap().1.execute_batch("CREATE TEMP TABLE same (x)").unwrap();
    store::write_to(&mut open, &file, &span(2), store::MAX_SPANS, LONG).unwrap();
    open.as_ref().unwrap().1.execute_batch("DROP TABLE temp.same").unwrap();
}

#[test]
fn a_full_queue_drops_and_counts_without_waiting() {
    let e = env();
    let file = file(&e);
    let recorder = Arc::new(Recorder::new(2, store::MAX_SPANS, LONG));
    let other = hold_write_lock(&e);
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = recorder.clone();
    std::thread::spawn(move || {
        for n in 0..10 {
            sender.record(&file, span(n));
        }
        let _ = tx.send(());
    });
    // Generous: only a sender that waits for the writer can miss it.
    rx.recv_timeout(Duration::from_secs(60)).expect("recording waited for the writer");
    // One may be with the writer and two queued.
    assert!(recorder.dropped() >= 7, "{}", recorder.dropped());
    other.execute_batch("COMMIT").unwrap();
    recorder.flush();
    assert_eq!(store::count(&e.db).unwrap() as u64 + recorder.dropped(), 10);
}

#[test]
fn a_busy_database_does_not_hold_up_the_gateway() {
    let e = env();
    let file = file(&e);
    let recorder = Recorder::new(8, store::MAX_SPANS, LONG);
    let other = hold_write_lock(&e);
    recorder.record(&file, span(1));
    while recorder.started() == 0 {
        std::thread::yield_now();
    }
    // Only gives a writer that wrongly shares the connection time to take it.
    std::thread::sleep(Duration::from_millis(300));
    e.db.get_session("x").unwrap();
    // The read is back and the writer is still waiting: it gave nothing up.
    assert_eq!((recorder.dropped(), store::count(&e.db).unwrap()), (0, 0));
    other.execute_batch("COMMIT").unwrap();
    recorder.flush();
    assert_eq!(store::count(&e.db).unwrap(), 1);
}

#[test]
fn what_cannot_be_written_is_counted_as_dropped() {
    let e = env();
    let file = file(&e);
    let recorder = Recorder::new(8, store::MAX_SPANS, Duration::from_millis(10));
    let other = hold_write_lock(&e);
    recorder.record(&file, span(1));
    recorder.flush();
    assert_eq!(recorder.dropped(), 1);
    other.execute_batch("COMMIT").unwrap();
    assert_eq!(store::count(&e.db).unwrap(), 0);
}

#[test]
fn only_the_newest_spans_are_kept() {
    let e = env();
    for n in 0..12 {
        store::write(&e.db, &span(n), 5).unwrap();
    }
    let starts: Vec<i64> = store::spans(&e.db, None, 0, i64::MAX).unwrap().iter().map(|r| r.start_ns).collect();
    assert_eq!(starts, vec![7, 8, 9, 10, 11]);
}

#[test]
fn a_span_left_running_by_an_earlier_process_is_interrupted() {
    let e = env();
    let now = chrono::Utc::now().timestamp_nanos_opt().unwrap();
    store::write(&e.db, &span(now), store::MAX_SPANS).unwrap();
    store::write(&e.db, &span(now + 1), store::MAX_SPANS).unwrap();
    e.db.with_conn(|c| {
        c.execute("UPDATE trace_spans SET run_id = 'earlier' WHERE start_ns = ?1", [now])?;
        Ok(())
    })
    .unwrap();
    let rows = store::spans(&e.db, Some("s"), 0, i64::MAX).unwrap();
    assert_eq!(rows[0].status, "interrupted");
    assert_eq!(rows[0].error_class.as_deref(), Some("interrupted"));
    assert_eq!(rows[0].duration_ns, None);
    assert_eq!(rows[1].status, "running");
    let doc = export::otlp(&rows[..1]);
    assert!(doc["resourceSpans"][0]["scopeSpans"][0]["spans"][0].get("endTimeUnixNano").is_none(), "{doc}");
}

#[tokio::test]
async fn stopping_a_streamed_reply_closes_its_spans_as_cancelled() {
    let e = env();
    let sid = chat(&e, "c");
    let url = engine(Engine::Hangs, "x").await;
    let uri = format!("/api/sessions/{sid}/messages/stream");
    let res = e.app.clone().oneshot(request("POST", &uri, ROOT, Some(message("hi", &url)))).await.unwrap();
    let mut body = res.into_body().into_data_stream();
    let mut seen = String::new();
    while !seen.contains("event: delta") {
        let chunk = tokio::time::timeout(Duration::from_secs(60), body.next()).await.expect("a delta").expect("open").unwrap();
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{sid}/cancel"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let rows = recorded(&e, &sid).await;
    assert_nested(&rows);
    for kind in ["turn", "model_call"] {
        let r = of(&rows, kind);
        assert_eq!((r.status.as_str(), r.error_class.as_deref()), ("cancelled", Some("cancelled")), "{kind}");
    }
}

#[tokio::test]
async fn a_request_refused_before_sending_says_so() {
    for stream in [false, true] {
        let e = env();
        let sid = chat(&e, "c");
        let tail = if stream { "/stream" } else { "" };
        let body = json!({ "text": "hi", "provider": "claude", "model_id": "claude-test", "privacy_class": "local_only" });
        call(&e.app, "POST", &format!("/api/sessions/{sid}/messages{tail}"), ROOT, Some(body)).await;
        let rows = recorded(&e, &sid).await;
        let turn = of(&rows, "turn");
        assert_eq!(turn.status, "refused", "{stream} {rows:?}");
        assert!(matches!(turn.error_class.as_deref(), Some("refused_before_sending" | "spend_refused")), "{rows:?}");
        assert!(rows.iter().all(|r| r.left_computer != Some(true)), "{rows:?}");
    }
}

#[tokio::test]
async fn only_the_owner_can_read_switch_or_export() {
    let e = env();
    let sid = chat(&e, "c");
    let (agent, agent_token) = crate::principal::issue_agent(
        &e.db,
        &crate::principal::IssueAgent {
            agent_id: "helper".into(),
            session_id: sid.clone(),
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone_token) = crate::principal::issue_device(
        &e.db,
        &crate::principal::IssueDevice {
            name: "phone".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();
    let routes = [
        ("GET", "/trace/status".to_string(), None),
        ("PUT", "/trace/enabled".to_string(), Some(json!({ "enabled": false }))),
        ("GET", format!("/trace/turns?session_id={sid}"), None),
        ("GET", format!("/trace/export/preview?session_id={sid}"), None),
        ("GET", format!("/trace/export?session_id={sid}"), None),
    ];
    // The handlers check for themselves, without the middleware in front.
    let bare = super::routes()
        .layer(axum::Extension(Principal::Agent(agent)))
        .with_state(e.state.clone());
    for (method, path, body) in &routes {
        for token in [&agent_token, &phone_token] {
            let (st, v) = call(&e.app, method, &format!("/api{path}"), token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path} {v}");
        }
        let (st, v) = call(&bare, method, path, ROOT, body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path} {v}");
    }
    assert!(store::enabled(&e.db));
}

#[tokio::test]
async fn the_export_is_otlp_json_and_shows_what_it_holds_first() {
    let e = env();
    let sid = chat(&e, "c");
    let url = engine(Engine::Replies, "x").await;
    assert_eq!(send(&e, &sid, &url, false, "hi").await.0, StatusCode::OK);
    recorded(&e, &sid).await;
    let (st, v) = call(&e.app, "GET", &format!("/api/trace/export/preview?session_id={sid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let v: Value = serde_json::from_str(&v).unwrap();
    assert_eq!((v["spans"].as_i64(), v["turns"].as_i64(), v["chats"].as_i64()), (Some(2), Some(1), Some(1)));
    let fields: Vec<&str> = v["fields"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
    assert!(fields.contains(&"gen_ai.request.model") && !fields.contains(&"gen_ai.conversation.compacted"), "{fields:?}");
    // A reply made after the preview is not in the download it describes.
    let upto = v["upto"].as_str().unwrap().replace('+', "%2B");
    assert_eq!(send(&e, &sid, &url, false, "later").await.0, StatusCode::OK);
    recorded(&e, &sid).await;
    let (st, shown) = call(&e.app, "GET", &format!("/api/trace/export?session_id={sid}&to={upto}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{shown}");
    assert_eq!(shown.matches("\"spanId\"").count(), 2, "{shown}");
    assert_eq!(call(&e.app, "GET", "/api/trace/export", ROOT, None).await.0, StatusCode::BAD_REQUEST);
    let uri = "/api/trace/export?from=2000-01-01T00:00:00Z&to=2200-01-01T00:00:00Z";
    let (st, doc) = call(&e.app, "GET", uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{doc}");
    let doc: Value = serde_json::from_str(&doc).unwrap();
    let spans = doc["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 4);
    for s in spans {
        assert_eq!((s["traceId"].as_str().unwrap().len(), s["spanId"].as_str().unwrap().len()), (32, 16));
        assert!(s["endTimeUnixNano"].as_str().unwrap().parse::<u64>().unwrap() >= s["startTimeUnixNano"].as_str().unwrap().parse().unwrap());
        for a in s["attributes"].as_array().unwrap() {
            assert!(export::FIELDS.contains(&a["key"].as_str().unwrap()), "{a}");
        }
    }
}

#[test]
fn the_preview_list_names_every_field_a_span_can_write() {
    // Every column is filled. There is no `..`, so a new one has to be added here.
    let row = |kind: &str| Row {
        span_id: "0123456789abcdef".into(),
        trace_id: "0123456789abcdef0123456789abcdef".into(),
        parent_id: Some("fedcba9876543210".into()),
        session_id: "s".into(),
        kind: kind.into(),
        status: "declined".into(),
        start_ns: 1,
        duration_ns: Some(1),
        provider: Some("claude".into()),
        model_asked: Some("asked".into()),
        model_served: Some("served".into()),
        input_tokens: Some(1),
        output_tokens: Some(1),
        cached_tokens: Some(1),
        ttft_ms: Some(1.0),
        ttft_source: Some("measured".into()),
        error_class: Some("provider_declined".into()),
        retry_count: Some(1),
        harness_version: "1".into(),
        privacy_class: Some("api_ok".into()),
        left_computer: Some(true),
        decline_category: Some("other".into()),
        served_tracked: true,
        origin: Some("team".into()),
    };
    // Some fields are written for one kind of span only.
    let rows = [row("turn"), row("model_call"), row("compaction")];
    let doc = export::otlp(&rows);
    let written: std::collections::BTreeSet<&str> = doc["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["attributes"].as_array().unwrap())
        .map(|a| a["key"].as_str().unwrap())
        .collect();
    let listed: std::collections::BTreeSet<&str> = export::FIELDS.iter().copied().collect();
    assert_eq!(written, listed);
    assert_eq!(export::present_fields(&rows), export::FIELDS);
}

#[test]
fn the_module_has_no_way_to_send_anything() {
    for source in [include_str!("mod.rs"), include_str!("store.rs"), include_str!("export.rs"), include_str!("routes.rs")] {
        for name in ["reqwest", "TcpStream", "UdpSocket", "hyper::", "http_client"] {
            assert!(!source.contains(name), "{name}");
        }
    }
}

#[tokio::test]
async fn an_engine_that_is_not_running_is_a_failure_not_a_refusal() {
    let e = env();
    for stream in [false, true] {
        let sid = chat(&e, "c");
        send(&e, &sid, crate::providers::DEAD_ADDRESS, stream, "hi").await;
        let rows = recorded(&e, &sid).await;
        for kind in ["turn", "model_call"] {
            let r = of(&rows, kind);
            assert_eq!(
                (r.status.as_str(), r.error_class.as_deref()),
                ("failed", Some("engine_unreachable")),
                "stream={stream} {kind}"
            );
        }
        assert_eq!(of(&rows, "model_call").left_computer, Some(false));
    }
}

#[tokio::test]
async fn nothing_says_a_request_left_before_it_was_sent() {
    for (endpoint, want) in [("http://192.168.1.5:11434", None), ("http://127.0.0.1:11434", Some(false))] {
        let e = env();
        let sid = chat(&e, "c");
        let turn = super::Turn::start(&e.db, &sid, "ollama", "qwen3", "api_ok");
        let req = crate::providers::GenerationRequest {
            provider: "ollama".into(),
            model_id: "qwen3".into(),
            endpoint: Some(endpoint.into()),
            privacy_class: "api_ok".into(),
            explanation_level: "Simple".into(),
            messages: vec![],
            temperature: 0.1,
            max_tokens: 5,
            context_limit: 4096,
        };
        let task = tokio::spawn(turn.scope(async move {
            super::call_started(&req);
            std::future::pending::<()>().await
        }));
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        let rows = recorded(&e, &sid).await;
        assert_eq!(of(&rows, "model_call").left_computer, want, "{endpoint}");
    }
}

#[tokio::test]
async fn only_a_reply_shows_that_a_request_left_this_computer() {
    let reply = crate::providers::GenerationResponse {
        text: "ok".into(),
        metrics: Default::default(),
        model_used: "m".into(),
        provider_used: "claude".into(),
    };
    for (sent, answered, want) in [(true, true, Some(true)), (true, false, None), (false, false, Some(false))] {
        let e = env();
        let sid = chat(&e, "c");
        let turn = super::Turn::start(&e.db, &sid, "claude", "m", "api_ok");
        let req = crate::providers::GenerationRequest {
            provider: "claude".into(),
            model_id: "m".into(),
            endpoint: None,
            privacy_class: "api_ok".into(),
            explanation_level: "Simple".into(),
            messages: vec![],
            temperature: 0.1,
            max_tokens: 5,
            context_limit: 4096,
        };
        let reply = answered.then_some(&reply);
        turn.scope(async move {
            super::call_started(&req);
            super::call_finished(reply, sent, false, None);
        })
        .await;
        let rows = recorded(&e, &sid).await;
        assert_eq!(of(&rows, "model_call").left_computer, want, "sent={sent} answered={answered}");
    }
}

#[tokio::test]
async fn a_reply_that_could_not_be_saved_is_not_ok() {
    for stream in [false, true] {
        let e = env();
        let sid = chat(&e, "c");
        let url = engine(Engine::Replies, "x").await;
        e.db.with_conn(|c| {
            c.execute_batch(
                "CREATE TRIGGER no_reply BEFORE INSERT ON events WHEN NEW.actor_kind = 'assistant'
                 BEGIN SELECT RAISE(ABORT, 'no'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        send(&e, &sid, &url, stream, "hi").await;
        let rows = recorded(&e, &sid).await;
        let turn = of(&rows, "turn");
        assert_eq!((turn.status.as_str(), turn.error_class.as_deref()), ("failed", Some("internal")), "stream={stream}");
    }
}

#[tokio::test]
async fn stop_that_beats_saving_the_reply_is_cancelled() {
    let e = env();
    let sid = chat(&e, "c");
    let url = engine(Engine::Replies, "x").await;
    let (runs, id) = (e.state.agents.runs.clone(), sid.clone());
    super::after_reply().lock().unwrap().insert(
        sid.clone(),
        Box::new(move || {
            runs.cancel(&id);
        }),
    );
    send(&e, &sid, &url, true, "hi").await;
    let rows = recorded(&e, &sid).await;
    let turn = of(&rows, "turn");
    assert_eq!((turn.status.as_str(), turn.error_class.as_deref()), ("cancelled", Some("cancelled")), "{rows:?}");
}

#[test]
fn a_switch_that_cannot_be_read_counts_as_off() {
    let e = env();
    store::set_enabled(&e.db, false).unwrap();
    e.db.with_conn(|c| {
        c.execute_batch("ALTER TABLE settings RENAME TO moved")?;
        Ok(())
    })
    .unwrap();
    assert!(!store::enabled(&e.db));
    assert!(store::file_if_enabled(&e.db).is_none());
}

#[tokio::test]
async fn a_span_that_starts_after_switching_off_is_not_written() {
    let e = env();
    let sid = chat(&e, "c");
    let turn = super::Turn::start(&e.db, &sid, "ollama", "qwen3", "api_ok");
    Recorder::global().flush();
    store::set_enabled(&e.db, false).unwrap();
    turn.prepared(true);
    drop(turn);
    let rows = recorded(&e, &sid).await;
    assert_eq!(rows.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["turn"]);
}

#[tokio::test]
async fn no_text_means_no_first_token_time() {
    let thinking = json!({ "choices": [ { "delta": { "content": "<think>only thoughts</think>" } } ] });
    for body in ["data: [DONE]\n\n".to_string(), format!("data: {thinking}\n\ndata: [DONE]\n\n")] {
        let e = env();
        let sid = chat(&e, "c");
        let url = fixed_engine(body).await;
        send(&e, &sid, &url, true, "hi").await;
        let rows = recorded(&e, &sid).await;
        let call = of(&rows, "model_call");
        assert_eq!((call.status.as_str(), call.ttft_ms, call.ttft_source.as_deref()), ("ok", None, None));
    }
    // The built-in engine's delay is made up.
    let e = env();
    let sid = chat(&e, "c");
    let body = json!({ "text": "hi", "provider": "local_builtin", "model_id": "qwen3", "privacy_class": "local_only" });
    let (st, out) = call(&e.app, "POST", &format!("/api/sessions/{sid}/messages"), ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let rows = recorded(&e, &sid).await;
    assert_eq!((of(&rows, "model_call").ttft_ms, of(&rows, "model_call").status.as_str()), (None, "ok"));
}

/// An engine that streams exactly `body`.
async fn fixed_engine(body: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let mut buf = vec![0u8; 65536];
            let _ = sock.read(&mut buf).await;
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(out.as_bytes()).await;
            let _ = sock.flush().await;
            let _ = sock.read(&mut buf).await;
        }
    });
    format!("http://{addr}")
}

#[test]
fn a_span_running_past_the_run_limit_has_no_recorded_end() {
    let e = env();
    let now = chrono::Utc::now().timestamp_nanos_opt().unwrap();
    store::write(&e.db, &span(1), store::MAX_SPANS).unwrap();
    store::write(&e.db, &span(now), store::MAX_SPANS).unwrap();
    let rows = store::spans(&e.db, Some("s"), 0, i64::MAX).unwrap();
    let statuses: Vec<&str> = rows.iter().map(|r| r.status.as_str()).collect();
    assert_eq!(statuses, ["end_not_recorded", "running"]);
}

#[tokio::test]
async fn temp_chat_writes_zero_trace_spans_and_context_rows() {
    let e = env();
    let url = engine(Engine::Replies, "TEMPCANARY").await;
    let (st, out) = call(
        &e.app,
        "POST",
        "/api/temp-chat/reply",
        ROOT,
        Some(json!({
            "provider": "ollama",
            "model_id": "qwen3",
            "endpoint": url,
            "messages": [{ "role": "user", "content": "TEMPCANARY secret prompt" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    Recorder::global().flush();

    let span_count = store::count(&e.db).unwrap();
    let context_count: i64 = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM context_requests", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(span_count, 0, "temp chat must leave 0 rows in trace_spans");
    assert_eq!(context_count, 0, "temp chat must leave 0 rows in context_requests");

    let doc = export::otlp(&store::spans(&e.db, None, 0, i64::MAX).unwrap()).to_string();
    assert!(!doc.contains("TEMPCANARY"), "{doc}");
}
