//! The queue through the real router. The model is a loopback mock whose
//! replies wait until the test lets them go, so nothing depends on speed.

use super::store::{self, New, MODE_QUEUE, QUEUED, UNSURE};
use super::*;
use crate::btw::tests::{call, env, Env, ROOT};
use crate::principal::{DeviceScope, IssueAgent, IssueDevice};
use crate::providers::DEAD_ADDRESS;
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

#[tokio::test]
async fn a_message_that_gets_no_reply_stays_and_is_not_written_twice() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let mut bad = item(&m, "a", MODE_QUEUE);
    bad["endpoint"] = json!(format!("{DEAD_ADDRESS}/v1"));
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
    assert!(v["items"][0]["changed"].as_str().unwrap().starts_with("Local Only is on, so only a model on this computer"), "{v}");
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

/// Guard: when the inbox cannot be read, a queued message waits.
#[tokio::test]
async fn the_queue_waits_when_the_inbox_cannot_be_read() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    e.db.with_conn(|c| Ok(c.execute_batch("ALTER TABLE inbox_cards RENAME TO inbox_cards_away")?)).unwrap();
    add(&e, &m, &sid, "hello", MODE_QUEUE).await;
    settle_down().await;
    assert_eq!(m.hits(), 0);
    // The same field as before for an older page, and one that says why.
    let view = view_of(&e, &sid).await;
    assert_eq!(view["waiting_for_you"], true, "{view}");
    assert_eq!(view["questions_unchecked"], true, "{view}");
    e.db.with_conn(|c| Ok(c.execute_batch("ALTER TABLE inbox_cards_away RENAME TO inbox_cards")?)).unwrap();
    assert_eq!(view_of(&e, &sid).await["questions_unchecked"], false);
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

/// Wait until the sender is gone: nothing more will be sent without a request.
async fn sender_gone(e: &Env, sid: &str) {
    until("the sender to leave", || !has_sender(&e.state, sid)).await;
}

async fn paused_and_gone(e: &Env, sid: &str, reason: &str) {
    until("the pause", || store::paused(&e.db, sid).unwrap().as_deref() == Some(reason)).await;
    sender_gone(e, sid).await;
}

fn root() -> Principal {
    Principal::Owner(OwnerPrincipal { session_id: None })
}

fn sql(e: &Env, statement: &str, value: &str) {
    e.db.with_conn(|c| {
        c.execute(statement, [value])?;
        Ok(())
    })
    .unwrap();
}

fn dead_item(m: &Model, text: &str, mode: &str) -> Value {
    let mut v = item(m, text, mode);
    v["endpoint"] = json!(format!("{DEAD_ADDRESS}/v1"));
    v
}

#[tokio::test]
async fn a_revoked_sign_in_sends_nothing_more() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    let (id, token, _) = crate::principal::issue_owner_session(&e.db).unwrap();
    let uri = format!("/api/chat-queue/{sid}/items");
    for t in ["a", "b"] {
        let (st, v) = call(&e.app, "POST", &uri, &token, Some(item(&m, t, MODE_QUEUE))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    assert!(crate::principal::revoke(&e.db, &id).unwrap());
    m.release(100);
    until("the pause or the queue to empty", || !has_sender(&e.state, &sid)).await;
    assert_eq!(m.asked(), ["first"]);
    assert_eq!(view_of(&e, &sid).await["paused"], SIGNED_OUT);
    // A sign-in that is still good takes over.
    let (st, v) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["first", "a", "b"]);
}

#[tokio::test]
async fn a_pause_holds_a_second_message_that_asked_to_go_at_once() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let expires = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let (_, code) = e.db.create_pending_approval(&sid, "run", "high", &expires).unwrap();
    add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(dead_item(&m, "c", MODE_INTERRUPT))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    e.db.decide_approval(&code, "denied", "owner", None).unwrap();
    // "c" moved to the front, gets no reply, and "b" must then wait.
    sender_gone(&e, &sid).await;
    assert_eq!(store::paused(&e.db, &sid).unwrap().as_deref(), Some(NOT_SENT));
    assert_eq!(m.hits(), 0);
}

