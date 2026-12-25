//! How long the gateway waits for a model. Loopback stand-ins only.

use super::bot_turn_tests::{bot, call, env, Env};
use super::*;
use crate::providers::net::{self, SHORT_WAITS, TEST_WAITS};
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
const CUT_OFF: &str = crate::chat_queue::CUT_OFF;

fn short() {
    TEST_WAITS.set(Some(SHORT_WAITS));
}

fn delta(field: &str, text: &str) -> String {
    format!("data: {{\"choices\":[{{\"delta\":{{\"{field}\":\"{text}\"}}}}]}}\n\n")
}

fn piece(text: &str) -> String {
    delta("content", text)
}

const DONE: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
/// Lines that keep a connection open and carry no text.
const KEEP_ALIVE: &str = ": ping\n\ndata: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";

struct Engine {
    base: String,
    heard: UnboundedReceiver<()>,
    closed: UnboundedReceiver<()>,
}

/// A stand-in engine. After a chat request it sends the headers, if `head`,
/// then each text after its pause in milliseconds. It ends the answer after
/// that if `end`, and otherwise stays quiet until the gateway leaves.
async fn engine(head: bool, script: Vec<(u64, String)>, end: bool) -> Engine {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (heard_tx, heard) = unbounded_channel();
    let (closed_tx, closed) = unbounded_channel();
    tokio::spawn(async move {
        while let Ok((sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
            let (script, heard, closed) = (script.clone(), heard_tx.clone(), closed_tx.clone());
            tokio::spawn(async move {
                let (mut read, mut write) = sock.into_split();
                let mut buf = vec![0u8; 16384];
                let _ = read.read(&mut buf).await;
                let _ = heard.send(());
                let answer = async {
                    if head {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                        let _ = write.write_all(head.as_bytes()).await;
                    }
                    for (pause, text) in script {
                        tokio::time::sleep(Duration::from_millis(pause)).await;
                        if write.write_all(text.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    if end {
                        let _ = write.shutdown().await;
                    }
                    std::future::pending::<()>().await;
                };
                let gone = async {
                    while matches!(read.read(&mut [0u8; 1024]).await, Ok(1..)) {}
                };
                tokio::select! {
                    _ = answer => {}
                    _ = gone => {}
                }
                let _ = closed.send(());
            });
        }
    });
    Engine { base, heard, closed }
}

async fn within<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), wait).await.unwrap_or_else(|_| panic!("timed out: {what}"))
}

