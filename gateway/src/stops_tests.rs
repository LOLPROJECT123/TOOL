//! Stop, through the real router, with stand-in engines on loopback. No real
//! provider is ever called.

use super::*;
use crate::btw::tests::{call, env, Env, ROOT};
use crate::principal::{DeviceScope, IssueAgent, IssueDevice, OwnerPrincipal};
use axum::body::Body;
use axum::routing::post;
use axum::Router;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn known(id: &str) -> bool {
    let r = registry();
    r.running.keys().any(|k| k.1 == id) || r.early.iter().any(|(k, _)| k.1 == id) || r.ended.iter().any(|(k, ..)| k.1 == id)
}

fn running(id: &str) -> bool {
    registry().running.keys().any(|k| k.1 == id)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("waited too long: {what}");
}

/// A local engine that keeps a request unanswered while `hold` is set, and
/// counts the requests whose connection was then closed.
#[derive(Clone)]
struct StandIn {
    endpoint: String,
    hold: Arc<AtomicBool>,
    got: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
}

impl StandIn {
    fn got(&self) -> usize {
        self.got.load(Ordering::SeqCst)
    }
    fn closed(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }
}

/// `answers_model_check`: with `false` even the engine's question about the
/// model gets no answer, so nothing of the chat is ever sent to it.
async fn stand_in(answers_model_check: bool) -> StandIn {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s = StandIn {
        endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
        hold: Arc::new(AtomicBool::new(true)),
        got: Default::default(),
        closed: Default::default(),
    };
    let served = s.clone();
    tokio::spawn(async move {
        loop {
            let accepted = if answers_model_check {
                crate::providers::model_origin::tests::accept_chat(&listener).await
            } else {
                listener.accept().await
            };
            let Ok((mut sock, _)) = accepted else { return };
            let s = served.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    let Some(split) = text.find("\r\n\r\n") else { continue };
                    let len = text[..split]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        break;
                    }
                }
                s.got.fetch_add(1, Ordering::SeqCst);
                if s.hold.load(Ordering::SeqCst) {
                    while sock.read(&mut chunk).await.unwrap_or(0) > 0 {}
                    s.closed.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                let out = json!({
                    "choices": [ { "message": { "role": "assistant", "content": "answer [S1]" } } ],
                    "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    out.len(),
                    out
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    s
}

fn chat(e: &Env, privacy: &str) -> String {
    e.db.create_session("c", privacy, "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

fn local(sid: &str, s: &StandIn) -> Value {
    json!({ "session_id": sid, "question": "q", "provider": "ollama", "model_id": "qwen3", "endpoint": s.endpoint })
}

/// A side question sent as the page sends it, with its run id.
async fn ask(app: Router, token: String, id: String, body: Value) -> (StatusCode, Value) {
    send(app, "/api/btw/ask".into(), token, id, body).await
}

async fn send(app: Router, uri: String, token: String, id: String, body: Value) -> (StatusCode, Value) {
    let mut b = axum::http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("content-type", "application/json")
        .header(RUN_ID_HEADER, id);
    if !token.is_empty() {
        b = b.header("authorization", format!("Bearer {token}"));
    }
    let res = app.oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn asking(e: &Env, id: &str, body: Value) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    tokio::spawn(ask(e.app.clone(), ROOT.into(), id.into(), body))
}

async fn stop_as(e: &Env, token: &str, id: &str) -> (StatusCode, Value) {
    call(&e.app, "POST", &format!("/api/stops/{id}"), token, None).await
}

async fn stop_state(e: &Env, id: &str) -> String {
    let (status, out) = stop_as(e, ROOT, id).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    out["state"].as_str().unwrap().to_string()
}

/// (status, paid, price source) of every ledger row.
fn ledger(e: &Env) -> Vec<(String, bool, String)> {
    e.db.with_conn(|c| {
        let mut q = c.prepare("SELECT status, paid, COALESCE(price_source, '') FROM spend_ledger ORDER BY rowid")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .unwrap()
}

async fn history(e: &Env, sid: &str) -> usize {
    let (_, out) = call(&e.app, "GET", &format!("/api/btw/history/{sid}"), ROOT, None).await;
    out["items"].as_array().unwrap().len()
}

fn assert_stopped(reply: (StatusCode, Value)) {
    assert_eq!(reply.0, StatusCode::CONFLICT, "{}", reply.1);
    assert_eq!(reply.1["stopped"], true, "{}", reply.1);
}

#[tokio::test]
async fn a_stop_during_the_call_ends_the_request_and_keeps_no_half_answer() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");
    let id = new_id();
    let run = asking(&e, &id, local(&sid, &s));
    until("the model has the question", || s.got() == 1).await;
    assert_eq!(ledger(&e)[0].0, "reserved");

    assert_eq!(stop_state(&e, &id).await, "stopped");
    // By the time "stopped" is said, the reservation is no longer open.
    assert_eq!(ledger(&e).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["unconfirmed"]);
    assert_stopped(run.await.unwrap());
    until("the connection to the model is closed", || s.closed() == 1).await;
    assert_eq!(history(&e, &sid).await, 0);
    assert!(e.db.list_usage(Some(&sid)).unwrap().is_empty(), "no made-up usage figures");

    // The next question works.
    s.hold.store(false, Ordering::SeqCst);
    let (status, out) = ask(e.app.clone(), ROOT.into(), new_id(), local(&sid, &s)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(history(&e, &sid).await, 1);
}

#[tokio::test]
async fn a_stop_before_the_question_is_sent_costs_nothing() {
    let e = env();
    let s = stand_in(false).await;
    let sid = chat(&e, "local_only");
    let id = new_id();
    let run = asking(&e, &id, local(&sid, &s));
    until("the engine is asked about the model", || s.got() == 1).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    assert_eq!(ledger(&e), [("settled".to_string(), false, "not sent".to_string())]);
    assert_eq!(history(&e, &sid).await, 0);

    let works = stand_in(true).await;
    works.hold.store(false, Ordering::SeqCst);
    let (status, out) = ask(e.app.clone(), ROOT.into(), new_id(), local(&sid, &works)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
}

#[tokio::test]
async fn a_stopped_paid_call_stays_counted() {
    let e = env();
    let s = stand_in(true).await;
    let model = "stoptest-paid";
    crate::providers::set_test_base_url(model, Some(s.endpoint.clone()));
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 2.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    let sid = chat(&e, "api_ok");
    let id = new_id();
    let body = json!({ "session_id": sid, "question": "q", "provider": "openai", "model_id": model, "allow_paid": true });
    let run = asking(&e, &id, body);
    until("the provider has the question", || s.got() == 1).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    let rows = ledger(&e);
    assert_eq!((rows.len(), rows[0].0.as_str(), rows[0].1), (1, "unconfirmed", true), "{rows:?}");
    assert!(crate::spend::provider_spent(&e.db, "openai").unwrap() > 0.0);
    assert_eq!(s.got(), 1, "a stop starts nothing else");
}

/// Closing the page is not the Stop button: it ends the request as it did
/// before there was one.
#[tokio::test]
async fn a_closed_page_settles_the_call_the_same_way() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");
    let id = new_id();
    let run = asking(&e, &id, local(&sid, &s));
    until("the model has the question", || s.got() == 1).await;
    run.abort();
    until("the run is gone", || !running(&id)).await;
    assert_eq!(ledger(&e)[0].0, "unconfirmed");
    assert_eq!(history(&e, &sid).await, 0);
}

#[tokio::test]
async fn only_the_owner_registers_or_stops_a_run() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");
    let req = IssueAgent {
        agent_id: "stop-agent".into(),
        session_id: sid.clone(),
        caps: vec![],
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: None,
    };
    let (_, agent) = crate::principal::issue_agent(&e.db, &req).unwrap();
    let phone = IssueDevice { name: "phone".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: None };
    let (_, phone) = crate::principal::issue_device(&e.db, &phone).unwrap();

    // Refused requests register nothing, not even for an instant.
    for token in ["", agent.as_str(), phone.as_str(), "wrong-token"] {
        let id = new_id();
        let (status, _) = ask(e.app.clone(), token.into(), id.clone(), local(&sid, &s)).await;
        assert!(status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN, "{status}");
        assert!(!known(&id), "{token}");
        let (status, _) = stop_as(&e, token, &id).await;
        assert!(status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN, "{status}");
        assert!(!known(&id), "{token}");
    }

    // The owner's id in another caller's hands: no stop, no block, no hint.
    let id = new_id();
    let run = asking(&e, &id, local(&sid, &s));
    until("the model has the question", || s.got() == 1).await;
    for token in [agent.as_str(), phone.as_str()] {
        let taken = stop_as(&e, token, &id).await;
        let free = stop_as(&e, token, &new_id()).await;
        assert_eq!((taken.0, &taken.1), (free.0, &free.1), "the same answer for any id");
        assert_eq!(taken.0, StatusCode::FORBIDDEN);
        let taken = ask(e.app.clone(), token.into(), id.clone(), local(&sid, &s)).await;
        let free = ask(e.app.clone(), token.into(), new_id(), local(&sid, &s)).await;
        assert_eq!(taken, free);
    }
    assert!(running(&id), "still running");
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
}

#[tokio::test]
async fn a_run_id_is_used_by_one_run_at_a_time() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");
    let id = new_id();
    let run = asking(&e, &id, local(&sid, &s));
    until("the model has the question", || s.got() == 1).await;
    let second = ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s));
    let (status, out) = tokio::time::timeout(Duration::from_secs(10), second).await.expect("refused at once");
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out["stopped"].is_null(), "refused, not stopped: {out}");
    assert_eq!((s.got(), running(&id)), (1, true));
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
}

#[tokio::test]
async fn a_stop_that_comes_first_keeps_the_run_from_starting() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");
    let id = new_id();
    assert_eq!(stop_state(&e, &id).await, "stopping");
    assert_stopped(ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s)).await);
    assert_eq!((s.got(), ledger(&e).len()), (0, 0));
    assert_eq!(stop_state(&e, &id).await, "stopped");
}