/// A message refused once, then a later turn, then claimed again when the
/// gateway stops, before or after it was written again.
#[tokio::test]
async fn a_crash_after_an_earlier_refusal_loses_no_message() {
    for wrote_again in [false, true] {
        let (e, m) = (env(), model().await);
        let sid = chat(&e, "local_only");
        let (st, _) = owner(&e, "POST", &sid, "/items", Some(dead_item(&m, "a", MODE_QUEUE))).await;
        assert_eq!(st, StatusCode::OK);
        paused_and_gone(&e, &sid, NOT_SENT).await;
        m.release(100);
        typed(&e, &m, &sid, "other").await;
        until("the reply", || !e.state.agents.runs.is_working(&sid)).await;
        let id = store::pending(&e.db, &sid).unwrap().remove(0).id;
        assert!(store::claim(&e.db, &id).unwrap());
        if wrote_again {
            let q = Queued { item_id: id.clone(), stored: None };
            user_event(&e.db, &sid, "a", false, Some(&q)).unwrap();
        }
        let v = view_of(&e, &sid).await;
        let want = if wrote_again { UNSURE } else { QUEUED };
        assert_eq!(v["items"][0]["state"], want, "wrote_again={wrote_again}: {v}");
    }
}

#[tokio::test]
async fn a_line_answered_again_belongs_to_that_attempt() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let (st, _) = owner(&e, "POST", &sid, "/items", Some(dead_item(&m, "a", MODE_QUEUE))).await;
    assert_eq!(st, StatusCode::OK);
    paused_and_gone(&e, &sid, NOT_SENT).await;
    sql(&e, "UPDATE chat_queue SET endpoint = ?1", &m.endpoint);
    let (st, _) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::OK);
    until("the model", || m.hits() == 1).await;
    assert_eq!(store::pending(&e.db, &sid).unwrap()[0].event_id, None);
    // The gateway stops after the reply was saved: the message counts as sent.
    m.release(100);
    finished(&e, &sid).await;
    sql(&e, "UPDATE chat_queue SET state = ?1", "sending");
    let v = view_of(&e, &sid).await;
    assert_eq!(v["items"], json!([]), "{v}");
    assert_eq!(user_texts(&e, &sid), ["a"]);
}

#[tokio::test]
async fn a_message_queued_as_stop_landed_does_not_start() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    stop_button(&e, &sid).await;
    let v = add(&e, &m, &sid, "a", MODE_QUEUE).await;
    assert_eq!(v["paused"], STOPPED, "{v}");
    assert!(!has_sender(&e.state, &sid));
    assert_eq!(m.hits(), 1);
}

/// A database that refuses to store any reply.
fn refuse_replies(e: &Env) {
    e.db.with_conn(|c| {
        c.execute_batch(
            "CREATE TRIGGER no_reply BEFORE INSERT ON events WHEN NEW.actor_kind = 'assistant'
             BEGIN SELECT RAISE(ABORT, 'no'); END;",
        )?;
        Ok(())
    })
    .unwrap();
}

fn last_frame(e: &Env, sid: &str) -> (String, Value) {
    let f = e.state.agents.runs.attach(sid, None).unwrap().replay.pop().unwrap();
    (f.event, serde_json::from_str(&f.data).unwrap())
}

#[tokio::test]
async fn a_partial_reply_that_cannot_be_saved_is_reported() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    refuse_replies(&e);
    let (st, v) = call(&e.app, "POST", &format!("/api/sessions/{sid}/cancel"), ROOT, None).await;
    assert_eq!((st, v["saved"].as_bool()), (StatusCode::OK, Some(false)), "{v}");
    let (event, data) = last_frame(&e, &sid);
    assert_eq!((event.as_str(), data["saved"].as_bool()), ("cancelled", Some(false)));
}

#[tokio::test]
async fn an_interrupt_that_cannot_save_starts_no_reply_over_the_text() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    refuse_replies(&e);
    let v = add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
    assert_eq!((v["saved"].as_bool(), v["paused"].as_str()), (Some(false), Some(NOT_SAVED)), "{v}");
    assert!(!has_sender(&e.state, &sid));
}

/// While the partial text is being saved, other chats go on, and this run can
/// neither be written to, finished nor replaced.
#[test]
fn saving_a_partial_reply_holds_up_only_its_own_run() {
    let hub = crate::agents::sessions::RunHub::default();
    let mine = hub.begin("mine").unwrap();
    let other = hub.begin("other").unwrap();
    let (done, heard) = std::sync::mpsc::channel();
    let mut worker = None;
    let (outcome, saved) = hub.cancel_keeping("mine", |_, _, _| {
        let (h, mine, other) = (hub.clone(), mine.clone(), other.clone());
        worker = Some(std::thread::spawn(move || {
            let went_on = h.publish("other", &other, "delta", json!({ "delta": "x" }));
            let wrote = h.publish("mine", &mine, "delta", json!({ "delta": "late" }));
            let took = h.begin_finish("mine", &mine);
            let began = h.begin("mine").is_ok();
            done.send((went_on, wrote, took, began)).unwrap();
        }));
        // Only a registry that stays locked keeps this waiting.
        let got = heard.recv_timeout(Duration::from_secs(20));
        assert_eq!(got.ok(), Some((true, false, false, false)));
        true
    });
    worker.unwrap().join().unwrap();
    assert_eq!((outcome, saved), (CancelOutcome::Cancelled, true));
    assert_eq!(hub.snapshot("mine").unwrap().state, RunState::Cancelled);
}

