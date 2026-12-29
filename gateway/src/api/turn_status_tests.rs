//! The status a chat is left with when a send ends. Loopback stand-ins only.

use super::bot_turn_tests::{call, env, Env};
use super::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// A stand-in engine that answers a chat request with `status` once `go` has a
/// permit for it.
/// A message that says "ponder" gets reasoning before the reply.
struct Engine {
    base: String,
    heard: Arc<AtomicUsize>,
    go: Arc<Semaphore>,
}

async fn engine(status: StatusCode, permits: usize) -> Engine {
    let heard = Arc::new(AtomicUsize::new(0));
    let go = Arc::new(Semaphore::new(permits));
    let stand = (heard.clone(), go.clone());
    let app = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let (heard, go) = stand.clone();
        async move {
            if !uri.path().ends_with("/chat/completions") {
                return (StatusCode::OK, "{}".to_string());
            }
            heard.fetch_add(1, SeqCst);
            go.acquire().await.unwrap().forget();
            let text = if body.contains("ponder") { "<think>why</think>ok" } else { "ok" };
            let reply = if body.contains("\"stream\":true") {
                format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\ndata: [DONE]\n\n")
            } else {
                format!("{{\"choices\":[{{\"message\":{{\"content\":\"{text}\"}}}}]}}")
            };
            (status, reply)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Engine { base, heard, go }
}

async fn chat(e: &Env) -> String {
    let body = json!({ "title": "t", "provider": "ollama", "model_id": "llama3", "privacy_class": "local_only" });
    let (_, session) = call(&e.app, "POST", "/api/sessions", Some(body)).await;
    session["id"].as_str().unwrap().to_string()
}

async fn send(app: Router, sid: String, base: String, path: &'static str) -> (StatusCode, Value) {
    say(app, sid, base, path, "hi".into()).await
}

async fn say(app: Router, sid: String, base: String, path: &'static str, text: String) -> (StatusCode, Value) {
    let body = json!({ "text": text, "endpoint": base });
    call(&app, "POST", &format!("/api/sessions/{sid}/{path}"), Some(body)).await
}

fn status(e: &Env, sid: &str) -> String {
    e.state.db.get_session(sid).unwrap().unwrap().status
}

/// The database refuses to add a row to `table` where `when` holds.
fn refuse(e: &Env, table: &str, when: &str) {
    let sql =
        format!("CREATE TRIGGER refuse BEFORE INSERT ON {table} WHEN {when} BEGIN SELECT RAISE(ABORT, 'no'); END;");
    e.state.db.with_conn(|c| Ok(c.execute_batch(&sql)?)).unwrap();
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let began = std::time::Instant::now();
    while !done() {
        assert!(began.elapsed() < std::time::Duration::from_secs(30), "not after 30 s: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

async fn heard(engine: &Engine) {
    until("the engine is sent the message", || engine.heard.load(SeqCst) > 0).await;
}

fn usage_rows(e: &Env) -> i64 {
    let count = |c: &rusqlite::Connection| c.query_row("SELECT COUNT(*) FROM usage_ledger", [], |r| r.get(0));
    e.state.db.with_conn(|c| Ok(count(c)?)).unwrap()
}

#[tokio::test]
async fn a_reply_that_cannot_be_saved_is_told_and_the_chat_is_not_left_running() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    refuse(&e, "events", "NEW.actor_kind = 'assistant'");
    let (code, v) = send(e.app.clone(), sid.clone(), engine.base.clone(), "messages").await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert_eq!(v["error"], "The model replied, but the reply could not be saved.", "{v}");
    assert_eq!(v["user_event"]["payload"]["text"], "hi", "{v}");
    assert_eq!(status(&e, &sid), "error");
    // The call was made, so its usage is in the report.
    assert_eq!(usage_rows(&e), 1);
}

#[tokio::test]
async fn a_saved_reply_is_answered_when_its_reasoning_cannot_be_saved() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    refuse(&e, "event_reasoning", "1");
    let (code, v) = say(e.app.clone(), sid.clone(), engine.base.clone(), "messages", "ponder".into()).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["assistant_event"]["payload"]["text"], "ok", "{v}");
    assert_eq!(v["assistant_event"]["payload"]["has_reasoning"], true, "{v}");
    assert_eq!(status(&e, &sid), "idle");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_held_back_by_stop_stays_cancelled() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    // Holds the send after it stored the message and before it looks for a Stop,
    // so that nothing here depends on how fast the machine is.
    let held = turns();
    let sending = tokio::spawn(send(e.app.clone(), sid.clone(), engine.base.clone(), "messages"));
    until("the message is stored", || !e.state.db.list_events_since(&sid, 0).unwrap().is_empty()).await;
    // Not the route, which writes the status once more after the send ended.
    let (state, chat_id) = (e.state.clone(), sid.clone());
    let stop = tokio::spawn(async move { crate::chat_queue::stop(&state, &chat_id).await });
    until("Stop is noted", || crate::chat_queue::stops(&e.state, &sid) > 0).await;
    drop(held);
    let (code, v) = sending.await.unwrap();
    assert_eq!((code, &v["status"]), (StatusCode::CONFLICT, &json!("cancelled")), "{v}");
    stop.await.unwrap();
    assert_eq!(engine.heard.load(SeqCst), 0);
    assert_eq!(status(&e, &sid), "cancelled");
}

#[tokio::test]
async fn a_streamed_reply_that_cannot_be_saved_leaves_the_chat_in_error() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    refuse(&e, "events", "NEW.actor_kind = 'assistant'");
    let (code, _) = send(e.app.clone(), sid.clone(), engine.base.clone(), "messages/stream").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(status(&e, &sid), "error");
}