#[tokio::test]
async fn a_run_that_has_answered_says_so() {
    let e = env();
    let s = stand_in(true).await;
    s.hold.store(false, Ordering::SeqCst);
    let sid = chat(&e, "local_only");
    let id = new_id();
    let (status, out) = ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(stop_state(&e, &id).await, "finished");
}

#[tokio::test]
async fn an_id_that_is_not_in_the_form_is_refused() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");
    let long = "a".repeat(33);
    let upper = "A".repeat(32);
    for id in ["abc", long.as_str(), upper.as_str(), "0123456789abcdef0123456789abcdeg"] {
        let (status, out) = ask(e.app.clone(), ROOT.into(), id.into(), local(&sid, &s)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}: {out}");
        assert_eq!(stop_as(&e, ROOT, id).await.0, StatusCode::BAD_REQUEST, "{id}");
        assert!(!known(id), "{id}");
    }
    assert_eq!(s.got(), 0);
}

#[test]
fn what_is_remembered_is_limited_in_number_and_time() {
    let mut r = Registry::default();
    let start = Instant::now();
    let key = |n: usize| ("owner".to_string(), format!("{n:032x}"));
    for n in 0..KEEP + 1 {
        assert!(matches!(r.ask(&key(n), start), Ask::NotStarted));
        r.end(&key(10_000 + n), Ended::Finished, start);
    }
    assert_eq!((r.early.len(), r.ended.len()), (KEEP, KEEP));
    // The oldest went first.
    assert!(matches!(r.start(&key(0), start), Start::Run(_)));
    assert!(matches!(r.start(&key(1), start), Start::StoppedBefore));
    assert!(matches!(r.start(&key(2), start + KEEP_FOR), Start::Run(_)));
    assert_eq!((r.early.len(), r.ended.len()), (0, 0));
}