/// The reply claims its own finish before the interrupt arrives.
#[tokio::test]
async fn a_reply_that_finishes_first_is_kept_in_full() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    let hub = e.state.agents.runs.clone();
    let epoch = hub.snapshot(&sid).unwrap().epoch;
    assert!(hub.begin_finish(&sid, &epoch));
    add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
    e.db.append_event(&sid, "assistant", "qwen3", "message", json!({ "text": "all of it" }), false).unwrap();
    hub.finish(&sid, &epoch, RunState::Done, "done", json!({}));
    m.release(100);
    finished(&e, &sid).await;
    let saved = texts(&e, &sid);
    assert_eq!(saved[1], ("assistant".into(), "all of it".into()), "{saved:?}");
    assert_eq!(saved.len(), 4, "{saved:?}");
    assert_eq!(m.asked(), ["first", "b"]);
}

/// The interrupt arrives while the model is held back.
#[tokio::test]
async fn an_interrupt_that_comes_first_saves_the_partial_once() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "b", MODE_INTERRUPT).await;
    until("b to be sent", || m.hits() == 2).await;
    m.release(100);
    finished(&e, &sid).await;
    let saved = texts(&e, &sid);
    assert_eq!(saved.len(), 4, "{saved:?}");
    assert_eq!(saved[1].1, format!("part-1 \n\n{CUT_OFF}"));
}

#[tokio::test]
async fn the_message_being_answered_is_taken_and_cannot_be_changed() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let v = add(&e, &m, &sid, "a", MODE_QUEUE).await;
    let a = id_of(&v, "a");
    until("the model", || m.hits() == 1).await;
    assert_eq!(view_of(&e, &sid).await["items"][0]["state"], "sending");
    let (st, _) = owner(&e, "PUT", &sid, &format!("/items/{a}"), Some(json!({ "text": "late" }))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = owner(&e, "DELETE", &sid, &format!("/items/{a}"), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.hits(), 1);
}

#[tokio::test]
async fn a_message_queued_behind_the_one_being_answered_goes_next() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    until("the model", || m.hits() == 1).await;
    let v = add(&e, &m, &sid, "b", MODE_QUEUE).await;
    assert!(v["paused"].is_null(), "{v}");
    assert_eq!((v["items"][0]["state"].as_str(), v["items"][1]["state"].as_str()), (Some("sending"), Some(QUEUED)), "{v}");
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["a", "b"]);
    assert_eq!(user_texts(&e, &sid), ["a", "b"]);
}

