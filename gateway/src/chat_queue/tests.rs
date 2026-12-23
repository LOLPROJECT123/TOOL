//! The queue through the real router. The model is a loopback mock whose
//! replies wait until the test lets them go, so nothing depends on speed.

use super::store::{self, New, MODE_QUEUE, QUEUED, UNSURE};
use super::*;
use crate::btw::tests::{call, env, Env, ROOT};
use crate::principal::{DeviceScope, IssueAgent, IssueDevice};
use std::future::Future;
use tokio::sync::Semaphore;

/// An OpenAI-style streaming model: each request gets `part-N ` at once and
/// ` end` when the test adds a permit.
#[derive(Clone)]
struct Model {
    endpoint: String,
    bodies: Arc<Mutex<Vec<String>>>,
    go: Arc<Semaphore>,
}

impl Model {
    fn hits(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }
    fn release(&self, n: usize) {
        self.go.add_permits(n);
    }
    /// The last user message of each request, in order.
    fn asked(&self) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap()
            .iter()
            .map(|b| {
                let v: Value = serde_json::from_str(b).unwrap();
                let users: Vec<&Value> =
                    v["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "user").collect();
                users.last().unwrap()["content"].as_str().unwrap().to_string()
            })
            .collect()
    }
}

async fn model() -> Model {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Model {
        endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
        bodies: Default::default(),
        go: Arc::new(Semaphore::new(0)),
    };
    let served = m.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let m = served.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let body = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(split) = text.find("\r\n\r\n") {
                        let len = text[..split]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + len {
                            break text[split + 4..].to_string();
                        }
                    }
                };
                let n = {
                    let mut all = m.bodies.lock().unwrap();
                    all.push(body);
                    all.len()
                };
                let delta = |t: String| format!("data: {}\n\n", json!({ "choices": [ { "delta": { "content": t } } ] }));
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(format!("{head}{}", delta(format!("part-{n} "))).as_bytes()).await;
                m.go.acquire().await.unwrap().forget();
                let _ = sock.write_all(format!("{}data: [DONE]\n\n", delta("end".into())).as_bytes()).await;
            });
        }
    });
    m
}

