//! Loopback only: the "model" is the built-in stand-in or a counting server on
//! this computer. No real provider is called.

use super::{explain_too_long, outlook, threshold, Outlook, State, Target, CANNOT_HELP, COMPACTED, PINNED_TOO_MUCH};
use crate::api::AppState;
use crate::context_view::compose::{finish, Part};
use crate::context_view::store as context;
use crate::db::{Database, EventRecord};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value as Json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

struct Env {
    db: Database,
    state: AppState,
    app: Router,
    /// Last, so it is dropped after the databases in it are closed.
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

/// Windows refuses to delete a folder whose database is still open.
#[test]
fn the_test_folder_goes_with_its_environment() {
    let e = env();
    let folder = e._dir.path().to_path_buf();
    drop(e);
    assert!(!folder.exists(), "{}", folder.display());
}

async fn call_as(e: &Env, token: &str, method: &str, uri: &str, body: Option<Json>) -> (StatusCode, String) {
    let b = Request::builder()
        .method(method)
        .uri(format!("/api{uri}"))
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn call(e: &Env, method: &str, uri: &str, body: Option<Json>) -> (StatusCode, Json) {
    let (status, text) = call_as(e, ROOT, method, uri, body).await;
    (status, serde_json::from_str(&text).unwrap_or(Json::String(text)))
}

/// A text the estimate counts as exactly `tokens`.
fn text(tokens: usize) -> String {
    "x".repeat((tokens as f64 * 3.8) as usize)
}

fn chat_with(e: &Env, provider: &str, model: &str, privacy: &str) -> String {
    e.db.create_session("t", privacy, model, provider, "Auto", "Simple", "native").unwrap().id
}

fn chat(e: &Env) -> String {
    chat_with(e, "local_builtin", "m", "local_only")
}

fn add(e: &Env, sid: &str, kind: &str, tokens: usize, pinned: bool) -> EventRecord {
    let (actor, event) = match kind {
        "tool" => ("tool", "tool_output"),
        other => (other, "message"),
    };
    e.db.append_event(sid, actor, "x", event, json!({ "text": text(tokens), "tool": "t" }), pinned).unwrap()
}

/// `tokens` in messages short enough that no small window cuts them.
fn bulk(e: &Env, sid: &str, kind: &str, tokens: usize, pinned: bool) {
    for _ in 0..tokens / 1_000 {
        add(e, sid, kind, 1_000, pinned);
    }
    if tokens % 1_000 > 0 {
        add(e, sid, kind, tokens % 1_000, pinned);
    }
}

/// `n` messages of `tokens` each, user and assistant in turn.
fn seed(e: &Env, sid: &str, n: usize, tokens: usize) {
    for i in 0..n {
        add(e, sid, if i % 2 == 0 { "user" } else { "assistant" }, tokens, false);
    }
}

fn events(e: &Env, sid: &str) -> Vec<EventRecord> {
    e.db.list_events_since(sid, 0).unwrap()
}

fn summaries(e: &Env, sid: &str) -> Vec<EventRecord> {
    events(e, sid).into_iter().filter(|ev| ev.event_type == "compaction_summary").collect()
}

async fn send(e: &Env, sid: &str, window: Option<i64>) -> Json {
    let (status, v) = call(e, "POST", &format!("/sessions/{sid}/messages"), Some(json!({ "text": "hi", "context_limit": window }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

async fn look(e: &Env, sid: &str, window: Option<i64>) -> Outlook {
    let target = Target { provider: "local_builtin", model: "m", stated: window, endpoint: None };
    outlook(&e.state, sid, &target).await.unwrap()
}

#[test]
fn the_threshold_is_the_lowest_of_share_room_and_limit() {
    // A large window: 85%. A small one: a quarter is kept for the reply.
    assert_eq!(threshold(200_000, None), 170_000);
    assert_eq!(threshold(20_000, None), 15_904);
    assert_eq!(threshold(8_000, None), 6_000);
    assert_eq!(threshold(200_000, Some(50_000)), 50_000);
    assert_eq!(threshold(8_000, Some(50_000)), 6_000);
}

#[tokio::test]
async fn the_states_change_at_the_threshold_itself() {
    let e = env();
    // The message being sent counts too, one token at the least, so each
    // change comes one token of history earlier.
    for (window, at) in [(8_000_i64, 6_000_usize), (200_000, 170_000)] {
        let sid = chat(&e);
        seed(&e, &sid, 6, 100);
        let soon = at * 9 / 10;
        bulk(&e, &sid, "user", soon - 600 - 2, false);
        assert_eq!(look(&e, &sid, Some(window)).await.state, State::Ok);
        add(&e, &sid, "assistant", 1, false);
        assert_eq!(look(&e, &sid, Some(window)).await.state, State::Soon);
        bulk(&e, &sid, "user", at - soon - 1, false);
        assert_eq!(look(&e, &sid, Some(window)).await.state, State::Soon);
        add(&e, &sid, "assistant", 1, false);
        let now = look(&e, &sid, Some(window)).await;
        assert_eq!((now.threshold, now.next_message_tokens), (Some(at as i64), at as i64 - 1));
        assert_eq!(now.state, State::NextMessage, "{}", now.message);
    }
}

#[tokio::test]
async fn an_unknown_window_never_compacts_and_says_so() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 30, 1_000);
    let v = send(&e, &sid, None).await;
    assert!(v["compaction"].is_null() && v["auto_compaction_notice"].is_null(), "{v}");
    assert!(summaries(&e, &sid).is_empty());
    let (st, v) = call(&e, "GET", &format!("/sessions/{sid}/autocompact"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["outlook"]["state"], "unknown_window", "{v}");
    assert!(v["outlook"]["message"].as_str().unwrap().contains("unknown"), "{v}");
    assert!(v["outlook"]["window"]["value"].is_null() && v["outlook"]["threshold"].is_null(), "{v}");
    assert!(v["outlook"]["next_message_tokens"].as_i64().unwrap() > 30_000, "{v}");
    // A large window that is known is not cut at the old guess either.
    let v = send(&e, &sid, Some(200_000)).await;
    assert!(v["compaction"].is_null(), "{v}");
    // Compacting by hand still works.
    let (st, v) = call(&e, "POST", &format!("/sessions/{sid}/compact"), None).await;
    assert_eq!((st, v["ok"].as_bool()), (StatusCode::OK, Some(true)), "{v}");
}

#[tokio::test]
async fn a_send_over_the_threshold_compacts_and_says_so_streamed_too() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 12, 600);
    let v = send(&e, &sid, Some(8_000)).await;
    assert!(v["compaction"]["snapshot_id"].is_string(), "{v}");
    assert_eq!(v["auto_compaction_notice"], COMPACTED);

    let sid = chat(&e);
    seed(&e, &sid, 12, 600);
    let body = json!({ "text": "hi", "context_limit": 8_000 });
    let (st, frames) = call_as(&e, ROOT, "POST", &format!("/sessions/{sid}/messages/stream"), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{frames}");
    assert_eq!(summaries(&e, &sid).len(), 1, "{frames}");
    assert!(frames.contains(COMPACTED), "{frames}");
}

#[tokio::test]
async fn off_and_limits_are_the_owners() {
    let e = env();
    let sid = chat(&e);
    let own = format!("/sessions/{sid}/autocompact");
    seed(&e, &sid, 12, 600);
    let (st, _) = call(&e, "PUT", "/autocompact", Some(json!({ "enabled": false }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(send(&e, &sid, Some(8_000)).await["compaction"].is_null());
    assert_eq!(look(&e, &sid, Some(8_000)).await.state, State::Off);
    // The chat's own choice wins.
    call(&e, "PUT", &own, Some(json!({ "enabled": true }))).await;
    assert!(send(&e, &sid, Some(8_000)).await["compaction"].is_object());

    // The lower of the two limits, and never above what the window allows.
    for (global, chat_limit, at) in [(3_000, 5_000, 3_000), (3_000, 2_000, 2_000), (50_000, 40_000, 6_000)] {
        call(&e, "PUT", "/autocompact", Some(json!({ "limit_tokens": global }))).await;
        call(&e, "PUT", &own, Some(json!({ "limit_tokens": chat_limit }))).await;
        assert_eq!(look(&e, &sid, Some(8_000)).await.threshold, Some(at));
    }
    let (st, _) = call(&e, "PUT", &own, Some(json!({ "limit_tokens": 0 }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let agent = crate::principal::issue_agent(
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
    .unwrap()
    .1;
    for (method, uri) in [("GET", "/autocompact"), ("PUT", "/autocompact"), ("GET", own.as_str()), ("PUT", own.as_str())] {
        let (st, _) = call_as(&e, &agent, method, uri, Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

#[tokio::test]
async fn put_back_messages_stay_until_it_is_turned_on_again() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 12, 600);
    let v = send(&e, &sid, Some(8_000)).await;
    let snapshot = v["compaction"]["snapshot_id"].as_str().unwrap().to_string();
    let (st, v) = call(&e, "POST", &format!("/compaction/{snapshot}/undo"), Some(json!({ "session_id": sid }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(send(&e, &sid, Some(8_000)).await["compaction"].is_null());
    assert!(events(&e, &sid).iter().all(|ev| ev.event_type != "message" || !ev.compacted));
    let now = look(&e, &sid, Some(8_000)).await;
    assert_eq!(now.state, State::Off);
    assert!(now.message.contains("paused"), "{}", now.message);
    // A new limit alone does not end the pause.
    let own = format!("/sessions/{sid}/autocompact");
    call(&e, "PUT", &own, Some(json!({ "limit_tokens": 4_000 }))).await;
    assert!(send(&e, &sid, Some(8_000)).await["compaction"].is_null());
    call(&e, "PUT", &own, Some(json!({ "enabled": true }))).await;
    assert!(send(&e, &sid, Some(8_000)).await["compaction"].is_object());
}

#[tokio::test]
async fn an_earlier_summary_keeps_its_lines_in_the_next() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 12, 600);
    send(&e, &sid, Some(8_000)).await;
    let first = summaries(&e, &sid).remove(0);
    seed(&e, &sid, 12, 600);
    let v = send(&e, &sid, Some(8_000)).await;
    assert!(v["compaction"].is_object(), "{v}");
    let all = summaries(&e, &sid);
    assert_eq!(all.len(), 2);
    assert!(all[0].compacted && !all[1].compacted, "one summary is sent");
    assert_eq!(all[0].payload, first.payload);
    let old = first.payload["summary"]["lines"].as_array().unwrap();
    let new = all[1].payload["summary"]["lines"].as_array().unwrap();
    assert!(!old.is_empty() && new.starts_with(old), "{new:?}");
    assert!(new.iter().all(|l| !l.as_str().unwrap().contains("summary:")), "{new:?}");
    let text = all[1].payload["text"].as_str().unwrap();
    let from = first.payload["range_seq"][0].as_i64().unwrap();
    assert!(text.starts_with(&format!("[Earlier messages #{from}-")), "{text}");
    assert!(text.contains(&format!("({} messages)", new.len())), "{text}");
}
#[tokio::test]
async fn pinned_and_recent_messages_over_the_threshold_are_left_alone() {
    let e = env();
    let sid = chat(&e);
    bulk(&e, &sid, "user", 6_500, true);
    seed(&e, &sid, 8, 100);
    let mut said = Vec::new();
    for window in [8_000, 8_000, 200_000, 8_000] {
        let v = send(&e, &sid, Some(window)).await;
        assert!(v["compaction"].is_null(), "{v}");
        said.push(v["auto_compaction_notice"].clone());
    }
    // Once, and again after the chat was back under the threshold.
    assert_eq!(said, [json!(CANNOT_HELP), Json::Null, Json::Null, json!(CANNOT_HELP)]);
    assert!(summaries(&e, &sid).is_empty());
    // Where folding frees a good part of the window it is done, although
    // the chat stays over.
    let sid = chat(&e);
    bulk(&e, &sid, "user", 6_500, true);
    seed(&e, &sid, 12, 600);
    let v = send(&e, &sid, Some(8_000)).await;
    assert!(v["compaction"].is_object(), "{v}");
}

#[test]
fn a_tool_result_stays_with_the_message_before_it() {
    let e = env();
    let folded = |sid: &str| events(&e, sid).iter().filter(|ev| ev.event_type != "compaction_summary").map(|ev| ev.compacted).collect::<Vec<_>>();
    let compact = |sid: &str| {
        let opts = crate::runtime::CompactOptions::new(8_000, 0.0, true);
        crate::runtime::maybe_compact(&e.db, sid, &opts).unwrap().unwrap();
    };
    // The last four begin with a result: its call stays too.
    let sid = chat(&e);
    for kind in ["user", "assistant", "user", "assistant", "tool", "user", "assistant", "user"] {
        add(&e, &sid, kind, 10, false);
    }
    compact(&sid);
    assert_eq!(folded(&sid), [true, true, true, false, false, false, false, false]);
    // A pinned result keeps its call.
    let sid = chat(&e);
    add(&e, &sid, "user", 10, false);
    add(&e, &sid, "assistant", 10, false);
    add(&e, &sid, "tool", 10, true);
    seed(&e, &sid, 4, 10);
    compact(&sid);
    assert_eq!(folded(&sid), [true, false, false, false, false, false, false]);
}

#[tokio::test]
async fn nothing_is_moved_under_a_reply_being_written() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 12, 600);
    let epoch = e.state.agents.runs.begin(&sid).unwrap();
    let (st, v) = call(&e, "POST", &format!("/sessions/{sid}/compact"), None).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::CONFLICT, Some("working")), "{v}");
    e.state.agents.runs.abandon(&sid, &epoch);
    e.db.update_session_status(&sid, "running").unwrap();
    let (st, _) = call(&e, "POST", &format!("/sessions/{sid}/compact"), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(send(&e, &sid, Some(8_000)).await["compaction"].is_null());
    assert!(summaries(&e, &sid).is_empty());
}

/// What the context view would have recorded for a reply.
fn report(e: &Env, sid: &str, seq: i64, input: i64) {
    report_sized(e, sid, seq, input, 380);
}

/// The same for a request recorded as `bytes` long.
fn report_sized(e: &Env, sid: &str, seq: i64, input: i64, bytes: u64) {
    context::insert(
        &e.db,
        &context::NewRequest {
            session_id: sid.into(),
            user_seq: seq,
            provider: "local_builtin".into(),
            model_asked: "m".into(),
            context_limit: 8_000,
            limit_stated: true,
            composition: finish(&[(Part::CurrentMessage, bytes)], bytes, vec![]),
            usage: Some(context::Usage { input_tokens: Some(input), ..context::Usage::default() }),
            model_served: None,
            prefix: None,
            declined: false,
            decline_category: None,
            cut_off: false,
        },
        context::MAX_ROWS_PER_SESSION,
    )
    .unwrap();
}

#[tokio::test]
async fn the_last_report_counts_until_a_compaction() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 6, 100);
    let asked = add(&e, &sid, "user", 100, false);
    report(&e, &sid, asked.seq, 5_000);
    add(&e, &sid, "assistant", 200, false);
    add(&e, &sid, "user", 300, false);
    // The report and everything stored since.
    assert_eq!(look(&e, &sid, Some(200_000)).await.next_message_tokens, 5_500);
    call(&e, "POST", &format!("/sessions/{sid}/compact"), None).await;
    let after = look(&e, &sid, Some(200_000)).await.next_message_tokens;
    assert!(after < 1_200, "the report is from before the compaction: {after}");
}

/// A server on this computer that says it has `window` tokens loaded and
/// refuses every message with `refusal`; it counts the messages.
async fn engine(window: i64, refusal: &'static str) -> (String, Arc<AtomicUsize>) {
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let app = Router::new()
        .route(
            "/api/ps",
            axum::routing::get(move || async move {
                axum::Json(json!({ "models": [{ "name": "m", "context_length": window }] }))
            }),
        )
        .fallback(move |uri: axum::http::Uri| {
            // Only messages for a model, not questions about it.
            let asked = uri.path().ends_with("/chat/completions") || uri.path() == "/api/chat";
            if asked {
                count.fetch_add(1, SeqCst);
            }
            async move {
                let status = if asked { StatusCode::BAD_REQUEST } else { StatusCode::OK };
                let body = if asked { json!({ "error": { "message": refusal } }) } else { json!({}) };
                (status, axum::Json(body))
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, sent)
}

#[tokio::test]
async fn a_queued_message_obeys_the_loaded_window_and_sends_one_request() {
    let e = env();
    let (address, sent) = engine(8_000, "no").await;
    let sid = chat_with(&e, "ollama", "m", "local_only");
    seed(&e, &sid, 12, 600);
    let item = json!({ "text": "hi", "client_key": "k", "provider": "ollama", "model_id": "m", "endpoint": address });
    let (st, v) = call(&e, "POST", &format!("/chat-queue/{sid}/items"), Some(item)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    for _ in 0..3_000 {
        if sent.load(SeqCst) > 0 && !e.state.agents.runs.is_working(&sid) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(summaries(&e, &sid).len(), 1);
    // Compacting sent nothing: the one request is the message itself.
    assert_eq!(sent.load(SeqCst), 1);
}

#[tokio::test]
async fn too_long_is_explained_and_nothing_is_sent_again() {
    let e = env();
    let (address, sent) = engine(0, "This model's maximum context length is 4096 tokens.").await;
    // A server whose answer text reaches the owner; a stand-in key.
    e.state.vault.set_key("openai_compat", "sk-test-not-real".into());
    let sid = chat_with(&e, "openai_compat", "m", "api_ok");
    seed(&e, &sid, 12, 600);
    let body = json!({ "text": "hi", "endpoint": format!("{address}/v1") });
    let (st, v) = call(&e, "POST", &format!("/sessions/{sid}/messages"), Some(body)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("/compact"), "{v}");
    assert_eq!(sent.load(SeqCst), 1);
    assert!(summaries(&e, &sid).is_empty());
    assert_eq!(explain_too_long("Rate limit reached: too many tokens per minute.".into()), "Rate limit reached: too many tokens per minute.");
}

#[tokio::test]
async fn an_address_elsewhere_is_not_asked_for_its_window() {
    let e = env();
    let target = Target { provider: "ollama", model: "m", stated: None, endpoint: Some("http://192.0.2.1:11434") };
    assert!(super::window(&e.state, &target).await.value.is_none());
    let (address, _) = engine(8_000, "no").await;
    let address = format!("{address}/v1");
    let target = Target { provider: "ollama", model: "m", stated: Some(32_000), endpoint: Some(&address) };
    // What the engine has loaded wins over what the request names.
    assert_eq!(super::window(&e.state, &target).await.value, Some(8_000.0));
}

/// Ollama's stand-in: `/api/ps` answers after `slow` ms, and lists the model
/// only while `loaded`; it counts the messages sent to it.
async fn ollama(window: i64, slow: u64, loaded: Arc<AtomicBool>) -> (String, Arc<AtomicUsize>) {
    slow_ollama(window, slow, loaded, 0, Arc::default()).await
}

/// `ollama`, whose replies take `reply` ms and which counts in `asked` the
/// questions about its window.
async fn slow_ollama(
    window: i64,
    slow: u64,
    loaded: Arc<AtomicBool>,
    reply: u64,
    asked: Arc<AtomicUsize>,
) -> (String, Arc<AtomicUsize>) {
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let app = Router::new()
        .route(
            "/api/ps",
            axum::routing::get(move || {
                let (loaded, asked) = (loaded.clone(), asked.clone());
                async move {
                    asked.fetch_add(1, SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(slow)).await;
                    let models = if loaded.load(SeqCst) { json!([{ "name": "m", "context_length": window }]) } else { json!([]) };
                    axum::Json(json!({ "models": models }))
                }
            }),
        )
        .fallback(move |uri: axum::http::Uri, body: String| {
            let count = count.clone();
            async move {
                if uri.path().ends_with("/chat/completions") {
                    count.fetch_add(1, SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(reply)).await;
                    let reply = if body.contains("\"stream\":true") {
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n"
                    } else {
                        "{\"choices\":[{\"message\":{\"content\":\"ok\"}}]}"
                    };
                    return (StatusCode::OK, reply.to_string());
                }
                (StatusCode::OK, "{}".to_string())
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, sent)
}

/// A chat long enough for the engine to be asked, on an engine that takes
/// `slow` ms to answer that and `reply` ms to answer a message. The counts are
/// of the messages sent to the engine and of the questions about its window.
async fn waiting_chat(slow: u64, reply: u64) -> (Env, String, Arc<AtomicUsize>, Json, Arc<AtomicUsize>) {
    let e = env();
    let asked = Arc::new(AtomicUsize::new(0));
    let (address, sent) = slow_ollama(8_000, slow, Arc::new(AtomicBool::new(true)), reply, asked.clone()).await;
    let sid = chat_with(&e, "ollama", "m", "local_only");
    seed(&e, &sid, 12, 600);
    (e, sid, sent, json!({ "text": "please answer", "endpoint": address }), asked)
}

async fn pause(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

/// Waits until `done`, however slow the machine is, and fails after 30 s.
async fn until(what: &str, done: impl Fn() -> bool) {
    let began = std::time::Instant::now();
    while !done() {
        assert!(began.elapsed() < std::time::Duration::from_secs(30), "not after 30 s: {what}");
        pause(10).await;
    }
}

fn said(e: &Env, sid: &str, text: &str) -> usize {
    events(e, sid).iter().filter(|v| v.payload["text"] == text).count()
}

fn free(e: &Env, sid: &str, path: &str) {
    assert!(!e.state.agents.runs.is_working(sid), "{path}");
    assert_ne!(e.db.get_session(sid).unwrap().unwrap().status, "running", "{path}");
}

#[tokio::test]
async fn leaving_while_the_window_is_asked_loses_nothing() {
    for path in ["messages/stream", "messages"] {
        let (e, sid, sent, body, asked) = waiting_chat(500, 0).await;
        let uri = format!("/sessions/{sid}/{path}");
        // The client leaves once the engine is asked, and before the answer.
        tokio::select! {
            biased;
            _ = until("the engine is asked for its window", || asked.load(SeqCst) > 0) => {}
            v = call_as(&e, ROOT, "POST", &uri, Some(body)) => panic!("{path}: the client was to leave: {v:?}"),
        }
        // The turn goes on without the client: first the reply, then the end.
        until(&format!("{path}: the reply is kept"), || said(&e, &sid, "ok") > 0).await;
        until(&format!("{path}: the chat is free"), || {
            !e.state.agents.runs.is_working(&sid) && e.db.get_session(&sid).unwrap().unwrap().status != "running"
        })
        .await;
        free(&e, &sid, path);
        assert_eq!((said(&e, &sid, "please answer"), said(&e, &sid, "ok"), sent.load(SeqCst)), (1, 1, 1), "{path}");
    }
}

#[tokio::test]
async fn stop_while_the_window_is_asked_sends_nothing() {
    for path in ["messages/stream", "messages"] {
        let (e, sid, sent, body, asked) = waiting_chat(500, 0).await;
        let uri = format!("/sessions/{sid}/{path}");
        let stop = format!("/sessions/{sid}/cancel");
        let (_, (st, v)) = tokio::join!(call_as(&e, ROOT, "POST", &uri, Some(body.clone())), async {
            until("the engine is asked for its window", || asked.load(SeqCst) > 0).await;
            call(&e, "POST", &stop, None).await
        });
        assert_eq!((st, v["cancelled"].as_bool()), (StatusCode::OK, Some(true)), "{path}: {v}");
        pause(300).await;
        free(&e, &sid, path);
        assert_eq!((said(&e, &sid, "please answer"), sent.load(SeqCst)), (1, 0), "{path}: kept, not sent");
        // The Stop is spent: the next message goes out.
        let (st, v) = call_as(&e, ROOT, "POST", &uri, Some(body)).await;
        assert_eq!((st, sent.load(SeqCst)), (StatusCode::OK, 1), "{path}: {v}");
        let (_, v) = call(&e, "POST", &stop, None).await;
        assert_eq!(v["cancelled"].as_bool(), Some(false), "{path}: {v}");
    }
}

#[tokio::test]
async fn stop_does_not_wait_for_a_long_reply() {
    let (e, sid, sent, body, _) = waiting_chat(0, 4_000).await;
    let uri = format!("/sessions/{sid}/messages");
    let stop = format!("/sessions/{sid}/cancel");
    let (_, waited) = tokio::join!(call_as(&e, ROOT, "POST", &uri, Some(body)), async {
        until("the message is sent to the engine", || sent.load(SeqCst) > 0).await;
        let began = std::time::Instant::now();
        call(&e, "POST", &stop, None).await;
        began.elapsed()
    });
    assert!(waited < std::time::Duration::from_millis(1_500), "{waited:?}");
}

#[tokio::test]
async fn two_sends_at_once_keep_their_order() {
    for path in ["messages", "messages/stream"] {
        // The second send's own question takes 500 ms: the reply lasts longer. A
        // streamed one must still be running then, also on a slow machine.
        let reply = if path == "messages" { 2_000 } else { 10_000 };
        let (e, sid, sent, body, asked) = waiting_chat(500, reply).await;
        let uri = format!("/sessions/{sid}/{path}");
        let mut second = body.clone();
        second["text"] = json!("and this");
        let ((first, _), (next, v)) = tokio::join!(call_as(&e, ROOT, "POST", &uri, Some(body)), async {
            // While the first is still waiting for the engine's window.
            until("the engine is asked for its window", || asked.load(SeqCst) > 0).await;
            call_as(&e, ROOT, "POST", &uri, Some(second)).await
        });
        assert_eq!(first, StatusCode::OK, "{path}");
        let texts: Vec<Json> = events(&e, &sid)
            .iter()
            .filter(|ev| ev.payload["text"] == "please answer" || ev.payload["text"] == "and this")
            .map(|ev| ev.payload["text"].clone())
            .collect();
        if path == "messages" {
            assert_eq!((next, sent.load(SeqCst)), (StatusCode::OK, 2), "{v}");
            assert_eq!(texts, [json!("please answer"), json!("and this")]);
        } else {
            // A streamed reply is one at a time: the second is told so.
            assert_eq!(next, StatusCode::CONFLICT, "{v}");
            assert!(v.contains("still working"), "{v}");
            assert_eq!(texts, [json!("please answer")]);
        }
    }
}

#[tokio::test]
async fn a_request_over_the_window_is_compacted_when_that_makes_it_fit() {
    let e = env();
    let sid = chat(&e);
    bulk(&e, &sid, "user", 6_800, true);
    seed(&e, &sid, 10, 200);
    let v = send(&e, &sid, Some(8_000)).await;
    assert!(v["compaction"].is_object(), "{v}");
    assert_eq!(v["auto_compaction_notice"], COMPACTED);
}

#[tokio::test]
async fn pinned_messages_that_fill_the_window_are_spoken_of_once() {
    let e = env();
    let sid = chat(&e);
    bulk(&e, &sid, "user", 8_200, true);
    seed(&e, &sid, 2, 10);
    let v = send(&e, &sid, Some(8_000)).await;
    assert_eq!(v["auto_compaction_notice"], PINNED_TOO_MUCH, "{v}");
    let v = send(&e, &sid, Some(8_000)).await;
    assert!(v["auto_compaction_notice"].is_null(), "{v}");
}

/// A message that says its number, so that it can be found again.
fn say(e: &Env, sid: &str, n: usize, tokens: usize) {
    let who = if n % 2 == 0 { "user" } else { "assistant" };
    let body = format!("MSG{n:04} {}", text(tokens));
    e.db.append_event(sid, who, "x", "message", json!({ "text": body }), false).unwrap();
}

fn compact_by_hand(e: &Env, sid: &str) -> crate::runtime::CompactionResult {
    let opts = crate::runtime::CompactOptions::new(8_000, 0.0, true);
    crate::runtime::maybe_compact(&e.db, sid, &opts).unwrap().unwrap()
}

#[tokio::test]
async fn the_range_covers_every_round_and_undo_is_newest_first() {
    let e = env();
    let sid = chat(&e);
    let mut rounds = Vec::new();
    for round in 0..3 {
        for i in 0..10 {
            say(&e, &sid, round * 10 + i, 20);
        }
        rounds.push(compact_by_hand(&e, &sid));
    }
    let first = rounds[0].range_seq[0];
    for (n, summary) in summaries(&e, &sid).iter().enumerate() {
        let p = &summary.payload;
        assert_eq!(p["covers_from"].as_i64(), Some(first), "round {n}");
        assert_eq!(p["range_seq"][0].as_i64(), Some(first), "round {n}");
        assert_eq!(rounds[n].range_seq[0], first, "round {n}");
        assert!(p["text"].as_str().unwrap().starts_with(&format!("[Earlier messages #{first}-")), "round {n}");
    }
    let originals = |sid: &str| events(&e, sid).iter().filter(|v| v.event_type == "message" && !v.compacted).count();
    let undo = |snapshot: String| {
        let e = &e;
        let sid = sid.clone();
        async move { call(e, "POST", &format!("/compaction/{snapshot}/undo"), Some(json!({ "session_id": sid }))).await }
    };
    for older in &rounds[..2] {
        let (st, v) = undo(older.snapshot_id.clone()).await;
        assert_eq!((st, v["error"].as_str()), (StatusCode::CONFLICT, Some("Put the newer ones back first.")), "{v}");
    }
    let before = originals(&sid);
    let (st, v) = undo(rounds[2].snapshot_id.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // The third round's own messages and nothing older.
    let messages = rounds[2].events_compacted - 1;
    assert_eq!(originals(&sid), before + messages, "{v}");
    for older in [&rounds[1], &rounds[0]] {
        let (st, v) = undo(older.snapshot_id.clone()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    assert_eq!(originals(&sid), 30);
}

#[test]
fn a_summary_stored_without_covers_from_still_hands_on_its_range() {
    let e = env();
    let sid = chat(&e);
    say(&e, &sid, 0, 20);
    e.db.append_event(
        &sid, "system", "auto_compactor", "compaction_summary",
        json!({ "text": "[Earlier messages #1-#3]", "range_seq": [1, 3], "summary": { "lines": ["#1 user: old"] } }),
        false,
    )
    .unwrap();
    for i in 1..8 {
        say(&e, &sid, i, 20);
    }
    let done = compact_by_hand(&e, &sid);
    assert_eq!(done.range_seq[0], 1);
    let new = summaries(&e, &sid).pop().unwrap();
    assert_eq!(new.payload["covers_from"], 1);
    assert_eq!(new.payload["summary"]["lines"][0], "#1 user: old");
}

#[test]
fn a_secret_known_later_is_not_carried_into_the_next_summary() {
    let e = env();
    let sid = chat(&e);
    let secret = "zq-later-known-value-31415926";
    e.db.append_event(&sid, "user", "x", "message", json!({ "text": format!("code {secret}") }), false).unwrap();
    for i in 0..8 {
        say(&e, &sid, i, 10);
    }
    compact_by_hand(&e, &sid);
    crate::sandbox::register_secret_value(secret);
    for i in 8..16 {
        say(&e, &sid, i, 10);
    }
    compact_by_hand(&e, &sid);
    let new = summaries(&e, &sid).pop().unwrap().payload.to_string();
    assert!(new.contains("code ") && !new.contains(secret), "{new}");
}

#[tokio::test]
async fn a_small_window_compacts_seldom_and_keeps_the_newest_lines() {
    for (window, tokens) in [(4_096_i64, 40_usize), (4_096, 150), (8_192, 40), (8_192, 150)] {
        let e = env();
        let sid = chat(&e);
        let target = Target { provider: "local_builtin", model: "m", stated: Some(window), endpoint: None };
        let profile = crate::runtime::small_window::profile_for_request(Some(window), "local_builtin", window).unwrap();
        let cut = &profile.truncation;
        let (turns, mut compactions) = (200, 0);
        for turn in 0..turns {
            say(&e, &sid, turn * 2, tokens);
            let asked = super::ask(&e.state, &sid, &target, "", None).await;
            let plan = super::decide(&e.state, &sid, asked, target.stated, Some(cut), false);
            let (messages, done, used, _) = plan.compile(&e.db, &sid, window).unwrap();
            compactions += usize::from(done.is_some());
            assert!(used < threshold(window, None), "{window}/{tokens} turn {turn}: {used} tokens");
            if let Some(newest) = summaries(&e, &sid).pop() {
                let sent = &messages.iter().find(|m| m.role == "system").unwrap().content;
                let last = newest.payload["summary"]["lines"].as_array().unwrap().last().unwrap().as_str().unwrap();
                assert!(sent.contains(last), "{window}/{tokens} turn {turn}: the newest line is missing");
                assert!(sent.len() <= cut.max_bytes && sent.lines().count() <= cut.max_lines, "{} bytes", sent.len());
                assert!(sent.len() as i64 <= window * 38 / 80, "{} bytes of an eighth", sent.len());
                let stored = newest.payload["summary"]["lines"].as_array().unwrap().len();
                let listed = sent.lines().filter(|l| l.starts_with('#')).count();
                let left_out = sent.lines().find_map(|l| l.strip_prefix("... ")?.split_once(" earlier messages not listed"));
                if let Some((n, _)) = left_out {
                    assert_eq!(n.parse::<usize>().unwrap() + listed, stored, "{sent}");
                }
                if stored > 70 {
                    assert!(left_out.is_some(), "{sent}");
                }
            }
            say(&e, &sid, turn * 2 + 1, tokens);
        }
        assert!(compactions > 0 && compactions * 4 <= turns, "{window}/{tokens}: {compactions} compactions");
    }
}

/// One send as the handlers decide it, after the new message is stored: the
/// tokens compiled, whether it compacted, and what the answer says.
async fn decided(e: &Env, sid: &str, window: i64, cut: bool) -> (i64, bool, String) {
    let target = Target { provider: "local_builtin", model: "m", stated: Some(window), endpoint: None };
    let profile = crate::runtime::small_window::profile_for_request(Some(window), "ollama", window).unwrap();
    let asked = super::ask(&e.state, sid, &target, "", None).await;
    let plan = super::decide(&e.state, sid, asked, target.stated, cut.then_some(&profile.truncation), false);
    let (_, done, used, _) = plan.compile(&e.db, sid, window).unwrap();
    // The answer reaches the owner.
    (used, done.is_some(), plan.told(plan.notice(done.is_some())).unwrap_or_default())
}

#[tokio::test]
async fn large_pins_compact_only_to_fit_and_are_spoken_of_once() {
    for (pins, cut) in [(6_300, true), (6_300, false), (6_400, true), (6_400, false)] {
        let e = env();
        let sid = chat(&e);
        bulk(&e, &sid, "user", pins, true);
        let (mut compactions, mut over, mut told, mut no_room) = (0, 0, 0, 0);
        for turn in 0..200 {
            say(&e, &sid, turn * 2, 120);
            let (used, compacted, notice) = decided(&e, &sid, 8_000, cut).await;
            if compacted {
                compactions += 1;
                assert!(used < 8_000, "{pins}/{cut} turn {turn}: compacted and still {used} tokens");
            }
            over += usize::from(used >= 8_000);
            told += usize::from(notice.contains(PINNED_TOO_MUCH));
            no_room += usize::from(notice.contains(CANNOT_HELP));
            say(&e, &sid, turn * 2 + 1, 120);
        }
        println!("{pins}/{cut}: {compactions} compactions, {over} over, told {told} times, no room {no_room} times");
        assert!(no_room <= 1, "{pins}/{cut}: no room said {no_room} times");
        assert!(compactions > 0 && told <= 1, "{pins}/{cut}: {compactions} compactions, {over} over, told {told} times");
        assert!(told == 1 || over == 0, "{pins}/{cut}: {over} over and not told");
    }
}

#[tokio::test]
async fn a_very_long_message_is_not_blamed_on_the_pins() {
    let e = env();
    let sid = chat(&e);
    add(&e, &sid, "user", 10, true);
    seed(&e, &sid, 6, 100);
    add(&e, &sid, "user", 9_000, false);
    for cut in [true, false] {
        let (used, _, notice) = decided(&e, &sid, 8_000, cut).await;
        assert!(used >= 8_000 && !notice.contains(PINNED_TOO_MUCH), "{used}: {notice}");
    }
}

#[tokio::test]
async fn a_pin_counts_as_no_more_than_a_small_window_sends_of_it() {
    for (cut, blamed) in [(true, false), (false, true)] {
        let e = env();
        let sid = chat(&e);
        add(&e, &sid, "user", 33_000, true);
        seed(&e, &sid, 2, 10);
        add(&e, &sid, "user", 10, false);
        let (_, _, notice) = decided(&e, &sid, 32_000, cut).await;
        assert_eq!(notice.contains(PINNED_TOO_MUCH), blamed, "cut {cut}: {notice}");
    }
}

#[tokio::test]
async fn settings_count_the_last_message_as_the_next_send_cuts_it() {
    for reported in [false, true] {
        let e = env();
        let sid = chat(&e);
        let long = add(&e, &sid, "user", 9_000, false);
        if reported {
            report(&e, &sid, long.seq, 9_100);
        }
        add(&e, &sid, "assistant", 420, false);
        let now = look(&e, &sid, Some(8_000)).await;
        assert!(now.next_message_tokens < 2_000, "{reported}: {}", now.next_message_tokens);
        assert_eq!(now.state, State::Ok, "{reported}: {}", now.message);
        add(&e, &sid, "user", 10, false);
        let (_, compacted, notice) = decided(&e, &sid, 8_000, true).await;
        assert!(!compacted && notice.is_empty(), "{reported}: {notice}");
    }
}

#[tokio::test]
async fn the_message_being_sent_counts_whole() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 2, 10);
    add(&e, &sid, "user", 9_000, false);
    let (_, _, notice) = decided(&e, &sid, 8_000, true).await;
    assert_eq!(notice, CANNOT_HELP);
}

#[tokio::test]
async fn a_panic_in_a_streamed_send_ends_its_run() {
    for step in ["reserved", "writing"] {
        let e = env();
        let sid = chat(&e);
        crate::api::PANIC_AT.lock().unwrap().insert((sid.clone(), step));
        let uri = format!("/sessions/{sid}/messages/stream");
        let call = call_as(&e, ROOT, "POST", &uri, Some(json!({ "text": "hi" })));
        let (status, body) = tokio::time::timeout(std::time::Duration::from_secs(10), call)
            .await
            .unwrap_or_else(|_| panic!("{step}: the answer never ended"));
        if step == "reserved" {
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        } else {
            assert!(body.contains("Something went wrong while writing the reply."), "{body}");
        }
        free(&e, &sid, step);
        assert_eq!(e.db.get_session(&sid).unwrap().unwrap().status, "error", "{step}");
    }
}

/// A task that holds the guard of the run `epoch` and panics.
async fn panics_holding(e: &Env, sid: &str, epoch: String) {
    let guard = crate::api::EndOnPanic {
        hub: e.state.agents.runs.clone(),
        db: e.db.clone(),
        session_id: sid.to_string(),
        epoch,
    };
    let task = tokio::spawn(async move {
        let _guard = guard;
        tokio::task::yield_now().await;
        panic!("a panic in a reply's task");
    });
    assert!(task.await.is_err());
}

#[tokio::test]
async fn an_old_runs_panic_leaves_a_newer_run_alone() {
    let e = env();
    let sid = chat(&e);
    let old = e.state.agents.runs.begin(&sid).unwrap();
    e.state.agents.runs.abandon(&sid, &old);
    e.state.agents.runs.begin(&sid).unwrap();
    e.db.update_session_status(&sid, "running").unwrap();
    panics_holding(&e, &sid, old).await;
    assert!(e.state.agents.runs.is_working(&sid));
    assert_eq!(e.db.get_session(&sid).unwrap().unwrap().status, "running");
}

#[tokio::test]
async fn a_run_is_ended_although_the_database_panics() {
    let e = env();
    let sid = chat(&e);
    let epoch = e.state.agents.runs.begin(&sid).unwrap();
    let db = e.db.clone();
    let poison = std::thread::spawn(move || db.with_conn(|_| -> anyhow::Result<()> { panic!("a panic holding the database") }));
    assert!(poison.join().is_err());
    panics_holding(&e, &sid, epoch).await;
    assert!(!e.state.agents.runs.is_working(&sid));
}

#[tokio::test]
async fn folding_that_would_free_next_to_nothing_is_not_done() {
    let e = env();
    let sid = chat(&e);
    bulk(&e, &sid, "user", 5_900, true);
    seed(&e, &sid, 40, 10);
    // Over the threshold, and folding the short messages would only move
    // their words into a summary.
    let now = look(&e, &sid, Some(8_000)).await;
    assert!(now.next_message_tokens >= 6_000, "{}", now.next_message_tokens);
    assert_eq!(now.state, State::CannotHelp);
    // Nor for a gain of a few dozen tokens that would bring it under.
    let sid = chat(&e);
    bulk(&e, &sid, "user", 5_420, true);
    seed(&e, &sid, 10, 60);
    let now = look(&e, &sid, Some(8_000)).await;
    assert_eq!((now.next_message_tokens, now.state), (6_020, State::CannotHelp));
}

#[tokio::test]
async fn the_notice_names_the_owners_limit_when_that_decided() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 12, 600);
    call(&e, "PUT", &format!("/sessions/{sid}/autocompact"), Some(json!({ "limit_tokens": 3_000 }))).await;
    let v = send(&e, &sid, Some(200_000)).await;
    let notice = v["auto_compaction_notice"].as_str().unwrap();
    assert!(notice.contains("your limit of 3000 tokens") && !notice.contains("model's window"), "{notice}");
    assert!(notice.ends_with("Undo puts back the latest round."), "{notice}");
}

#[tokio::test]
async fn an_unloaded_model_keeps_the_window_ollama_last_reported() {
    let e = env();
    let loaded = Arc::new(AtomicBool::new(false));
    let (address, _) = ollama(8_000, 0, loaded.clone()).await;
    let target = Target { provider: "ollama", model: "m", stated: None, endpoint: Some(&address) };
    assert!(super::window(&e.state, &target).await.value.is_none(), "none known stays unknown");
    loaded.store(true, SeqCst);
    assert_eq!(super::window(&e.state, &target).await.value, Some(8_000.0));
    loaded.store(false, SeqCst);
    assert_eq!(super::window(&e.state, &target).await.value, Some(8_000.0));
    let other = Target { model: "another", ..target };
    assert!(super::window(&e.state, &other).await.value.is_none());
}

/// One row of "what the settings say is what the next send does".
struct Case {
    name: &'static str,
    window: Option<i64>,
    limit: Option<i64>,
    /// Messages: (kind, tokens, pinned).
    history: Vec<(&'static str, usize, bool)>,
    says: &'static str,
}

fn turns(n: usize, tokens: usize) -> Vec<(&'static str, usize, bool)> {
    (0..n).map(|i| (if i % 2 == 0 { "user" } else { "assistant" }, tokens, false)).collect()
}

async fn prepared(e: &Env, case: &Case) -> String {
    let sid = chat(e);
    for (kind, tokens, pinned) in &case.history {
        add(e, &sid, kind, *tokens, *pinned);
    }
    let (st, _) = call(e, "PUT", &format!("/sessions/{sid}/autocompact"), Some(json!({ "limit_tokens": case.limit }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{}", case.name);
    sid
}

async fn answer(e: &Env, sid: &str, query: &str) -> Json {
    let (st, v) = call(e, "GET", &format!("/sessions/{sid}/autocompact{query}"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["outlook"].clone()
}

#[tokio::test]
async fn the_settings_answer_is_what_the_next_send_does() {
    let pins = |mut v: Vec<(&'static str, usize, bool)>| {
        v.splice(0..0, [("user", 1_000, true); 5]);
        v.insert(0, ("user", 900, true));
        v
    };
    let mut tools = turns(7, 1_000);
    tools[1].0 = "tool";
    let case = |name, window, limit, history, says| Case { name, window, limit, history, says };
    let cases = [
        case("own limit, four messages", Some(8_000), Some(3_000), turns(4, 1_000), "next_message"),
        case("own limit, three messages", Some(8_000), Some(3_000), turns(3, 1_000), "cannot_help"),
        case("large messages a small window cuts", Some(8_000), None, turns(4, 2_000), "ok"),
        case("many messages", Some(8_000), None, turns(12, 600), "next_message"),
        case("a tool result", Some(8_000), None, tools, "next_message"),
        case("pins fill the window", Some(8_000), None, pins(turns(40, 10)), "cannot_help"),
        case("one under the threshold", Some(8_000), None, turns(6, 1_000).into_iter().take(5).chain([("assistant", 999, false)]).collect(), "next_message"),
        case("two under the threshold", Some(8_000), None, turns(6, 1_000).into_iter().take(5).chain([("assistant", 998, false)]).collect(), "soon"),
        case("a short chat", Some(8_000), None, turns(4, 100), "ok"),
        case("a large window", Some(200_000), None, turns(12, 600), "ok"),
        case("no window named", None, None, turns(12, 600), "unknown_window"),
    ];
    for c in &cases {
        let e = env();
        let sid = prepared(&e, c).await;
        let query = c.window.map(|w| format!("?context_limit={w}")).unwrap_or_default();
        let said = answer(&e, &sid, &query).await;
        assert_eq!(said["state"], c.says, "{}: {said}", c.name);
        let v = send(&e, &sid, c.window).await;
        let notice = v["auto_compaction_notice"].as_str().unwrap_or_default();
        assert_eq!(v["compaction"].is_object(), c.says == "next_message", "{}: {v}", c.name);
        assert_eq!(notice.contains("would not make room"), c.says == "cannot_help", "{}: {notice}", c.name);
    }
}

/// The answer is for a short message: a long one can be tucked away for when
/// a short one would not be.
#[tokio::test]
async fn a_long_message_can_change_what_the_send_does() {
    let e = env();
    let c = Case { name: "long", window: Some(8_000), limit: None, history: turns(10, 500), says: "ok" };
    let sid = prepared(&e, &c).await;
    assert_eq!(answer(&e, &sid, "?context_limit=8000").await["state"], c.says);
    let body = json!({ "text": text(2_000), "context_limit": 8_000 });
    let (st, v) = call(&e, "POST", &format!("/sessions/{sid}/messages"), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["compaction"].is_object(), "{v}");
}

#[tokio::test]
async fn the_settings_answer_names_the_window_the_send_would_use() {
    let e = env();
    let c = Case { name: "engine", window: None, limit: None, history: turns(12, 600), says: "next_message" };
    let sid = prepared(&e, &c).await;
    let (address, _) = engine(8_000, "no").await;
    let named = format!("?provider=ollama&model_id=m&endpoint={address}");
    let said = answer(&e, &sid, &named).await;
    assert_eq!((said["state"].as_str(), said["window"]["value"].as_f64()), (Some("next_message"), Some(8_000.0)), "{said}");
    // An address elsewhere is not asked, and the answer does not repeat it.
    let away = "?provider=ollama&model_id=other&endpoint=http://192.0.2.1:11434&context_limit=32000";
    let said = answer(&e, &sid, away).await;
    assert_eq!(said["window"]["value"].as_f64(), Some(32_000.0), "{said}");
    assert!(!said.to_string().contains("192.0.2.1"), "{said}");
}

/// The bodies of the chat requests a stand-in engine received.
type Heard = Arc<std::sync::Mutex<Vec<Json>>>;

/// Ollama's stand-in for the cut, with a model no other stand-in has, so no
/// test sees what another one's engine reported.
struct CutEngine {
    address: String,
    model: String,
    probes: Arc<AtomicUsize>,
    heard: Heard,
    loaded: Arc<AtomicBool>,
}

impl CutEngine {
    /// A chat on this engine with `earlier` as its first message.
    fn chat(&self, e: &Env, earlier: &str) -> String {
        let sid = chat_with(e, "ollama", &self.model, "local_only");
        said_before(e, &sid, "user", "message", earlier);
        said_before(e, &sid, "assistant", "message", "Sure.");
        sid
    }

    /// A send to this engine that names no window.
    fn target(&self) -> Target<'_> {
        Target { provider: "ollama", model: &self.model, stated: None, endpoint: Some(&self.address) }
    }

    fn query(&self) -> String {
        format!("?provider=ollama&model_id={}&endpoint={}", self.model, self.address)
    }

    fn probes(&self) -> usize {
        self.probes.load(SeqCst)
    }
}

/// `/api/ps` reports `window` (`None`: nothing is loaded) while `loaded`, and
/// counts the questions; chat requests are answered and kept.
async fn cut_engine(window: Option<i64>) -> CutEngine {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let model = format!("cut-{}", NEXT.fetch_add(1, SeqCst));
    let probes = Arc::new(AtomicUsize::new(0));
    let heard = Heard::default();
    let loaded = Arc::new(AtomicBool::new(true));
    let (count, keep, name, held) = (probes.clone(), heard.clone(), model.clone(), loaded.clone());
    let app = Router::new()
        .route(
            "/api/ps",
            axum::routing::get(move || {
                count.fetch_add(1, SeqCst);
                let models = match window.filter(|_| held.load(SeqCst)) {
                    Some(n) => json!([{ "name": name, "context_length": n }]),
                    None => json!([]),
                };
                async move { axum::Json(json!({ "models": models })) }
            }),
        )
        .fallback(move |uri: axum::http::Uri, body: String| {
            let keep = keep.clone();
            async move {
                if !uri.path().ends_with("/chat/completions") {
                    return (StatusCode::OK, "{}".to_string());
                }
                let body: Json = serde_json::from_str(&body).unwrap_or_default();
                let reply = if body["stream"] == true {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n"
                } else {
                    "{\"choices\":[{\"message\":{\"content\":\"ok\"}}]}"
                };
                keep.lock().unwrap().push(body);
                (StatusCode::OK, reply.to_string())
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    CutEngine { address, model, probes, heard, loaded }
}

/// `n` short lines: over 80 lines from 81 on, over 140 from 141, and few tokens.
fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
}

fn said_before(e: &Env, sid: &str, actor: &str, event: &str, text: &str) {
    e.db.append_event(sid, actor, "x", event, json!({ "text": text, "tool": "t" }), false).unwrap();
}

/// Sends `text` and gives the stored reply's payload.
async fn sent_to(e: &Env, sid: &str, address: &str, path: &str, text: &str, limit: Option<i64>) -> Json {
    let body = json!({ "text": text, "endpoint": address, "context_limit": limit });
    let (status, v) = call_as(e, ROOT, "POST", &format!("/sessions/{sid}/{path}"), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{path}: {v}");
    events(e, sid).into_iter().rev().find(|ev| ev.actor_kind == "assistant").unwrap().payload
}

/// The earlier message as the engine received it.
fn first_said(heard: &Heard) -> String {
    let bodies = heard.lock().unwrap();
    let messages = bodies[0]["messages"].as_array().unwrap();
    messages.iter().find(|m| m["role"] == "user").unwrap()["content"].as_str().unwrap().to_string()
}

/// `text` as a window of `window` tokens sends it.
fn cut_for(window: usize, text: &str) -> String {
    let profile = crate::runtime::small_window::SmallWindowProfile::for_context_limit(window);
    if !profile.active {
        return text.to_string();
    }
    crate::runtime::small_window::truncate_for_small_window(text, &profile.truncation).content
}

#[tokio::test]
async fn the_cut_follows_the_window_the_engine_reports() {
    let long = lines(200);
    // What the engine reports, what the request names, the window cut for.
    let cases = [
        (Some(131_072), None, 131_072),
        (Some(4_096), None, 4_096),
        (None, None, 16_384),
        (Some(131_072), Some(16_384), 16_384),
        (Some(4_096), Some(200_000), 200_000),
    ];
    for (reported, stated, window) in cases {
        for path in ["messages", "messages/stream"] {
            let e = env();
            let engine = cut_engine(reported).await;
            let sid = engine.chat(&e, &long);
            let reply = sent_to(&e, &sid, &engine.address, path, "hi", stated).await;
            let case = format!("{path}: {reported:?} {stated:?}");
            assert_eq!(first_said(&engine.heard), cut_for(window, &long), "{case}");
            assert_eq!(reply.get("shortened").is_some(), window < 100_000, "{case}: {reply}");
        }
    }
}

#[tokio::test]
async fn the_cut_uses_the_report_while_compaction_is_off_or_paused() {
    let long = lines(200);
    for paused in [false, true] {
        for path in ["messages", "messages/stream"] {
            let e = env();
            let engine = cut_engine(Some(4_096)).await;
            let sid = engine.chat(&e, &long);
            seed(&e, &sid, 12, 600);
            switch_off(&e, &sid, paused).await;
            sent_to(&e, &sid, &engine.address, path, "hi", None).await;
            assert_eq!(first_said(&engine.heard), cut_for(4_096, &long), "{path} paused {paused}");
            assert!(summaries(&e, &sid).is_empty(), "{path} paused {paused}");
            assert_eq!(engine.probes(), 1, "{path} paused {paused}");
        }
    }
}

/// Turns automatic compaction off for a chat, or pauses it.
async fn switch_off(e: &Env, sid: &str, paused: bool) {
    if paused {
        e.db.with_conn(|c| Ok(super::store::pause(c, sid)?)).unwrap();
        return;
    }
    let (st, v) = call(e, "PUT", &format!("/sessions/{sid}/autocompact"), Some(json!({ "enabled": false }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
}

#[tokio::test]
async fn a_large_window_is_used_without_compaction_only_while_the_chat_fits_it() {
    let long = lines(200);
    // Compaction on, off or paused; whether the chat fits 131072 tokens uncut.
    for (on, paused) in [(true, false), (false, false), (false, true)] {
        for fits in [true, false] {
            for path in ["messages", "messages/stream"] {
                let e = env();
                let engine = cut_engine(Some(131_072)).await;
                let sid = engine.chat(&e, &long);
                if !fits {
                    seed(&e, &sid, 30, 4_000);
                }
                if !on {
                    switch_off(&e, &sid, paused).await;
                }
                // The settings answer counts what the send will cut.
                let counted = answer(&e, &sid, &engine.query()).await["next_message_tokens"].clone();
                let other = cut_engine(None).await;
                let fallback = answer(&e, &sid, &other.query()).await["next_message_tokens"].clone();
                let large = on || fits;
                let case = format!("{path}: on {on} paused {paused} fits {fits}");
                assert_eq!(counted == fallback, !large, "{case}: {counted} {fallback}");

                let reply = sent_to(&e, &sid, &engine.address, path, "hi", None).await;
                assert_eq!(reply.get("shortened").is_none(), large, "{case}: {reply}");
                // With compaction on the first message is tucked away.
                if !on || fits {
                    let window = if large { 131_072 } else { 16_384 };
                    assert_eq!(first_said(&engine.heard), cut_for(window, &long), "{case}");
                }
            }
        }
    }
}

/// Whether the settings answer counts `sid` as a 16384 token window cuts it.
async fn counted_as_fallback(e: &Env, engine: &CutEngine, sid: &str) -> bool {
    let silent = cut_engine(None).await;
    let counted = answer(e, sid, &engine.query()).await["next_message_tokens"].clone();
    counted == answer(e, sid, &silent.query()).await["next_message_tokens"]
}

#[tokio::test]
async fn with_compaction_on_a_large_window_needs_compaction_to_help() {
    // Two large messages that stay: among the latest four, or pinned. Or a
    // chat that compaction can bring under the window's threshold.
    for case in ["recent", "pinned", "foldable"] {
        for path in ["messages", "messages/stream"] {
            let e = env();
            let engine = cut_engine(Some(40_000)).await;
            let sid = engine.chat(&e, "hello");
            if case == "foldable" {
                seed(&e, &sid, 12, 4_000);
            } else {
                let pinned = case == "pinned";
                // With the message being sent they are among the latest four.
                add(&e, &sid, "user", 26_000, pinned);
                add(&e, &sid, "assistant", 26_000, pinned);
                if pinned {
                    seed(&e, &sid, 4, 10);
                }
            }
            let fits = case == "foldable";
            assert_eq!(counted_as_fallback(&e, &engine, &sid).await, !fits, "{case} {path}");
            let reply = sent_to(&e, &sid, &engine.address, path, "hi", None).await;
            assert_eq!(reply.get("shortened").is_none(), fits, "{case} {path}: {reply}");
            assert_eq!(summaries(&e, &sid).len(), usize::from(fits), "{case} {path}");
        }
    }
}

#[tokio::test]
async fn what_a_skill_may_put_in_front_counts_toward_a_large_window() {
    // 28,000 tokens of history under a threshold of 34,000: room for the notes,
    // not for a skill as well.
    for skill in [false, true] {
        for path in ["messages", "messages/stream"] {
            let e = env();
            let engine = cut_engine(Some(40_000)).await;
            let sid = engine.chat(&e, "hello");
            seed(&e, &sid, 7, 4_000);
            switch_off(&e, &sid, false).await;
            if skill {
                turn_a_skill_on(&e, &sid);
            }
            assert_eq!(counted_as_fallback(&e, &engine, &sid).await, skill, "{skill} {path}");
            let reply = sent_to(&e, &sid, &engine.address, path, "hi", None).await;
            assert_eq!(reply.get("shortened").is_some(), skill, "{skill} {path}: {reply}");
        }
    }
}

#[tokio::test]
async fn the_room_for_notes_counts_toward_a_large_window() {
    // Under a threshold of 34,000: 32,400 tokens of history leave room for the
    // notes, 33,400 do not.
    for (more, fallback) in [(400, false), (1_400, true)] {
        let e = env();
        let engine = cut_engine(Some(40_000)).await;
        let sid = engine.chat(&e, "hello");
        seed(&e, &sid, 8, 4_000);
        add(&e, &sid, "user", more, false);
        switch_off(&e, &sid, false).await;
        assert_eq!(counted_as_fallback(&e, &engine, &sid).await, fallback, "{more}");
    }
}

#[tokio::test]
async fn a_pinned_large_tool_result_counts_whole_toward_a_large_window() {
    // 40,000 tokens as sent, over a threshold of 34,000; a pointer is far less.
    for pinned in [false, true] {
        let e = env();
        let engine = cut_engine(Some(40_000)).await;
        let sid = engine.chat(&e, &lines(200));
        let payload = json!({ "text": text(40_000), "tool": "t" });
        e.db.append_event(&sid, "tool", "x", "tool_output", payload, pinned).unwrap();
        switch_off(&e, &sid, false).await;
        assert_eq!(counted_as_fallback(&e, &engine, &sid).await, pinned, "pinned {pinned}");
    }
}

/// A skill on for this chat, with no stored files: nothing of it is sent.
fn turn_a_skill_on(e: &Env, sid: &str) {
    e.db.with_conn(|c| {
        c.execute("INSERT INTO skill_packs (name, active_version_id) VALUES ('s', 'v')", [])?;
        c.execute("INSERT INTO skill_pack_sessions (session_id, name) VALUES (?1, 's')", [sid])?;
        Ok(())
    })
    .unwrap();
}

/// The window the cut is made for when the engine reports 40,000 tokens.
fn cut_for_40_000(e: &Env, engine: &CutEngine, sid: &str, owner: bool) -> usize {
    let report = crate::usage_meter::Value::estimated(
        40_000.0,
        crate::usage_meter::Source::EngineReported,
        "now",
        crate::usage_meter::TOKENS,
    );
    super::cut_profile(&e.state, sid, &engine.target(), Some(&report), "hi", owner).unwrap().window_tokens
}

#[tokio::test]
async fn room_for_notes_and_skills_is_kept_for_the_owner_only() {
    let e = env();
    let engine = cut_engine(Some(40_000)).await;
    let sid = engine.chat(&e, "hello");
    seed(&e, &sid, 8, 4_000);
    add(&e, &sid, "user", 1_400, false);
    switch_off(&e, &sid, false).await;
    turn_a_skill_on(&e, &sid);
    assert_eq!(cut_for_40_000(&e, &engine, &sid, true), 16_384);
    assert_eq!(cut_for_40_000(&e, &engine, &sid, false), 40_000);
}

#[tokio::test]
async fn a_skill_list_that_cannot_be_read_counts_as_a_skill_on() {
    let e = env();
    let engine = cut_engine(Some(40_000)).await;
    let sid = engine.chat(&e, "hello");
    // Room for the notes under a threshold of 34,000, not for a skill as well.
    seed(&e, &sid, 7, 4_000);
    switch_off(&e, &sid, false).await;
    assert_eq!(cut_for_40_000(&e, &engine, &sid, true), 40_000);
    e.db.with_conn(|c| Ok(c.execute("DROP TABLE skill_pack_sessions", [])?)).unwrap();
    assert_eq!(cut_for_40_000(&e, &engine, &sid, true), 16_384);
}

#[tokio::test]
async fn nothing_is_counted_as_compacted_while_a_reply_is_being_written() {
    let e = env();
    let engine = cut_engine(Some(40_000)).await;
    let sid = engine.chat(&e, "hello");
    // Over the threshold, and under it once compacted.
    seed(&e, &sid, 12, 4_000);
    assert_eq!(cut_for_40_000(&e, &engine, &sid, true), 40_000);
    e.db.update_session_status(&sid, "running").unwrap();
    assert_eq!(cut_for_40_000(&e, &engine, &sid, true), 16_384);
}

#[tokio::test]
async fn a_stated_limit_comes_before_the_engines_report() {
    let e = env();
    let engine = cut_engine(Some(4_096)).await;
    let sid = engine.chat(&e, "hello");
    let report = crate::usage_meter::Value::estimated(
        4_096.0,
        crate::usage_meter::Source::EngineReported,
        "now",
        crate::usage_meter::TOKENS,
    );
    for stated in [16_384, 200_000] {
        let target = Target { stated: Some(stated), ..engine.target() };
        let profile = super::cut_profile(&e.state, &sid, &target, Some(&report), "hi", true).unwrap();
        assert_eq!(profile.window_tokens, stated as usize);
    }
}

#[tokio::test]
async fn the_new_message_counts_toward_what_fits_a_large_window() {
    let e = env();
    let engine = cut_engine(Some(131_072)).await;
    let sid = engine.chat(&e, "hello");
    switch_off(&e, &sid, false).await;
    let window = crate::usage_meter::Value::estimated(
        131_072.0,
        crate::usage_meter::Source::EngineReported,
        "now",
        crate::usage_meter::TOKENS,
    );
    for (tokens, cut_for) in [(10, 131_072), (120_000, 16_384)] {
        let new_text = text(tokens);
        let profile = super::cut_profile(&e.state, &sid, &engine.target(), Some(&window), &new_text, true).unwrap();
        assert_eq!(profile.window_tokens, cut_for, "{tokens}");
    }
}

#[tokio::test]
async fn the_last_report_is_cut_for_while_the_model_is_unloaded() {
    let long = lines(200);
    let e = env();
    let engine = cut_engine(Some(4_096)).await;
    for loaded in [true, false] {
        engine.loaded.store(loaded, SeqCst);
        engine.heard.lock().unwrap().clear();
        let sid = engine.chat(&e, &long);
        sent_to(&e, &sid, &engine.address, "messages", "hi", None).await;
        assert_eq!(first_said(&engine.heard), cut_for(4_096, &long), "loaded {loaded}");
    }
}

#[tokio::test]
async fn an_answer_for_the_cut_alone_compacts_nothing() {
    for compaction in [false, true] {
        let e = env();
        let sid = chat(&e);
        seed(&e, &sid, 12, 600);
        let window = crate::usage_meter::Value::estimated(
            8_000.0,
            crate::usage_meter::Source::EngineReported,
            "now",
            crate::usage_meter::TOKENS,
        );
        let asked = super::Asked { window, compaction };
        let plan = super::decide(&e.state, &sid, Some(asked), None, None, false);
        let (_, done, ..) = plan.compile(&e.db, &sid, 16_384).unwrap();
        assert_eq!(done.is_some(), compaction);
    }
}

#[tokio::test]
async fn one_send_asks_the_engine_once_at_most() {
    for path in ["messages", "messages/stream"] {
        // Compaction and the cut both need the window.
        let e = env();
        let engine = cut_engine(Some(8_000)).await;
        let sid = engine.chat(&e, &lines(200));
        seed(&e, &sid, 12, 600);
        sent_to(&e, &sid, &engine.address, path, "hi", None).await;
        assert_eq!((engine.probes(), summaries(&e, &sid).len()), (1, 1), "{path}");

        // A short chat: nothing could be cut.
        let e = env();
        let engine = cut_engine(Some(4_096)).await;
        let sid = engine.chat(&e, &lines(70));
        sent_to(&e, &sid, &engine.address, path, "hi", None).await;
        assert_eq!(engine.probes(), 0, "{path}: a short chat");

        // Nor is it asked when the request names the window.
        let sid = engine.chat(&e, &lines(200));
        sent_to(&e, &sid, &engine.address, path, "hi", Some(16_384)).await;
        assert_eq!(engine.probes(), 0, "{path}: the window is named");

        // The new message alone can be over a small window's budget.
        let e = env();
        let engine = cut_engine(Some(131_072)).await;
        let sid = engine.chat(&e, "hello");
        let reply = sent_to(&e, &sid, &engine.address, path, &lines(200), None).await;
        assert_eq!(engine.probes(), 1, "{path}: a long new message");
        assert!(reply.get("shortened").is_none(), "{path}: {reply}");
    }
}

#[tokio::test]
async fn what_is_put_in_front_or_stored_can_be_a_reason_to_ask() {
    // Every question goes to the stand-in, never to a default address.
    async fn asks(e: &Env, engine: &CutEngine, sid: &str) -> bool {
        super::ask(&e.state, sid, &engine.target(), "hi", Some("local_only")).await.is_some()
    }
    let engine = cut_engine(Some(4_096)).await;
    async fn note(e: &Env, content: String) {
        let (st, v) = call(e, "POST", "/memory/curated/propose", Some(json!({ "content": content }))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let id = v["id"].as_str().unwrap();
        let (st, v) = call(e, "POST", &format!("/memory/curated/{id}/decide"), Some(json!({ "approve": true }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    // A long tool result, and a summary of any size.
    for (actor, event, text) in [("tool", "tool_output", lines(90)), ("system", "compaction_summary", lines(3))] {
        let e = env();
        let sid = engine.chat(&e, "hello");
        assert!(!asks(&e, &engine, &sid).await);
        said_before(&e, &sid, actor, event, &text);
        assert!(asks(&e, &engine, &sid).await, "{event}");
    }
    // One line over the bytes alone. Compaction would ask for it by its length.
    let e = env();
    let sid = engine.chat(&e, &"y".repeat(5_000));
    switch_off(&e, &sid, false).await;
    assert!(asks(&e, &engine, &sid).await, "one long line");
    // A message that was tucked away is not sent.
    let e = env();
    let sid = engine.chat(&e, &lines(200));
    let first = events(&e, &sid)[0].id.clone();
    e.db.set_event_compacted(&first, true).unwrap();
    assert!(!asks(&e, &engine, &sid).await, "a tucked-away message");
    // A large tool result goes out as a pointer, which no window cuts; a pinned
    // one goes out as it is.
    for pinned in [false, true] {
        let e = env();
        let sid = engine.chat(&e, "hello");
        let payload = json!({ "text": lines(2_000), "tool": "t" });
        e.db.append_event(&sid, "tool", "x", "tool_output", payload, pinned).unwrap();
        assert_eq!(asks(&e, &engine, &sid).await, pinned, "a large tool result, pinned {pinned}");
    }
    // Notes that fit any window ask nothing; notes a small one would trim do.
    let e = env();
    let sid = engine.chat(&e, "hello");
    note(&e, "The build runs on fridays.".into()).await;
    assert!(!asks(&e, &engine, &sid).await, "a small note");
    note(&e, "tea ".repeat(475)).await;
    note(&e, "rye ".repeat(475)).await;
    assert!(asks(&e, &engine, &sid).await, "large notes");
    // A skill turned on for this chat.
    let e = env();
    let sid = engine.chat(&e, "hello");
    turn_a_skill_on(&e, &sid);
    assert!(asks(&e, &engine, &sid).await, "a skill");
    // Only the owner is sent notes and skills.
    assert!(super::ask(&e.state, &sid, &engine.target(), "hi", None).await.is_none());
}

#[tokio::test]
async fn a_cloud_model_or_an_address_elsewhere_is_not_asked_for_the_cut() {
    let e = env();
    let engine = cut_engine(Some(131_072)).await;
    let sid = engine.chat(&e, &lines(200));
    let cloud = Target { provider: "openai_compat", ..engine.target() };
    assert!(super::ask(&e.state, &sid, &cloud, "hi", None).await.is_none());
    assert!(super::cut_profile(&e.state, &sid, &cloud, None, "hi", true).is_none());
    assert_eq!(engine.probes(), 0);
    let away = Target { endpoint: Some("http://192.0.2.1:11434"), ..engine.target() };
    let asked = super::ask(&e.state, &sid, &away, "hi", None).await.unwrap();
    let profile = super::cut_profile(&e.state, &sid, &away, Some(&asked.window), "hi", true).unwrap();
    assert_eq!(profile.window_tokens, 16_384);
}

#[tokio::test]
async fn the_settings_answer_cuts_as_the_send_does() {
    let mut counted = Vec::new();
    for reported in [Some(131_072), None, Some(4_096)] {
        let e = env();
        let engine = cut_engine(reported).await;
        let sid = engine.chat(&e, &lines(200));
        counted.push(answer(&e, &sid, &engine.query()).await["next_message_tokens"].as_i64().unwrap());
    }
    assert!(counted[0] > counted[1] && counted[1] > counted[2], "{counted:?}");
}

/// A reported size loses the share of the request that is no longer sent.
#[tokio::test]
async fn a_report_is_reduced_in_proportion() {
    // The message: 9,000 tokens by estimate, then 420 more are stored.
    async fn size(report_of: Option<(i64, u64)>) -> i64 {
        let e = env();
        let sid = chat(&e);
        let long = add(&e, &sid, "user", 9_000, false);
        if let Some((input, bytes)) = report_of {
            report_sized(&e, &sid, long.seq, input, bytes);
        }
        add(&e, &sid, "assistant", 420, false);
        look(&e, &sid, Some(8_000)).await.next_message_tokens
    }
    let plain = size(None).await;
    let kept = plain - 420;
    let cut = 9_000 - kept;
    assert!(kept > 0 && cut > 0, "{plain}");
    let whole = (9_000.0_f64 * 3.8) as u64;
    // A provider that counts twice what the estimate does: twice what is kept.
    assert_eq!(size(Some((18_000, whole))).await, 2 * kept + 420);
    // What is taken off rounds down.
    assert_eq!(size(Some((10_000, whole))).await, 10_000 - 10_000 * cut / 9_000 + 420);
    // A request that held more than the chat: the message was a smaller share.
    assert_eq!(size(Some((20_000, 2 * whole))).await, 20_000 - 20_000 * cut / 18_000 + 420);
    // Never below the estimate of what is sent.
    assert_eq!(size(Some((500, whole))).await, plain);
}

/// A request recorded as smaller than what stands before the reply now, as
/// after earlier messages were put back, held at least those messages.
#[tokio::test]
async fn a_report_is_shared_over_at_least_the_messages_as_sent() {
    let e = env();
    let sid = chat(&e);
    bulk(&e, &sid, "assistant", 1_000, false);
    let long = add(&e, &sid, "user", 9_000, false);
    add(&e, &sid, "assistant", 420, false);
    let plain = look(&e, &sid, Some(8_000)).await.next_message_tokens;
    let cut = 9_000 - (plain - 1_000 - 420);
    assert!(cut > 0 && cut < 9_000, "{plain}");
    report_sized(&e, &sid, long.seq, 20_000, (9_000.0_f64 * 3.8) as u64);
    let said = look(&e, &sid, Some(8_000)).await.next_message_tokens;
    assert_eq!(said, 20_000 - 20_000 * cut / 10_000 + 420);
}

/// The recorded size of the last request rounds up, so a chat that comes out
/// at the limit by that token is shortened, not sent whole.
#[tokio::test]
async fn a_chat_at_the_limit_by_the_rounding_is_shortened() {
    let e = env();
    let sid = chat(&e);
    seed(&e, &sid, 12, 125);
    let long = add(&e, &sid, "user", 9_000, false);
    add(&e, &sid, "assistant", 420, false);
    // What is sent by estimate, with a message of 10 tokens.
    let total = look(&e, &sid, Some(8_000)).await.next_message_tokens + 10;
    let cut = 9_000 - (total - 1_500 - 420 - 10);
    // One byte more than 18,000 tokens: 18,001 rounded up.
    let bytes = 2 * (9_000.0_f64 * 3.8) as u64 + 1;
    // A report where that one token changes what is taken off.
    let input = (8_000..20_000_i64).find(|n| n * cut / 18_000 != n * cut / 18_001).unwrap();
    let limit = input - input * cut / 18_001 + 420 + 10;
    assert!(total + 1 < limit && limit < 6_000, "{total} {limit}");
    report_sized(&e, &sid, long.seq, input, bytes);
    let uri = format!("/sessions/{sid}/autocompact");
    let (st, _) = call(&e, "PUT", &uri, Some(json!({ "limit_tokens": limit }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let body = json!({ "text": text(10), "context_limit": 8_000 });
    let (st, v) = call(&e, "POST", &format!("/sessions/{sid}/messages"), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["compaction"].is_object(), "{v}");
}

/// A chat whose next send has something to say about room.
fn full_of_pins(e: &Env) -> String {
    let sid = chat(e);
    bulk(e, &sid, "user", 5_900, true);
    seed(e, &sid, 40, 10);
    sid
}

#[tokio::test]
async fn a_notice_is_said_only_once_the_owner_got_it() {
    for path in ["messages", "messages/stream"] {
        let e = env();
        let sid = full_of_pins(&e);
        let post = |body: Json| {
            let (e, uri) = (&e, format!("/sessions/{sid}/{path}"));
            async move { call_as(e, ROOT, "POST", &uri, Some(body)).await }
        };
        // Refused by the spend gate after it was decided: nothing is sent.
        let unpriced = json!({ "text": "hi", "context_limit": 8_000, "provider": "openai", "model_id": "no-such-model",
            "privacy_class": "api_ok" });
        e.db.with_conn(|c| Ok(c.execute("UPDATE sessions SET privacy_class = 'api_ok' WHERE id = ?1", [&sid])?)).unwrap();
        let (st, refused) = post(unpriced).await;
        assert!(st != StatusCode::OK && !refused.contains("would not make room"), "{path} {st}: {refused}");
        let short = json!({ "text": "hi", "context_limit": 8_000 });
        let (st, first) = post(short.clone()).await;
        assert!(st == StatusCode::OK && first.contains("would not make room"), "{path}: {first}");
        let (_, second) = post(short).await;
        assert!(!second.contains("would not make room"), "{path}: {second}");
    }
}

/// A Stop that lands as the first frame is written: nobody gets that frame.
#[tokio::test]
async fn a_notice_stopped_with_the_first_frame_is_said_next_time() {
    let e = env();
    let sid = full_of_pins(&e);
    let (runs, db, stopped) = (e.state.agents.runs.clone(), e.db.clone(), sid.clone());
    // What the Stop button does: the run ends and the chat is no longer busy.
    super::BEFORE_FIRST_FRAME.lock().unwrap().insert(
        (e.state.config.db_path.clone(), sid.clone()),
        Box::new(move || {
            runs.cancel(&stopped);
            db.update_session_status(&stopped, "cancelled").unwrap();
        }),
    );
    let uri = format!("/sessions/{sid}/messages/stream");
    let short = json!({ "text": "hi", "context_limit": 8_000 });
    let (_, first) = call_as(&e, ROOT, "POST", &uri, Some(short.clone())).await;
    assert!(first.contains("event: cancelled") && !first.contains("would not make room"), "{first}");
    let (st, second) = call_as(&e, ROOT, "POST", &uri, Some(short)).await;
    assert!(st == StatusCode::OK && second.contains("would not make room"), "{st}: {second}");
}

#[tokio::test]
async fn prune_preview_masks_tool_output_and_preserves_protected_items() {
    let e = env();
    let long_tool = "T".repeat(400);
    let body = json!({
        "target_tokens": 100,
        "verbatim_tail": 1,
        "items": [
            { "id": "sum-1", "kind": "summary", "text": "Earlier summary context." },
            { "id": "ref-1", "kind": "write_refusal", "text": "Write refused for /etc/hosts." },
            { "id": "tool-1", "kind": "tool_output", "text": long_tool },
            { "id": "msg-old", "kind": "message", "text": "M".repeat(400) },
            { "id": "msg-tail", "kind": "message", "text": "Recent user message." }
        ]
    });
    let (st, v) = call(&e, "POST", "/autocompact/prune-preview", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["read_only"], true, "{v}");
    assert!(v["tokens_after"].as_u64().unwrap() < v["tokens_before"].as_u64().unwrap(), "{v}");

    let masked = v["masked_items"].as_array().unwrap();
    assert_eq!(masked.len(), 1, "{v}");
    assert_eq!(masked[0]["id"], "tool-1", "{v}");
    assert_eq!(masked[0]["original_bytes"], 400, "{v}");
    assert!(masked[0]["pointer"].as_str().unwrap().contains("tool-1"), "{v}");
    assert_eq!(masked[0]["original_sha256"].as_str().unwrap().len(), 64, "{v}");

    let pruned = v["pruned_ids"].as_array().unwrap();
    assert!(pruned.iter().any(|x| x == "msg-old"), "{v}");
    assert!(!pruned.iter().any(|x| x == "sum-1"), "{v}");
    assert!(!pruned.iter().any(|x| x == "ref-1"), "{v}");
    assert!(!pruned.iter().any(|x| x == "msg-tail"), "{v}");

    assert_eq!(v["preserved_verbatim_ids"], json!(["msg-tail"]), "{v}");
    assert_eq!(v["preserved_refusal_ids"], json!(["ref-1"]), "{v}");
    assert!(v["still_needs_summary"].is_boolean(), "{v}");
}

#[tokio::test]
async fn prune_preview_validates_inputs_and_refuses_non_owner() {
    let e = env();
    let sid = chat(&e);

    let bad_cases = vec![
        json!({ "target_tokens": 0, "verbatim_tail": 0, "items": [] }),
        json!({ "target_tokens": 10_000_001, "verbatim_tail": 0, "items": [] }),
        json!({
            "target_tokens": 100,
            "verbatim_tail": 0,
            "items": (0..513).map(|i| json!({ "id": format!("i{i}"), "kind": "message", "text": "x" })).collect::<Vec<_>>()
        }),
        json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [{ "id": "   ", "kind": "message", "text": "x" }] }),
        json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [{ "id": "a\nb", "kind": "message", "text": "x" }] }),
        json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [{ "id": "a\u{200B}b", "kind": "message", "text": "x" }] }),
        json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [{ "id": "a".repeat(129), "kind": "message", "text": "x" }] }),
        json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [{ "id": "big", "kind": "message", "text": "x".repeat(65_537) }] }),
    ];
    for case in bad_cases {
        let (st, v) = call(&e, "POST", "/autocompact/prune-preview", Some(case)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    }

    let unknown_field = json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [], "extra": true });
    let (st, v) = call(&e, "POST", "/autocompact/prune-preview", Some(unknown_field)).await;
    assert!(
        matches!(st, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY),
        "unexpected status {st}: {v}"
    );

    let agent = crate::principal::issue_agent(
        &e.db,
        &crate::principal::IssueAgent {
            agent_id: "helper-prune".into(),
            session_id: sid,
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap()
    .1;
    let valid = json!({ "target_tokens": 100, "verbatim_tail": 0, "items": [] });
    let (st, _) = call_as(&e, &agent, "POST", "/autocompact/prune-preview", Some(valid)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}