fn request(uri: &str, body: &Value) -> Request<Body> {
    Request::post(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn chat(e: &Env, privacy: &str) -> String {
    let body = json!({ "title": "t", "provider": "ollama", "model_id": "llama3", "privacy_class": privacy });
    let (_, session) = call(&e.app, "POST", "/api/sessions", Some(body)).await;
    session["id"].as_str().unwrap().to_string()
}

/// Send a message and read its stream to the end, as `(event, data)`.
fn say(e: &Env, sid: &str, base: &str, privacy: &str) -> tokio::task::JoinHandle<Vec<(String, Value)>> {
    let uri = format!("/api/sessions/{sid}/messages/stream");
    let body = json!({ "text": "hello", "provider": "ollama", "model_id": "llama3", "endpoint": base, "privacy_class": privacy });
    let app = e.app.clone();
    tokio::spawn(async move {
        let response = app.oneshot(request(&uri, &body)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 22).await.unwrap();
        String::from_utf8_lossy(&bytes)
            .split("\n\n")
            .filter_map(|frame| {
                let field = |name: &str| frame.lines().find_map(|l| l.strip_prefix(name)).map(str::trim);
                Some((field("event:")?.to_string(), serde_json::from_str(field("data:")?).unwrap_or(Value::Null)))
            })
            .collect()
    })
}

fn saved(e: &Env, sid: &str) -> Vec<String> {
    e.state
        .db
        .list_events_since(sid, 0)
        .unwrap()
        .into_iter()
        .filter(|ev| ev.actor_kind == "assistant")
        .map(|ev| ev.payload["text"].as_str().unwrap_or("").to_string())
        .collect()
}

fn error(events: &[(String, Value)]) -> String {
    let found = events.iter().find(|(name, _)| name == "error");
    found.unwrap_or_else(|| panic!("no error: {events:?}")).1["error"].as_str().unwrap_or("").to_string()
}

/// One streamed reply from `engine`: its events, what was saved, and whether
/// the request to the engine was closed.
async fn reply(mut engine: Engine) -> (Vec<(String, Value)>, Vec<String>) {
    short();
    let e = env();
    let sid = chat(&e, "local_only").await;
    let events = within("the reply ends", say(&e, &sid, &engine.base, "local_only")).await.unwrap();
    within("the engine request closes", engine.closed.recv()).await;
    (events, saved(&e, &sid))
}

#[test]
fn the_limits_and_their_messages() {
    let w = net::waits();
    let slow = |s: net::TooSlow| s.to_string();
    assert_eq!(
        slow(net::TooSlow::NotStarted(w.first_local)),
        "The model did not start answering within 10 minutes. It may still be loading."
    );
    assert_eq!(slow(net::TooSlow::Quiet(w.silent_local)), "The model stopped answering for 2 minutes.");
    assert_eq!(slow(net::TooSlow::Quiet(w.silent_outside)), "The model stopped answering for 90 seconds.");
    assert_eq!(net::spoken(Duration::from_secs(60)), "1 minute");
    assert_eq!(
        [w.connect, w.first_outside, w.stream_total_outside, w.answer_outside].map(|d| d.as_secs()),
        [10, 120, 1800, 600]
    );
    assert_eq!([w.answer_local, w.answer_local_stoppable, w.model_load].map(|d| d.as_secs()), [600, 1800, 600]);
}

/// Longer than every limit a whole reply has, with hidden reasoning first.
#[tokio::test]
async fn a_slow_reply_that_keeps_arriving_is_whole() {
    let mut script: Vec<(u64, String)> = (0..6).map(|_| (500, delta("reasoning_content", "hm"))).collect();
    script.extend("abcdefgh".chars().map(|c| (500, piece(&c.to_string()))));
    script.push((0, DONE.into()));
    let started = Instant::now();
    let (events, texts) = reply(engine(true, script, true).await).await;
    assert!(started.elapsed() > SHORT_WAITS.stream_total_outside);
    assert!(events.iter().any(|(name, _)| name == "done"), "{events:?}");
    assert_eq!(texts, ["abcdefgh"]);
}

#[tokio::test]
async fn quiet_before_the_first_piece_ends_it() {
    // With and without headers.
    for head in [false, true] {
        let (events, texts) = reply(engine(head, vec![], false).await).await;
        assert_eq!(error(&events), "The model did not start answering within 3 seconds. It may still be loading.");
        assert!(texts.is_empty(), "{texts:?}");
    }
}

#[tokio::test]
async fn quiet_in_the_middle_keeps_what_arrived() {
    let (events, texts) = reply(engine(true, vec![(0, piece("Part"))], false).await).await;
    assert_eq!(error(&events), "The model stopped answering for 1500 milliseconds. What had arrived is kept.");
    assert_eq!(texts, [format!("Part\n\n{CUT_OFF}")]);
}

#[tokio::test]
async fn keep_alive_lines_do_not_keep_it_waiting_for_ever() {
    let pings = |n: usize| (0..n).map(|_| (400, KEEP_ALIVE.to_string()));
    let (events, texts) = reply(engine(true, pings(40).collect(), false).await).await;
    assert_eq!(error(&events), "The model did not start answering within 3 seconds. It may still be loading.");
    assert!(texts.is_empty(), "{texts:?}");

    let script = std::iter::once((0, piece("Part"))).chain(pings(40)).collect();
    let (events, texts) = reply(engine(true, script, false).await).await;
    assert_eq!(error(&events), "The model stopped answering for 2500 milliseconds. What had arrived is kept.");
    assert_eq!(texts, [format!("Part\n\n{CUT_OFF}")]);
}

/// Stop before the headers, before the first piece and in the middle: the
/// request closes at once, and the chat takes the next message.
#[tokio::test]
async fn stop_ends_it_in_every_phase() {
    // With the real limits, so only Stop can end these on a slow computer.
    for (head, script) in [(false, vec![]), (true, vec![]), (true, vec![(0, piece("Part"))])] {
        let e = env();
        let sid = chat(&e, "local_only").await;
        let kept = !script.is_empty();
        let mut engine = engine(head, script, false).await;
        let reading = say(&e, &sid, &engine.base, "local_only");
        within("the request arrives", engine.heard.recv()).await;
        if kept {
            within("the text is shown", async {
                loop {
                    let (_, run) = call(&e.app, "GET", &format!("/api/sessions/{sid}/run"), None).await;
                    if run["run"]["partial_text"] == "Part" {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
        }
        let pressed = Instant::now();
        let (_, stopped) = call(&e.app, "POST", &format!("/api/sessions/{sid}/cancel"), Some(json!({}))).await;
        assert_eq!(stopped["cancelled"], true, "{stopped}");
        within("the engine request closes", engine.closed.recv()).await;
        assert!(pressed.elapsed() < Duration::from_secs(1), "{:?}", pressed.elapsed());
        let events = within("the stream ends", reading).await.unwrap();
        assert!(events.iter().any(|(name, _)| name == "cancelled"), "{events:?}");
        let expected: Vec<String> = kept.then(|| format!("Part\n\n{CUT_OFF}")).into_iter().collect();
        assert_eq!(saved(&e, &sid), expected);

        // Neither the run nor the send lock is still held.
        let next = engine_answering("next").await;
        let events = within("the next reply", say(&e, &sid, &next.base, "local_only")).await.unwrap();
        assert!(events.iter().any(|(name, _)| name == "done"), "{events:?}");
    }
}

async fn engine_answering(text: &str) -> Engine {
    engine(true, vec![(0, piece(text)), (0, DONE.into())], true).await
}

/// A paid price for `model`, so the call is reserved.
fn price(e: &Env, provider: &str, model: &str) {
    let row = crate::spend::prices::PriceRow {
        provider: provider.into(),
        model_pattern: model.into(),
        match_kind: "exact".into(),
        input_per_m: 1.0,
        output_per_m: 1.0,
        cache_read_per_m: None,
        cache_write_per_m: None,
        source: "test".into(),
        effective_from: "2026-01-01".into(),
        expires_on: "2099-01-01".into(),
    };
    crate::spend::prices::upsert(&e.state.db, row).unwrap();
}

fn ledger(e: &Env) -> Vec<(String, f64)> {
    e.state
        .db
        .with_conn(|c| {
            let mut rows = c.prepare("SELECT status, reserved_usd FROM spend_ledger")?;
            let found = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(found.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

/// An engine reached over the internet: the shorter limits and a total one,
/// and the money stays reserved.
#[tokio::test]
async fn a_stream_from_outside_has_a_total_limit_and_keeps_its_reservation() {
    short();
    const HOST: &str = "reply-wait-outside.example.com";
    net::test_names::set(HOST, &[&["127.0.0.1"]]);
    // Pieces close together, so that only the total limit can end this one.
    let script = (0..80).map(|_| (100, piece("x"))).collect();
    for (script, expected) in [
        (script, "The reply took longer than 4 seconds, so it was stopped. What had arrived is kept."),
        (vec![], "The model did not start answering within 2 seconds. It may still be loading."),
    ] {
        let mut engine = engine(true, script, false).await;
        let e = env();
        price(&e, "ollama", "llama3");
        let sid = chat(&e, "api_ok").await;
        let base = engine.base.replace("127.0.0.1", HOST);
        let events = within("the reply ends", say(&e, &sid, &base, "api_ok")).await.unwrap();
        within("the engine request closes", engine.closed.recv()).await;
        assert_eq!(error(&events), expected);
        let rows = ledger(&e);
        assert_eq!(rows.len(), 1, "one call, not repeated: {rows:?}");
        assert_eq!(rows[0].0, "unconfirmed");
        assert!(rows[0].1 > 0.0);
        within("one request", engine.heard.recv()).await;
        assert!(engine.heard.try_recv().is_err());
    }
}

/// A paid answer that timed out: asked once, and the money stays reserved.
#[tokio::test]
async fn a_paid_answer_that_timed_out_keeps_its_reservation() {
    short();
    let e = env();
    let (id, mut heard) = bot(&e, "reply-wait-paid-bot", None).await;
    let uri = format!("/api/bots/{id}/messages");
    let (_, answer) = within("it ends", call(&e.app, "POST", &uri, Some(json!({ "content": "hello" })))).await;
    let message = answer["error"].as_str().unwrap_or_default();
    // The stand-in is on this computer, so it has that limit.
    assert!(message.contains("did not answer within 800 milliseconds"), "{answer}");
    let rows = ledger(&e);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "unconfirmed");
    assert!(rows[0].1 > 0.0);
    heard.recv().await;
    assert!(heard.try_recv().is_err(), "asked again");
}

fn unstreamed(provider: &str, model: &str, endpoint: Option<String>) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![crate::providers::ChatMessage { role: "user".into(), content: "hello".into() }],
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 8192,
    }
}

async fn failure(req: &GenerationRequest) -> String {
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    vault.set_key(&req.provider, "sk-test-not-real".into());
    let permit = crate::spend::Permit::unmetered_for_test(req);
    let answer = within("it ends", generate_completion(req, &permit, &vault, true, 0.0)).await;
    answer.expect_err("no answer came").to_string()
}

/// Outside 600 ms in the short form, the owner's machines 800 ms, and 1400 ms
/// where there is a Stop.
#[tokio::test]
async fn an_unstreamed_answer_has_the_limit_of_its_destination() {
    // The check of where a local model runs is not what is timed here, so a
    // busy computer gets longer for it.
    TEST_WAITS.set(Some(net::Waits { model_check: Duration::from_secs(15), ..SHORT_WAITS }));
    let silent = engine(false, vec![], false).await;
    for provider in ["claude", "gemini"] {
        let model = format!("reply-wait-{provider}");
        crate::providers::set_test_base_url(&model, Some(silent.base.clone()));
        let message = failure(&unstreamed(provider, &model, None)).await;
        assert_eq!(message, "The model did not answer within 600 milliseconds.", "{provider}");
    }
    // By the destination, not the provider: under a name that counts as the
    // internet the limit is the outside one.
    const HOST: &str = "reply-wait-unstreamed.example.com";
    net::test_names::set(HOST, &[&["127.0.0.1"]]);
    let far = format!("{}/v1", silent.base.replace("127.0.0.1", HOST));
    let message = failure(&unstreamed("openai_compat", "m", Some(far))).await;
    assert_eq!(message, "The model did not answer within 600 milliseconds.");
    for (provider, base) in [("openai_compat", format!("{}/v1", silent.base)), ("ollama", silent.base.clone())] {
        let req = unstreamed(provider, "m", Some(base));
        assert_eq!(failure(&req).await, "The model did not answer within 800 milliseconds.", "{provider}");
        let message = net::with_stop(failure(&req)).await;
        assert_eq!(message, "The model did not answer within 1400 milliseconds.", "{provider}");
    }
}

/// The phone's temporary chat has "Stop waiting", so it gets the longer limit.
#[tokio::test]
async fn a_temporary_chat_waits_as_long_as_a_stoppable_one() {
    short();
    let silent = engine(false, vec![], false).await;
    let e = env();
    let body = json!({ "provider": "ollama", "model_id": "llama3", "endpoint": silent.base,
                       "messages": [{ "role": "user", "content": "hello" }] });
    let started = Instant::now();
    let (_, answer) = within("it ends", call(&e.app, "POST", "/api/temp-chat/reply", Some(body))).await;
    // The message names the limit, so the time itself is checked too.
    assert!(started.elapsed() >= SHORT_WAITS.answer_local_stoppable, "{:?}", started.elapsed());
    let message = answer["error"].as_str().unwrap_or_default();
    assert_eq!(message, "The model took longer than 1400 milliseconds, so TOOL stopped waiting. Nothing is sent again.");
}

/// The chat has a Stop button too: an answer it does not stream, from a server
/// on this computer, gets the longer limit.
#[tokio::test]
async fn an_unstreamed_chat_reply_waits_as_long_as_a_stoppable_one() {
    short();
    let silent = engine(false, vec![], false).await;
    let e = env();
    e.state.vault.set_key("openai_compat", "sk-test-not-real".into());
    let sid = chat(&e, "api_ok").await;
    let body = json!({ "text": "hello", "provider": "openai_compat", "model_id": "m",
                       "endpoint": format!("{}/v1", silent.base), "privacy_class": "api_ok" });
    let response = e.app.clone().oneshot(request(&format!("/api/sessions/{sid}/messages/stream"), &body)).await.unwrap();
    let stream = within("it ends", axum::body::to_bytes(response.into_body(), 1 << 22)).await.unwrap();
    let stream = String::from_utf8_lossy(&stream);
    assert!(stream.contains("The model did not answer within 1400 milliseconds."), "{stream}");
}

/// Where there is no Stop button, leaving ends the call to the model. A real
/// server, and the real limits, which are far longer than this test waits.
#[tokio::test]
async fn a_request_that_is_dropped_ends_the_call_to_the_model() {
    let e = env();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = listener.local_addr().unwrap();
    let app = e.app.clone().into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut silent = engine(false, vec![], false).await;
    let paid = "reply-wait-dropped";
    crate::providers::set_test_base_url(paid, Some(silent.base.clone()));
    price(&e, "openai", paid);
    let v1 = format!("{}/v1", silent.base);
    crate::spend::slots::set(&e.state.db, "improve", "ollama", "llama3", Some(&v1), "owner").unwrap();
    let (first, _heard) = bot(&e, "reply-wait-bot-a", None).await;
    let (second, _other) = bot(&e, "reply-wait-bot-b", None).await;
    // Both bots answer from the engine above.
    for model in ["reply-wait-bot-a", "reply-wait-bot-b"] {
        crate::providers::set_test_base_url(model, Some(silent.base.clone()));
    }
    let chat = chat(&e, "api_ok").await;
    let team = json!({ "task": "t", "strategy": "solo", "privacy_class": "api_ok", "participants": [
        { "id": "a", "display_name": "A", "provider": "openai", "model_id": paid, "role": "planner", "muted": false }] });
    let paths: [(&str, String, Value); 7] = [
        ("bot message", format!("/api/bots/{first}/messages"), json!({ "content": "hello" })),
        ("bot handoff", format!("/api/bots/{first}/delegate"), json!({ "target_bot_id": second, "task": "hello" })),
        (
            "cascade",
            "/api/cascade/solve".into(),
            json!({ "prompt": "p", "test_code": "pass", "fast_provider": "openai", "fast_model": paid, "privacy_class": "api_ok" }),
        ),
        ("team", "/api/teams/run".into(), team),
        ("improve prompt", "/api/prompt/improve".into(), json!({ "text": "hello" })),
        (
            "side question",
            "/api/btw/ask".into(),
            json!({ "session_id": chat, "question": "what?", "provider": "openai", "model_id": paid,
                    "privacy_class": "api_ok", "allow_paid": true }),
        ),
        (
            "/v1",
            "/v1/chat/completions".into(),
            json!({ "model": paid, "provider": "openai", "messages": [{ "role": "user", "content": "hello" }] }),
        ),
    ];
    for (name, uri, body) in paths {
        let body = body.to_string();
        let mut client = tokio::net::TcpStream::connect(gateway).await.unwrap();
        let head = format!(
            "POST {uri} HTTP/1.1\r\nHost: 127.0.0.1:7700\r\nAuthorization: Bearer {ROOT}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        client.write_all(format!("{head}{body}").as_bytes()).await.unwrap();
        let mut answered = vec![0u8; 2048];
        tokio::select! {
            heard = within(name, silent.heard.recv()) => assert!(heard.is_some()),
            n = client.read(&mut answered) => {
                panic!("{name} answered without the model: {}", String::from_utf8_lossy(&answered[..n.unwrap_or(0)]))
            }
        }
        assert!(silent.closed.try_recv().is_err(), "{name}");
        drop(client);
        within(name, silent.closed.recv()).await;
        assert!(silent.heard.try_recv().is_err(), "{name} asked again");
    }
}

/// The end of a stream ends the reply, though the engine keeps the connection.
#[tokio::test]
async fn done_ends_the_reply_at_once() {
    let (events, texts) = reply(engine(true, vec![(0, piece("whole")), (0, DONE.into())], false).await).await;
    assert!(events.iter().any(|(name, _)| name == "done"), "{events:?}");
    assert_eq!(texts, ["whole"]);
}

/// The message has been answered in part, so Continue must not send it again.
#[tokio::test]
async fn a_queued_message_with_part_of_a_reply_is_not_sent_again() {
    short();
    let e = env();
    let sid = chat(&e, "local_only").await;
    let mut engine = engine(true, vec![(0, piece("Part"))], false).await;
    let queue = format!("/api/chat-queue/{sid}");
    for (text, key) in [("first", uuid::Uuid::new_v4()), ("second", uuid::Uuid::new_v4())] {
        let item = json!({ "text": text, "client_key": key.to_string(), "mode": "queue",
                           "provider": "ollama", "model_id": "llama3", "endpoint": engine.base });
        let (status, v) = call(&e.app, "POST", &format!("{queue}/items"), Some(item)).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        if text == "first" {
            within("the first is asked", engine.heard.recv()).await;
        }
    }
    let view = within("the queue pauses", async {
        loop {
            let (_, view) = call(&e.app, "GET", &queue, None).await;
            if view["paused"].is_string() {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(view["paused"], crate::chat_queue::REPLY_FAILED, "{view}");
    let waiting: Vec<&str> = view["items"].as_array().unwrap().iter().filter_map(|i| i["text"].as_str()).collect();
    assert_eq!(waiting, ["second"], "{view}");
    assert!(engine.heard.try_recv().is_err(), "sent again");

    let (status, v) = call(&e.app, "POST", &format!("{queue}/continue"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    within("the second is asked", engine.heard.recv()).await;
    let asked: Vec<String> = e
        .state
        .db
        .list_events_since(&sid, 0)
        .unwrap()
        .into_iter()
        .filter(|ev| ev.actor_kind == "user")
        .map(|ev| ev.payload["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(asked, ["first", "second"]);
}

/// The error says whether the chat holds what was shown, and a Stop that
/// arrives while it is being saved is too late to save it again.
#[tokio::test]
async fn a_timed_out_reply_is_saved_once_and_says_so() {
    short();
    for (script, kept) in [(vec![(0, piece("Part"))], true), (vec![], false)] {
        let e = env();
        let sid = chat(&e, "local_only").await;
        STOP_WHILE_SAVING.lock().unwrap().insert(sid.clone(), None);
        let engine = engine(true, script, false).await;
        let events = within("the reply ends", say(&e, &sid, &engine.base, "local_only")).await.unwrap();
        let data = &events.iter().find(|(name, _)| name == "error").expect("an error").1;
        assert_eq!(data["saved"], kept, "{data}");
        let told = STOP_WHILE_SAVING.lock().unwrap().remove(&sid).flatten();
        assert_eq!(told, Some(CancelOutcome::TooLate));
        assert_eq!(saved(&e, &sid).len(), usize::from(kept));
    }
}

/// Stop ends streamed sends only, so this one has the limit without it.
#[tokio::test]
async fn an_unstreamed_send_has_the_limit_without_stop() {
    short();
    let silent = engine(false, vec![], false).await;
    let e = env();
    let sid = chat(&e, "local_only").await;
    let body = json!({ "text": "hello", "provider": "ollama", "model_id": "llama3",
                       "endpoint": silent.base, "privacy_class": "local_only" });
    let response = e.app.clone().oneshot(request(&format!("/api/sessions/{sid}/messages"), &body)).await.unwrap();
    let answer = within("it ends", axum::body::to_bytes(response.into_body(), 1 << 22)).await.unwrap();
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.contains("did not answer within 800 milliseconds"), "{answer}");
}