async fn until<F: FnMut() -> bool>(what: &str, mut ok: F) {
    for _ in 0..3000 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Long enough for a sender that was going to send to have done it.
async fn settle_down() {
    tokio::time::sleep(Duration::from_millis(600)).await;
}

fn chat(e: &Env, privacy: &str) -> String {
    e.db.create_session("c", privacy, "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

/// Type a message the ordinary way, and wait until the model has it.
async fn typed(e: &Env, m: &Model, sid: &str, text: &str) {
    let app = e.app.clone();
    let uri = format!("/api/sessions/{sid}/messages/stream");
    let body = json!({ "text": text, "provider": "ollama", "model_id": "qwen3", "endpoint": m.endpoint });
    let before = m.hits();
    tokio::spawn(async move { call(&app, "POST", &uri, ROOT, Some(body)).await });
    until("the typed message", || m.hits() > before).await;
    // The first words are in the run.
    until("the first words", || {
        e.state.agents.runs.snapshot(sid).is_some_and(|r| r.partial_text.contains("part-"))
    })
    .await;
}

fn owner(e: &Env, method: &str, sid: &str, tail: &str, body: Option<Value>) -> impl Future<Output = (StatusCode, Value)> {
    let app = e.app.clone();
    let uri = format!("/api/chat-queue/{sid}{tail}");
    let method = method.to_string();
    async move { call(&app, &method, &uri, ROOT, body).await }
}

fn item(m: &Model, text: &str, mode: &str) -> Value {
    json!({ "text": text, "client_key": uuid::Uuid::new_v4().to_string(), "mode": mode,
            "provider": "ollama", "model_id": "qwen3", "endpoint": m.endpoint })
}

async fn add(e: &Env, m: &Model, sid: &str, text: &str, mode: &str) -> Value {
    let (st, v) = owner(e, "POST", sid, "/items", Some(item(m, text, mode))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

async fn view_of(e: &Env, sid: &str) -> Value {
    let (st, v) = owner(e, "GET", sid, "", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

fn id_of(view: &Value, text: &str) -> String {
    let items = view["items"].as_array().unwrap();
    items.iter().find(|i| i["text"] == text).unwrap()["id"].as_str().unwrap().to_string()
}

fn texts(e: &Env, sid: &str) -> Vec<(String, String)> {
    e.db
        .list_events_since(sid, 0)
        .unwrap()
        .into_iter()
        .filter(|ev| ev.event_type == "message")
        .map(|ev| (ev.actor_kind, ev.payload["text"].as_str().unwrap().to_string()))
        .collect()
}

fn user_texts(e: &Env, sid: &str) -> Vec<String> {
    texts(e, sid).into_iter().filter(|(a, _)| a == "user").map(|(_, t)| t).collect()
}

async fn finished(e: &Env, sid: &str) {
    until("the queue to empty", || {
        store::pending(&e.db, sid).unwrap().is_empty() && !e.state.agents.runs.is_working(sid)
    })
    .await;
}

async fn stop_button(e: &Env, sid: &str) {
    let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{sid}/cancel"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn waiting_messages_run_in_order_once_each() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    for t in ["a", "b", "c"] {
        add(&e, &m, &sid, t, MODE_QUEUE).await;
    }
    settle_down().await;
    assert_eq!(m.hits(), 1, "nothing is sent while the reply runs");
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["first", "a", "b", "c"]);
    assert_eq!(user_texts(&e, &sid), ["first", "a", "b", "c"]);
    let events = e.db.list_events_since(&sid, 0).unwrap();
    assert_eq!(events.iter().filter(|ev| ev.payload["queue_item"].is_string()).count(), 3);
}

#[tokio::test]
async fn waiting_messages_can_be_edited_removed_and_reordered() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    let mut v = Value::Null;
    for t in ["a", "b", "c"] {
        v = add(&e, &m, &sid, t, MODE_QUEUE).await;
    }
    let (a, b, c) = (id_of(&v, "a"), id_of(&v, "b"), id_of(&v, "c"));
    let (st, v) = owner(&e, "PUT", &sid, &format!("/items/{a}"), Some(json!({ "text": "a2" }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, _) = owner(&e, "DELETE", &sid, &format!("/items/{b}"), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = owner(&e, "POST", &sid, "/order", Some(json!({ "ids": [a] }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "an order that leaves a message out is refused");
    let (st, v) = owner(&e, "POST", &sid, "/order", Some(json!({ "ids": [c, a] }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["first", "c", "a2"]);
    let (st, _) = owner(&e, "PUT", &sid, &format!("/items/{a}"), Some(json!({ "text": "late" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "a sent message can't be changed");
}

#[tokio::test]
async fn stop_keeps_the_partial_reply_once_and_pauses() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    stop_button(&e, &sid).await;
    stop_button(&e, &sid).await;
    let saved = texts(&e, &sid);
    assert_eq!(saved.len(), 2, "{saved:?}");
    assert_eq!(saved[1], ("assistant".into(), format!("part-1 \n\n{CUT_OFF}")));
    settle_down().await;
    assert_eq!(m.hits(), 1, "nothing waiting starts after Stop");
    assert_eq!(view_of(&e, &sid).await["paused"], STOPPED);

    m.release(100);
    let (st, v) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["first", "a"]);
    assert!(m.bodies.lock().unwrap()[1].contains(CUT_OFF), "the model sees the reply was cut off");
}

#[tokio::test]
async fn interrupt_keeps_what_was_written_and_sends_next() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
    until("b to be sent", || m.hits() == 2).await;
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["first", "b", "a"]);
    let saved = texts(&e, &sid);
    assert_eq!(saved[1], ("assistant".into(), format!("part-1 \n\n{CUT_OFF}")));
    assert_eq!(saved[2], ("user".into(), "b".into()));
    assert_eq!(saved.iter().filter(|(_, t)| t.contains(CUT_OFF)).count(), 1);
}

#[tokio::test]
async fn send_now_on_a_waiting_message_interrupts() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    let v = add(&e, &m, &sid, "b", MODE_QUEUE).await;
    let b = id_of(&v, "b");
    let (st, v) = owner(&e, "POST", &sid, &format!("/items/{b}/now"), Some(json!({ "mode": MODE_SEND_NOW }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    until("b to be sent", || m.hits() == 2).await;
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["first", "b", "a"]);
}

#[tokio::test]
async fn an_interrupt_on_a_paused_queue_sends_only_that_message() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    stop_button(&e, &sid).await;
    add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
    m.release(100);
    until("b to finish", || store::pending(&e.db, &sid).unwrap().len() == 1 && !e.state.agents.runs.is_working(&sid)).await;
    settle_down().await;
    assert_eq!(m.asked(), ["first", "b"]);
    assert_eq!(view_of(&e, &sid).await["paused"], STOPPED);
}

#[tokio::test]
async fn an_interrupt_against_a_finishing_reply_loses_and_doubles_nothing() {
    for round in 0..15u64 {
        let (e, m) = (env(), model().await);
        let sid = chat(&e, "local_only");
        typed(&e, &m, &sid, "first").await;
        let go = m.clone();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(round % 4)).await;
            go.release(100);
        });
        add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
        release.await.unwrap();
        finished(&e, &sid).await;
        let saved = texts(&e, &sid);
        let who: Vec<&str> = saved.iter().map(|(a, _)| a.as_str()).collect();
        assert_eq!(who, ["user", "assistant", "user", "assistant"], "{saved:?}");
        assert!(saved[1].1 == "part-1 end" || saved[1].1 == format!("part-1 \n\n{CUT_OFF}"), "{saved:?}");
        assert_eq!(m.asked(), ["first", "b"]);
    }
}

#[tokio::test]
async fn a_failed_reply_pauses_the_queue() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    let epoch = e.state.agents.runs.snapshot(&sid).unwrap().epoch;
    e.state.agents.runs.finish(&sid, &epoch, RunState::Failed, "error", json!({ "error": "boom" }));
    until("the pause", || store::paused(&e.db, &sid).unwrap().is_some()).await;
    settle_down().await;
    assert_eq!(m.hits(), 1);
    assert_eq!(view_of(&e, &sid).await["paused"], REPLY_FAILED);
}

/// A port nothing listens on.
fn dead_endpoint() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}/v1", l.local_addr().unwrap())
}

#[tokio::test]
async fn a_message_that_gets_no_reply_stays_and_is_not_written_twice() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let mut bad = item(&m, "a", MODE_QUEUE);
    bad["endpoint"] = json!(dead_endpoint());
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(bad)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    until("the refusal", || store::paused(&e.db, &sid).unwrap().is_some()).await;
    add(&e, &m, &sid, "b", MODE_QUEUE).await;
    settle_down().await;
    let v = view_of(&e, &sid).await;
    assert_eq!(v["paused"], NOT_SENT);
    assert_eq!(v["items"].as_array().unwrap().len(), 2, "nothing is skipped: {v}");
    assert!(v["items"][0]["note"].is_string(), "{v}");
    assert_eq!(m.hits(), 0);

    let (st, _) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::OK);
    until("the second refusal", || store::paused(&e.db, &sid).unwrap().is_some()).await;
    assert_eq!(user_texts(&e, &sid), ["a"]);
    assert_eq!(m.hits(), 0);
}

/// A paid model served by the loopback mock.
fn paid_item(e: &Env, m: &Model) -> Value {
    let model_id = format!("queue-paid-{}", uuid::Uuid::new_v4().simple());
    crate::providers::set_test_base_url(&model_id, Some(m.endpoint.clone()));
    let price = crate::spend::prices::PriceRow {
        provider: "openai".into(),
        model_pattern: model_id.clone(),
        match_kind: "exact".into(),
        input_per_m: 1.0,
        output_per_m: 2.0,
        cache_read_per_m: None,
        cache_write_per_m: None,
        source: "test".into(),
        effective_from: "2026-01-01".into(),
        expires_on: "2099-01-01".into(),
    };
    crate::spend::prices::upsert(&e.db, price).unwrap();
    json!({ "text": "secret plan", "client_key": "k", "provider": "openai", "model_id": model_id })
}

async fn lock_local_only(e: &Env, on: bool) {
    let (st, v) = call(&e.app, "PUT", "/api/settings/local-only", ROOT, Some(json!({ "enabled": on }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

async fn refused_as_local_only(e: &Env, sid: &str) {
    until("the refusal", || {
        store::pending(&e.db, sid).unwrap().first().is_some_and(|i| i.note.is_some())
    })
    .await;
    let v = view_of(e, sid).await;
    assert!(v["items"][0]["note"].as_str().unwrap().contains("Local Only"), "{v}");
    assert_eq!(v["paused"], NOT_SENT);
}

#[tokio::test]
async fn privacy_tightened_after_queueing_is_enforced() {
    let (e, m, paid) = (env(), model().await, model().await);
    let sid = chat(&e, "api_ok");
    typed(&e, &m, &sid, "first").await;
    let body = paid_item(&e, &paid);
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["items"][0]["privacy_class"], "api_ok");
    lock_local_only(&e, true).await;
    let v = view_of(&e, &sid).await;
    assert!(v["items"][0]["changed"].as_str().unwrap().contains("local only"), "{v}");
    m.release(100);
    refused_as_local_only(&e, &sid).await;
    assert_eq!(paid.hits(), 0, "nothing reached the paid model");
}

#[tokio::test]
async fn privacy_loosened_after_queueing_does_not_loosen_the_message() {
    let (e, m, paid) = (env(), model().await, model().await);
    let sid = chat(&e, "api_ok");
    typed(&e, &m, &sid, "first").await;
    lock_local_only(&e, true).await;
    let body = paid_item(&e, &paid);
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["items"][0]["privacy_class"], "local_only");
    lock_local_only(&e, false).await;
    paid.release(100);
    m.release(100);
    refused_as_local_only(&e, &sid).await;
    assert_eq!(paid.hits(), 0);
}

#[test]
fn the_strictest_privacy_counts() {
    let e = env();
    assert_eq!(send_class(&e.db, "api_ok", "local_only"), "local_only");
    assert_eq!(send_class(&e.db, "local_only", "api_ok"), "local_only");
    assert_eq!(send_class(&e.db, "api_ok", "api_ok"), "api_ok");
}

#[tokio::test]
async fn a_repeated_client_key_adds_one_message_and_stops_nothing() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    let body = item(&m, "a", MODE_QUEUE);
    for _ in 0..2 {
        let (st, v) = owner(&e, "POST", &sid, "/items", Some(body.clone())).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
    }
    m.release(2);
    finished(&e, &sid).await;
    typed(&e, &m, &sid, "third").await;
    let mut again = body.clone();
    again["mode"] = json!(MODE_INTERRUPT);
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(again)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(e.state.agents.runs.is_working(&sid), "a repeat stops nothing");
    assert_eq!(v["items"], json!([]));
    assert_eq!(user_texts(&e, &sid), ["first", "a", "third"]);
}

fn put(e: &Env, sid: &str, key: &str, text: &str) -> String {
    let new = New {
        session_id: sid,
        client_key: key,
        mode: MODE_QUEUE,
        text,
        provider: "ollama",
        model_id: "qwen3",
        endpoint: None,
        privacy_class: "local_only",
        explanation_level: "Standard",
    };
    store::insert(&e.db, &new).unwrap();
    store::id_for_key(&e.db, sid, key).unwrap().unwrap()
}

#[test]
fn only_one_caller_can_claim_a_message() {
    let e = env();
    let sid = chat(&e, "local_only");
    let id = put(&e, &sid, "k", "a");
    assert!(store::claim(&e.db, &id).unwrap());
    assert!(!store::claim(&e.db, &id).unwrap());
}

/// A gateway that stopped after claiming a message.
fn crashed(e: &Env, sid: &str, wrote: bool) -> String {
    let id = put(e, sid, "k", "a");
    assert!(store::claim(&e.db, &id).unwrap());
    if wrote {
        let q = Queued { item_id: id.clone(), stored: None };
        user_event(&e.db, sid, "a", false, Some(&q)).unwrap();
    }
    id
}

#[tokio::test]
async fn a_claimed_message_that_never_left_goes_back_and_waits() {
    let e = env();
    let sid = chat(&e, "local_only");
    crashed(&e, &sid, false);
    let v = view_of(&e, &sid).await;
    assert_eq!(v["items"][0]["state"], QUEUED, "{v}");
    assert_eq!(v["paused"], RESTARTED);
    settle_down().await;
    assert!(user_texts(&e, &sid).is_empty(), "nothing is sent by itself");
}

#[tokio::test]
async fn an_unclear_message_is_never_sent_again_by_itself() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let id = crashed(&e, &sid, true);
    e.db.with_conn(|c| {
        c.execute("UPDATE chat_queue SET endpoint = ?1", [&m.endpoint])?;
        Ok(())
    })
    .unwrap();
    m.release(100);
    let v = view_of(&e, &sid).await;
    assert_eq!((v["items"][0]["state"].as_str(), v["paused"].as_str()), (Some(UNSURE), Some(NOT_SURE)), "{v}");
    let (st, _) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    settle_down().await;
    assert_eq!(m.hits(), 0);

    let (st, v) = owner(&e, "POST", &sid, &format!("/items/{id}/resend"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["a"]);
    assert_eq!(user_texts(&e, &sid), ["a"], "not written twice");
}

#[tokio::test]
async fn a_claimed_message_with_a_reply_counts_as_sent() {
    let e = env();
    let sid = chat(&e, "local_only");
    crashed(&e, &sid, true);
    e.db.append_event(&sid, "assistant", "qwen3", "message", json!({ "text": "ok" }), false).unwrap();
    let v = view_of(&e, &sid).await;
    assert_eq!(v["items"], json!([]), "{v}");
    assert!(v["paused"].is_null(), "{v}");
}

#[tokio::test]
async fn a_restart_keeps_the_queue_and_sends_nothing() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    // What a restart does: the sender is gone, the database stays.
    slots().remove(&key(&e.state, &sid));
    m.release(100);
    until("the reply", || !e.state.agents.runs.is_working(&sid)).await;
    settle_down().await;
    assert_eq!(m.hits(), 1);
    let v = view_of(&e, &sid).await;
    assert_eq!((v["items"][0]["text"].as_str(), v["paused"].as_str()), (Some("a"), Some(RESTARTED)), "{v}");
    // Adding another does not start the old one.
    add(&e, &m, &sid, "b", MODE_QUEUE).await;
    settle_down().await;
    assert_eq!(m.hits(), 1);
}

#[tokio::test]
async fn the_queue_waits_while_the_chat_waits_for_an_approval() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let expires = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let (_, code) = e.db.create_pending_approval(&sid, "run a command", "high", &expires).unwrap();
    add(&e, &m, &sid, "yes approve it", MODE_QUEUE).await;
    settle_down().await;
    assert_eq!(m.hits(), 0);
    assert_eq!(view_of(&e, &sid).await["waiting_for_you"], true);
    assert_eq!(e.db.count_open_approvals(&sid).unwrap(), 1, "a queued message approves nothing");
    m.release(100);
    e.db.decide_approval(&code, "denied", "owner", None).unwrap();
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["yes approve it"]);
}