#[tokio::test]
async fn the_queue_can_be_changed_while_its_first_message_is_answered() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    until("the model", || m.hits() == 1).await;
    let mut v = Value::Null;
    for t in ["b", "c", "d"] {
        v = add(&e, &m, &sid, t, MODE_QUEUE).await;
    }
    let (a, b, c, d) = (id_of(&v, "a"), id_of(&v, "b"), id_of(&v, "c"), id_of(&v, "d"));
    let (st, v) = owner(&e, "PUT", &sid, &format!("/items/{b}"), Some(json!({ "text": "b2" }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, v) = owner(&e, "POST", &sid, "/order", Some(json!({ "ids": [a, d, c, b] }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, v) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["paused"].is_null(), "{v}");
    let (st, v) = owner(&e, "POST", &sid, &format!("/items/{c}/now"), Some(json!({ "mode": MODE_SEND_NOW }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["paused"].is_null(), "{v}");
    until("c to be sent", || m.hits() == 2).await;
    m.release(100);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["a", "c", "d", "b2"]);
}

#[test]
fn parallel_claims_over_two_handles_have_one_winner() {
    let e = env();
    let sid = chat(&e, "local_only");
    let other = Database::open(&e.state.config.db_path).unwrap();
    for n in 0..40 {
        let id = put(&e, &sid, &format!("k{n}"), "a");
        let go = std::sync::Barrier::new(8);
        let wins: usize = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|i| {
                    let (db, id, go) = (if i % 2 == 0 { &e.db } else { &other }, &id, &go);
                    s.spawn(move || {
                        go.wait();
                        usize::from(store::claim(db, id).unwrap_or(false))
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(wins, 1, "round {n}");
    }
}

#[tokio::test]
async fn a_model_file_changed_after_queueing_is_refused() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    let file = tempfile::Builder::new().suffix(".gguf").tempfile().unwrap();
    std::fs::write(file.path(), b"GGUF1234").unwrap();
    let name = file.path().file_name().unwrap().to_string_lossy().to_string();
    let meta = std::fs::metadata(file.path()).unwrap();
    let changed = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    e.db.upsert_model_file(&crate::db::model_files::ModelFileRecord {
        path: file.path().to_string_lossy().to_string(),
        file_name: name.clone(),
        size: meta.len() as i64,
        mtime_unix: changed,
        sha256: "x".into(),
        gguf_version: Some(3),
        status: "unverified".into(),
        expected_sha256: None,
        first_seen: "2026-01-01T00:00:00Z".into(),
        last_checked: "2026-01-01T00:00:00Z".into(),
        detail: String::new(),
    })
    .unwrap();
    let mut body = item(&m, "a", MODE_QUEUE);
    body["model_id"] = json!(name);
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    std::fs::write(file.path(), b"GGUF1234 and more").unwrap();
    m.release(100);
    paused_and_gone(&e, &sid, NOT_SENT).await;
    let v = view_of(&e, &sid).await;
    assert!(v["items"][0]["note"].as_str().unwrap().contains("integrity"), "{v}");
    assert_eq!(m.hits(), 1);
    assert_eq!(user_texts(&e, &sid), ["first"]);
}

#[tokio::test]
async fn a_model_that_starts_to_run_elsewhere_is_refused() {
    use crate::providers::model_origin::tests::{engine, Reply};
    use std::sync::atomic::{AtomicBool, Ordering};
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "api_ok");
    typed(&e, &m, &sid, "first").await;
    let away = Arc::new(AtomicBool::new(false));
    let moved = away.clone();
    let local = engine(move |route, _| match route {
        "POST /api/show" if moved.load(Ordering::SeqCst) => {
            Reply::json(200, r#"{"remote_model":"m","remote_host":"https://cloud.invalid"}"#)
        }
        _ => Reply::json(200, "{}"),
    })
    .await;
    let mut body = item(&m, "a", MODE_QUEUE);
    body["endpoint"] = json!(local.v1());
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    away.store(true, Ordering::SeqCst);
    m.release(100);
    paused_and_gone(&e, &sid, NOT_SENT).await;
    assert_eq!(local.chats(), 0);
    assert_eq!(view_of(&e, &sid).await["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_interrupted_paid_call_leaves_no_open_reservation() {
    let (e, m, paid) = (env(), model().await, model().await);
    let sid = chat(&e, "api_ok");
    let body = paid_item(&e, &paid);
    let (st, v) = owner(&e, "POST", &sid, "/items", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    until("the paid call", || paid.hits() == 1).await;
    add(&e, &m, &sid, "next", MODE_INTERRUPT).await;
    let paid_row = || -> String {
        e.db.with_conn(|c| Ok(c.query_row("SELECT status FROM spend_ledger WHERE paid = 1", [], |r| r.get(0))?))
            .unwrap()
    };
    until("the reservation to be settled", || paid_row() != "reserved").await;
    assert_eq!(paid_row(), "unconfirmed");
    m.release(100);
    finished(&e, &sid).await;
}

#[tokio::test]
async fn a_sender_that_panics_frees_the_chat_and_pauses() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let v = add(&e, &m, &sid, PANIC_TEXT, MODE_QUEUE).await;
    let id = id_of(&v, PANIC_TEXT);
    paused_and_gone(&e, &sid, BROKE).await;
    let v = view_of(&e, &sid).await;
    assert_eq!(v["items"][0]["state"], QUEUED, "{v}");
    let (st, _) = owner(&e, "PUT", &sid, &format!("/items/{id}"), Some(json!({ "text": "a" }))).await;
    assert_eq!(st, StatusCode::OK);
    m.release(100);
    let (st, _) = owner(&e, "POST", &sid, "/continue", None).await;
    assert_eq!(st, StatusCode::OK);
    finished(&e, &sid).await;
    assert_eq!(m.asked(), ["a"]);
}

#[tokio::test]
async fn an_interrupt_that_finds_the_chat_busy_stays_an_interrupt() {
    let e = env();
    let sid = chat(&e, "local_only");
    let id = put(&e, &sid, "k", "a");
    assert!(store::move_first(&e.db, &sid, &id, MODE_INTERRUPT).unwrap());
    assert!(store::claim(&e.db, &id).unwrap());
    e.state.agents.runs.begin(&sid).ok().unwrap();
    let claimed = store::pending(&e.db, &sid).unwrap().remove(0);
    assert_eq!(send(&e.state, &root(), &sid, &claimed).await, None);
    let back = store::pending(&e.db, &sid).unwrap().remove(0);
    assert_eq!((back.state.as_str(), back.mode.as_str()), (QUEUED, MODE_INTERRUPT));
}

#[tokio::test]
async fn send_again_sends_that_message_only() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    let id = crashed(&e, &sid, true);
    put(&e, &sid, "k2", "b");
    sql(&e, "UPDATE chat_queue SET endpoint = ?1", &m.endpoint);
    m.release(100);
    view_of(&e, &sid).await;
    let (st, v) = owner(&e, "POST", &sid, &format!("/items/{id}/resend"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    sender_gone(&e, &sid).await;
    assert_eq!(m.asked(), ["a"]);
    let v = view_of(&e, &sid).await;
    assert_eq!((v["items"][0]["text"].as_str(), v["paused"].as_str()), (Some("b"), Some(RESTARTED)), "{v}");
}

#[test]
fn a_panic_while_saving_still_ends_the_run() {
    let hub = crate::agents::sessions::RunHub::default();
    hub.begin("s").unwrap();
    let outcome = hub.cancel_keeping("s", |_, _, _| panic!("test panic"));
    assert_eq!(outcome, (CancelOutcome::Cancelled, false));
    assert!(!hub.is_working("s"), "the run is not left working");
    hub.begin("s").unwrap();
    assert_eq!(hub.cancel("s"), CancelOutcome::Cancelled, "Stop works again");
}

/// The line was written, the gateway stopped, and another turn was answered
/// since: that reply says nothing about this message.
#[tokio::test]
async fn only_the_next_message_counts_as_the_reply() {
    let e = env();
    let sid = chat(&e, "local_only");
    crashed(&e, &sid, true);
    for who in ["user", "assistant"] {
        e.db.append_event(&sid, who, "owner", "message", json!({ "text": "other" }), false).unwrap();
    }
    let v = view_of(&e, &sid).await;
    assert_eq!(v["items"][0]["state"], UNSURE, "{v}");
}

/// Every message that leaves the queue is traced as its own turn (#48), and
/// one that was stopped stays "cancelled" although its partial reply is saved.
#[tokio::test]
async fn each_queued_message_gets_its_own_turn() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    add(&e, &m, &sid, "a", MODE_QUEUE).await;
    add(&e, &m, &sid, "b", MODE_QUEUE).await;
    m.release(2);
    until("the last queued message", || m.hits() == 3).await;
    until("its first words", || e.state.agents.runs.snapshot(&sid).is_some_and(|r| r.partial_text.contains("part-"))).await;
    stop_button(&e, &sid).await;
    let turns = || {
        crate::trace_log::store::Recorder::global().flush();
        crate::trace_log::store::turns(&e.db, &sid, 10).unwrap()
    };
    until("three closed turns", || {
        let t = turns();
        t.len() == 3 && t.iter().flatten().all(|r| r.status != "running")
    })
    .await;
    let spans = turns();
    let status: Vec<&str> =
        spans.iter().map(|t| t.iter().find(|r| r.kind == "turn").unwrap().status.as_str()).collect();
    assert_eq!(status, ["cancelled", "ok", "ok"], "newest first: {spans:?}");
    assert!(spans.iter().all(|t| t.iter().any(|r| r.kind == "model_call")), "{spans:?}");
}

#[tokio::test]
async fn a_reorder_that_fails_keeps_the_old_order() {
    let (e, m) = (env(), model().await);
    let sid = chat(&e, "local_only");
    typed(&e, &m, &sid, "first").await;
    let mut v = Value::Null;
    for t in ["a", "b", "c"] {
        v = add(&e, &m, &sid, t, MODE_QUEUE).await;
    }
    let (a, b, c) = (id_of(&v, "a"), id_of(&v, "b"), id_of(&v, "c"));
    e.db.with_conn(|x| {
        x.execute_batch(&format!(
            "CREATE TRIGGER refuse BEFORE UPDATE OF position ON chat_queue WHEN NEW.id = '{b}'
             BEGIN SELECT RAISE(ABORT, 'no'); END;"
        ))?;
        Ok(())
    })
    .unwrap();
    let (st, v) = owner(&e, "POST", &sid, "/order", Some(json!({ "ids": [c, b, a] }))).await;
    assert_ne!(st, StatusCode::OK, "{v}");
    let v = view_of(&e, &sid).await;
    let order: Vec<&str> = v["items"].as_array().unwrap().iter().map(|i| i["text"].as_str().unwrap()).collect();
    assert_eq!(order, ["a", "b", "c"], "{v}");
}