#[tokio::test]
async fn a_saved_reply_is_answered_when_its_usage_cannot_be_recorded() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    refuse(&e, "usage_ledger", "1");
    let (code, v) = send(e.app.clone(), sid.clone(), engine.base.clone(), "messages").await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["assistant_event"]["payload"]["text"], "ok", "{v}");
    assert_eq!(status(&e, &sid), "idle");
}

#[tokio::test]
async fn an_event_is_not_stored_when_the_chats_time_cannot_be() {
    let e = env();
    let sid = chat(&e).await;
    let sql = "CREATE TRIGGER refuse BEFORE UPDATE OF updated_at ON sessions BEGIN SELECT RAISE(ABORT, 'no'); END;";
    e.state.db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap();
    let said = e.state.db.append_event(&sid, "assistant", "m", "message", json!({ "text": "ok" }), false);
    assert!(said.is_err());
    assert!(e.state.db.list_events_since(&sid, 0).unwrap().is_empty());
}

#[tokio::test]
async fn a_send_that_panics_leaves_the_chat_in_error() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    PANIC_AT.lock().unwrap().insert((sid.clone(), "answering"));
    let (code, v) = send(e.app.clone(), sid.clone(), engine.base.clone(), "messages").await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert_eq!(status(&e, &sid), "error");
}

#[tokio::test]
async fn a_send_that_gets_its_reply_leaves_the_chat_idle() {
    let (e, engine) = (env(), engine(StatusCode::OK, 1).await);
    let sid = chat(&e).await;
    let (code, v) = send(e.app.clone(), sid.clone(), engine.base.clone(), "messages").await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(status(&e, &sid), "idle");
}

#[tokio::test]
async fn an_older_send_that_ends_late_leaves_a_newer_ones_status() {
    for path in ["messages", "messages/stream"] {
        let e = env();
        let (older, newer) = (engine(StatusCode::BAD_REQUEST, 0).await, engine(StatusCode::OK, 0).await);
        let sid = chat(&e).await;
        let first = tokio::spawn(send(e.app.clone(), sid.clone(), older.base.clone(), "messages"));
        heard(&older).await;
        let second = tokio::spawn(send(e.app.clone(), sid.clone(), newer.base.clone(), path));
        heard(&newer).await;
        older.go.add_permits(1);
        let (code, v) = first.await.unwrap();
        assert_eq!(code, StatusCode::BAD_REQUEST, "{path}: {v}");
        assert_eq!(status(&e, &sid), "running", "{path}");
        newer.go.add_permits(1);
        let (code, v) = second.await.unwrap();
        assert_eq!(code, StatusCode::OK, "{path}: {v}");
        assert_eq!(status(&e, &sid), "idle", "{path}");
    }
}