/// The same request can reach the gateway twice.
#[tokio::test]
async fn an_id_that_has_ended_does_not_start_again() {
    let e = env();
    let s = stand_in(true).await;
    let sid = chat(&e, "local_only");

    // Stopped while running.
    let id = new_id();
    let run = asking(&e, &id, local(&sid, &s));
    until("the model has the question", || s.got() == 1).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    s.hold.store(false, Ordering::SeqCst);
    assert_stopped(ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s)).await);
    assert_eq!(s.got(), 1);

    // Stopped before it came.
    let id = new_id();
    assert_eq!(stop_state(&e, &id).await, "stopping");
    for _ in 0..2 {
        assert_stopped(ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s)).await);
    }
    assert_eq!(s.got(), 1);

    // Answered.
    let id = new_id();
    let (status, out) = ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let (status, out) = ask(e.app.clone(), ROOT.into(), id.clone(), local(&sid, &s)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out["stopped"].is_null(), "used, not stopped: {out}");
    assert!(out["error"].as_str().unwrap().contains("already used"), "{out}");
    assert_eq!((s.got(), stop_state(&e, &id).await.as_str()), (2, "finished"));
}

/// Answers with its head and half a body, then waits. Gives the endpoint, and
/// counts the half answers sent and the connections closed.
async fn half_answer() -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let (half, closed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (h, c) = (half.clone(), closed.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let (h, c) = (h.clone(), c.clone());
            tokio::spawn(async move {
                let mut chunk = [0u8; 65536];
                let _ = sock.read(&mut chunk).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5000\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"half")
                    .await;
                h.fetch_add(1, Ordering::SeqCst);
                while sock.read(&mut chunk).await.unwrap_or(0) > 0 {}
                c.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    (endpoint, half, closed)
}

#[tokio::test]
async fn a_stop_in_the_middle_of_the_answer_keeps_none_of_it() {
    let e = env();
    let (endpoint, half, closed) = half_answer().await;
    let sid = chat(&e, "local_only");
    let id = new_id();
    let body = json!({ "session_id": sid, "question": "q", "provider": "ollama", "model_id": "qwen3", "endpoint": endpoint });
    let run = asking(&e, &id, body);
    until("half the answer", || half.load(Ordering::SeqCst) == 1).await;
    // Time for the half to be read.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    until("the connection is closed", || closed.load(Ordering::SeqCst) == 1).await;
    assert_eq!(ledger(&e).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["unconfirmed"]);
    assert_eq!(history(&e, &sid).await, 0);
}

#[tokio::test]
async fn a_stop_while_the_body_is_on_its_way_ends_the_run() {
    let e = env();
    let id = new_id();
    let body = Body::from_stream(futures_util::stream::pending::<Result<axum::body::Bytes, std::io::Error>>());
    let req = axum::http::Request::post("/api/btw/ask")
        .header("host", "127.0.0.1:7700")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {ROOT}"))
        .header(RUN_ID_HEADER, id.clone())
        .body(body)
        .unwrap();
    let app = e.app.clone();
    let run = tokio::spawn(async move { app.oneshot(req).await.unwrap().status() });
    until("running", || running(&id)).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_eq!(run.await.unwrap(), StatusCode::CONFLICT);
    assert!(ledger(&e).is_empty());
}

#[tokio::test]
async fn a_handler_that_panics_is_no_longer_listed() {
    let release = Arc::new(tokio::sync::Notify::new());
    let held = release.clone();
    let boom = owner_route(post(move || {
        let held = held.clone();
        async move {
            held.notified().await;
            let none: Option<StatusCode> = None;
            none.expect("on purpose")
        }
    }));
    let id = new_id();
    let run = run_x(boom, &id);
    until("running", || running(&id)).await;
    release.notify_one();
    assert!(run.await.is_err());
    assert!(!running(&id));
    assert_eq!(stop_run(owner_key(&id), STOP_WAIT).await, "stopped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_an_answer_at_the_same_moment_agree() {
    // Fewer than are remembered: other tests share the list.
    for round in 0..100u64 {
        let app = owner_route(post(move || async move {
            tokio::time::sleep(Duration::from_micros(round % 7 * 400)).await;
            StatusCode::OK
        }));
        let id = new_id();
        let run = run_x(app, &id);
        tokio::time::sleep(Duration::from_micros(round % 5 * 500)).await;
        let said = stop_run(owner_key(&id), STOP_WAIT).await;
        let got = run.await.unwrap();
        // "stopping": the stop came before the run, which is then refused.
        assert!(
            matches!(
                (said, got),
                ("stopped" | "stopping", StatusCode::CONFLICT) | ("finished", StatusCode::OK)
            ),
            "round {round}: {said}, {got}"
        );
        assert!(!running(&id));
    }
}

/// A bot whose paid model is a stand-in on loopback.
async fn bot(e: &Env, model: &str) -> (String, StandIn) {
    let s = stand_in(true).await;
    crate::providers::set_test_base_url(model, Some(s.endpoint.clone()));
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 2.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    let made = e.state.superbot.create_bot("Helper", "Helps", None, None, None, Some("openai"), Some(model), None).unwrap();
    (made.id, s)
}

fn sending(e: &Env, uri: &str, id: &str, body: Value) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    tokio::spawn(send(e.app.clone(), uri.into(), ROOT.into(), id.into(), body))
}

/// Who wrote each line of a bot's chat.
fn senders(e: &Env, bot: &str) -> Vec<String> {
    e.state.superbot.list_messages(bot).unwrap().into_iter().map(|m| m.sender).collect()
}

/// Sends, stops while the model is answering, and checks what every stopped
/// bot turn leaves. Then sends again, which works.
async fn stop_a_turn(e: &Env, uri: &str, body: Value, bot_id: &str, s: &StandIn) {
    let id = new_id();
    let run = sending(e, uri, &id, body);
    until("the model has the message", || s.got() == 1).await;
    assert_eq!(stop_state(e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    until("the connection to the model is closed", || s.closed() == 1).await;
    assert_eq!(e.state.superbot.get_bot(bot_id).unwrap().unwrap().status, "idle");
    assert_eq!(ledger(e).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["unconfirmed"]);
}

#[tokio::test]
async fn a_stopped_bot_message_keeps_the_message_and_no_reply() {
    let e = env();
    let (b, s) = bot(&e, "stoptest-bot").await;
    let uri = format!("/api/bots/{b}/messages");
    stop_a_turn(&e, &uri, json!({ "content": "hello" }), &b, &s).await;
    // The first line is the bot's greeting.
    assert_eq!(senders(&e, &b), ["bot", "user"]);

    s.hold.store(false, Ordering::SeqCst);
    let (status, out) = sending(&e, &uri, &new_id(), json!({ "content": "again" })).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{out}");
}

#[tokio::test]
async fn a_stopped_hand_off_keeps_the_hand_off_and_no_reply() {
    let e = env();
    let (from, _) = bot(&e, "stoptest-from").await;
    let (to, s) = bot(&e, "stoptest-to").await;
    let uri = format!("/api/bots/{from}/delegate");
    let body = json!({ "target_bot_id": to, "task": "sum up" });
    stop_a_turn(&e, &uri, body.clone(), &to, &s).await;
    let handed = vec!["bot".to_string(), "handoff".to_string()];
    assert_eq!((senders(&e, &from), senders(&e, &to)), (handed.clone(), handed));

    s.hold.store(false, Ordering::SeqCst);
    let (status, out) = sending(&e, &uri, &new_id(), body).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{out}");
}

/// The first named bot has answered when the second is stopped, and the third
/// never starts.
#[tokio::test]
async fn a_stopped_channel_post_keeps_the_replies_already_there() {
    let e = env();
    let (first, a) = bot(&e, "stoptest-ch-a").await;
    let (second, b) = bot(&e, "stoptest-ch-b").await;
    let (third, c) = bot(&e, "stoptest-ch-c").await;
    a.hold.store(false, Ordering::SeqCst);
    let members = json!({ "name": "room", "topic": "t", "owner_bot_id": first, "member_bot_ids": [first, second, third] });
    let (status, channel) = call(&e.app, "POST", "/api/channels", ROOT, Some(members)).await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    let channel = channel["id"].as_str().unwrap().to_string();
    let uri = format!("/api/channels/{channel}/messages");

    let id = new_id();
    let run = sending(&e, &uri, &id, json!({ "content": format!("@{first} @{second} @{third} hello") }));
    until("the second model has the message", || b.got() == 1).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    let kept: Vec<String> =
        e.state.collab.list_channel_messages(&channel).unwrap().into_iter().map(|m| m.sender_kind).collect();
    assert_eq!(kept, ["human", "agent"]);
    assert_eq!((a.got(), b.got(), c.got()), (1, 1, 0));
    // The bot that never started reserved nothing.
    assert_eq!(ledger(&e).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["settled", "unconfirmed"]);
    assert_eq!(e.state.superbot.get_bot(&second).unwrap().unwrap().status, "idle");

    b.hold.store(false, Ordering::SeqCst);
    c.hold.store(false, Ordering::SeqCst);
    let (status, out) = sending(&e, &uri, &new_id(), json!({ "content": format!("@{second} again") })).await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{out}");
}

/// A team run is kept whole or not at all; the calls it made stay counted.
#[tokio::test]
async fn a_stopped_team_run_keeps_no_result() {
    let e = env();
    let (_, a) = bot(&e, "stoptest-team-a").await;
    let (_, b) = bot(&e, "stoptest-team-b").await;
    a.hold.store(false, Ordering::SeqCst);
    let member = |id: &str, model: &str, role: &str| {
        json!({ "id": id, "display_name": id, "provider": "openai", "model_id": model, "endpoint": null,
                "role": role, "muted": false, "max_cost_usd": null })
    };
    let body = json!({
        "task": "t", "strategy": "proposer_critic_revise", "privacy_class": "api_ok", "max_rounds": 1,
        "participants": [member("p1", "stoptest-team-a", "implementer"), member("p2", "stoptest-team-b", "critic")],
    });
    let id = new_id();
    let run = sending(&e, "/api/teams/run", &id, body);
    until("the second model has its turn", || b.got() == 1).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    until("the connection to the model is closed", || b.closed() == 1).await;
    assert!(e.db.list_team_runs().unwrap().is_empty());
    let rows: Vec<String> = ledger(&e).into_iter().map(|r| r.0).collect();
    assert_eq!(rows.last().map(String::as_str), Some("unconfirmed"), "{rows:?}");
    assert!(rows.iter().any(|status| status == "settled"), "the finished call stays counted: {rows:?}");
}

#[tokio::test]
async fn a_stopped_prompt_improvement_leaves_no_open_reservation() {
    let e = env();
    let s = stand_in(true).await;
    crate::spend::slots::set(&e.db, "improve", "ollama", "qwen3", Some(&s.endpoint), "owner").unwrap();
    let id = new_id();
    let run = sending(&e, "/api/prompt/improve", &id, json!({ "text": "a draft" }));
    until("the model has the draft", || s.got() == 1).await;
    assert_eq!(stop_state(&e, &id).await, "stopped");
    assert_stopped(run.await.unwrap());
    until("the connection to the model is closed", || s.closed() == 1).await;
    let rows: Vec<String> = ledger(&e).into_iter().map(|r| r.0).collect();
    assert_eq!(rows, vec!["unconfirmed"], "{rows:?}");
}

struct SlowToDrop(Arc<AtomicBool>);

impl Drop for SlowToDrop {
    fn drop(&mut self) {
        std::thread::sleep(Duration::from_millis(100));
        self.0.store(true, Ordering::SeqCst);
    }
}

fn owner_route(route: axum::routing::MethodRouter) -> Router {
    Router::new()
        .route("/x", route.layer(axum::middleware::from_fn(stoppable)))
        .layer(axum::Extension(Principal::Owner(OwnerPrincipal { session_id: None })))
}

fn run_x(app: Router, id: &str) -> tokio::task::JoinHandle<StatusCode> {
    let req = axum::http::Request::post("/x").header(RUN_ID_HEADER, id).body(Body::empty()).unwrap();
    tokio::spawn(async move { app.oneshot(req).await.unwrap().status() })
}

fn owner_key(id: &str) -> Key {
    ("owner".to_string(), id.to_string())
}

/// The layer itself keeps no run for anyone but the owner, also on a route that
/// lets another caller through.
#[tokio::test]
async fn another_callers_run_is_not_kept() {
    let device = crate::principal::DevicePrincipal { id: "d".into(), name: "d".into(), scopes: vec![], expires_at: 0 };
    let id = new_id();
    let asked = id.clone();
    let app = Router::new()
        .route(
            "/x",
            post(move || async move {
                assert!(!known(&asked));
                StatusCode::OK
            })
            .layer(axum::middleware::from_fn(stoppable)),
        )
        .layer(axum::Extension(Principal::Device(device)));
    assert_eq!(run_x(app, &id).await.unwrap(), StatusCode::OK);
    assert!(!known(&id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_is_said_only_after_the_handler_is_gone() {
    let gone = Arc::new(AtomicBool::new(false));
    let held = gone.clone();
    let app = owner_route(post(move || async move {
        let _held = SlowToDrop(held);
        std::future::pending::<()>().await
    }));
    let id = new_id();
    let run = run_x(app, &id);
    until("running", || running(&id)).await;
    assert_eq!(stop_run(owner_key(&id), STOP_WAIT).await, "stopped");
    assert!(gone.load(Ordering::SeqCst));
    assert_eq!(run.await.unwrap(), StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handler_that_takes_longer_to_end_is_still_stopping() {
    let entered = Arc::new(AtomicBool::new(false));
    let inside = entered.clone();
    let app = owner_route(post(move || async move {
        inside.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(600));
        std::future::pending::<()>().await
    }));
    let id = new_id();
    let run = run_x(app, &id);
    until("inside", || entered.load(Ordering::SeqCst)).await;
    assert_eq!(stop_run(owner_key(&id), Duration::from_millis(50)).await, "stopping");
    assert_eq!(stop_run(owner_key(&id), STOP_WAIT).await, "stopped");
    assert_eq!(run.await.unwrap(), StatusCode::CONFLICT);
}