#[tokio::test]
async fn only_the_owner_can_use_the_queue() {
    let e = env();
    let sid = chat(&e, "local_only");
    let id = put(&e, &sid, "k", "a");
    let agent = crate::principal::issue_agent(
        &e.db,
        &IssueAgent {
            agent_id: "bot".into(),
            session_id: sid.clone(),
            caps: vec![],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let phone = crate::principal::issue_device(
        &e.db,
        &IssueDevice { name: "phone".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: None },
    )
    .unwrap();
    let base = format!("/api/chat-queue/{sid}");
    let every = [
        ("GET", base.clone(), None),
        ("DELETE", base.clone(), None),
        ("POST", format!("{base}/items"), Some(json!({ "text": "x", "client_key": "z" }))),
        ("PUT", format!("{base}/items/{id}"), Some(json!({ "text": "x" }))),
        ("DELETE", format!("{base}/items/{id}"), None),
        ("POST", format!("{base}/items/{id}/now"), Some(json!({ "mode": "interrupt" }))),
        ("POST", format!("{base}/items/{id}/resend"), None),
        ("POST", format!("{base}/order"), Some(json!({ "ids": [] }))),
        ("POST", format!("{base}/continue"), None),
    ];
    // The routes' own check, without the gateway's allowlist in front of it.
    let alone = Router::new()
        .nest("/api", routes())
        .layer(axum::Extension(Principal::Agent(agent.0.clone())))
        .with_state(e.state.clone());
    for (method, uri, body) in every {
        for (app, token) in [(&e.app, &agent.1), (&e.app, &phone.1), (&alone, &agent.1)] {
            let (st, v) = call(app, method, &uri, token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri}: {v}");
        }
    }
    assert_eq!(store::pending(&e.db, &sid).unwrap().len(), 1);
}

#[tokio::test]
async fn at_most_twenty_messages_wait_and_the_text_stays_out_of_the_audit_log() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    for n in 0..MAX_ITEMS {
        add(&e, &m, &sid, &format!("zebra-{n}"), MODE_QUEUE).await;
    }
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(item(&m, "zebra-more", MODE_QUEUE))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(!v.to_string().contains("zebra"), "{v}");
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("added"));
    assert!(!audit.contains("zebra"), "{audit}");
    let (st, v) = owner(&e, "DELETE", &sid, "", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["items"], json!([]));
}
