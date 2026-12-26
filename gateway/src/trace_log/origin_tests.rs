//! One turn for each way of asking a model other than a chat (#48). Models are
//! loopback stand-ins; a paid provider's address is redirected to one.

use super::store::{self, Recorder, Row};
use super::tests::{call, chat, engine, env, request, table_text, Engine, Env, ROOT};
use super::{export, Attrs, Kind, Origin, Span, Status};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

/// Every way but the chat.
const WAYS: [Origin; 8] = [
    Origin::Bot,
    Origin::SideQuestion,
    Origin::ImprovePrompt,
    Origin::Decision,
    Origin::Team,
    Origin::Cascade,
    Origin::V1,
    Origin::Compaction,
];
/// Those that can use a paid model, so the spending limit can refuse them.
const PAID: [Origin; 5] = [Origin::Bot, Origin::SideQuestion, Origin::Team, Origin::Cascade, Origin::V1];
/// Those that ask a model.
const ASKING: [Origin; 7] = [
    Origin::Bot,
    Origin::SideQuestion,
    Origin::ImprovePrompt,
    Origin::Decision,
    Origin::Team,
    Origin::Cascade,
    Origin::V1,
];

struct Asked {
    uri: String,
    body: Value,
    /// The chat the turn belongs to; empty for none.
    session: String,
}

fn model_of(way: Origin) -> String {
    format!("trace-{}", way.label())
}

/// A paid model at a stand-in, at `usd` per million tokens.
fn paid_model(e: &Env, model: &str, url: &str, usd: f64) {
    crate::providers::set_test_base_url(model, Some(url.to_string()));
    e.state.vault.set_key("openai", "sk-test-not-real".into());
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: usd,
            output_per_m: usd,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
}

fn slot(e: &Env, name: &str, url: &str) {
    crate::spend::slots::set(&e.db, name, "ollama", "qwen3", Some(url), "owner").unwrap();
}

/// What it takes to ask one way, with `word` in every text the request carries.
fn prepare(e: &Env, way: Origin, url: &str, word: &str, usd: f64) -> Asked {
    let model = model_of(way);
    let text = format!("{word} question");
    let outside = |uri: &str, body: Value| Asked { uri: uri.into(), body, session: String::new() };
    match way {
        Origin::Bot => {
            paid_model(e, &model, url, usd);
            let bot = e
                .state
                .superbot
                .create_bot(&format!("{word} bot"), word, None, None, None, Some("openai"), Some(&model), None)
                .unwrap();
            outside(&format!("/api/bots/{}/messages", bot.id), json!({ "content": text }))
        }
        Origin::SideQuestion => {
            paid_model(e, &model, url, usd);
            let sid = e
                .db
                .create_session(word, "api_ok", "qwen3", "ollama", "Auto", "Standard", "native")
                .unwrap()
                .id;
            let body = json!({ "session_id": sid, "question": text, "provider": "openai", "model_id": model,
                "allow_paid": true });
            Asked { uri: "/api/btw/ask".into(), body, session: sid }
        }
        Origin::ImprovePrompt => {
            slot(e, "improve", url);
            let sid = chat(e, word);
            let body = json!({ "text": text, "session_id": sid });
            Asked { uri: "/api/prompt/improve".into(), body, session: sid }
        }
        Origin::Decision => {
            slot(e, "decide", url);
            outside("/api/decide", json!({ "input": text, "choice": { "labels": ["a", "b"] } }))
        }
        Origin::Team => {
            paid_model(e, &model, url, usd);
            let member = |id: &str, role: &str| {
                json!({ "id": id, "display_name": format!("{word} {id}"), "provider": "openai", "model_id": model,
                    "endpoint": null, "role": role, "muted": false, "max_cost_usd": null })
            };
            let body = json!({ "task": text, "strategy": "solo", "privacy_class": "api_ok", "max_rounds": 2,
                "participants": [member("one", "implementer"), member("two", "critic")] });
            outside("/api/teams/run", body)
        }
        Origin::Cascade => {
            paid_model(e, &model, url, usd);
            let body = json!({ "prompt": text, "test_code": format!("assert True  # {word}"),
                "fast_provider": "openai", "fast_model": model });
            outside("/api/cascade/solve", body)
        }
        Origin::V1 => {
            paid_model(e, &model, url, usd);
            let body = json!({ "model": model, "provider": "openai",
                "messages": [ { "role": "user", "content": text } ] });
            outside("/v1/chat/completions", body)
        }
        Origin::Compaction => {
            let sid = chat(e, word);
            for i in 0..12 {
                let who = if i % 2 == 0 { "user" } else { "assistant" };
                let long = format!("{word} ").repeat(200);
                e.db.append_event(&sid, who, who, "message", json!({ "text": long }), false).unwrap();
            }
            Asked { uri: format!("/api/sessions/{sid}/compact"), body: json!({ "context_limit": 2048 }), session: sid }
        }
        Origin::Chat => unreachable!("the chat has its own tests"),
    }
}

async fn send(e: &Env, asked: &Asked) -> (StatusCode, String) {
    call(&e.app, "POST", &asked.uri, ROOT, Some(asked.body.clone())).await
}

fn rows(e: &Env) -> Vec<Row> {
    Recorder::global().flush();
    store::spans(&e.db, None, 0, i64::MAX).unwrap()
}

/// Every row once the writer has caught up and nothing is running.
async fn finished(e: &Env, what: &str) -> Vec<Row> {
    for _ in 0..3000 {
        let rows = rows(e);
        if !rows.is_empty() && rows.iter().all(|r| r.status != "running") {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what}: spans never finished: {:?}", rows(e));
}

/// Exactly one turn, of this origin, with its children; returns its end.
fn one_turn(rows: &[Row], way: Origin, session: &str) -> (String, Option<String>) {
    let what = way.label();
    let turns: Vec<&Row> = rows.iter().filter(|r| r.kind == "turn").collect();
    assert_eq!(turns.len(), 1, "{what}: {rows:?}");
    for r in rows {
        assert_eq!(r.origin.as_deref(), Some(what), "{what}: {rows:?}");
        assert_eq!(r.session_id, session, "{what}: {rows:?}");
        assert_eq!(r.trace_id, turns[0].trace_id, "{what}: {rows:?}");
        assert!(r.duration_ns.is_some(), "{what}: {rows:?}");
    }
    (turns[0].status.clone(), turns[0].error_class.clone())
}

fn end(status: &str, error: Option<&str>) -> (String, Option<String>) {
    (status.to_string(), error.map(str::to_string))
}

fn model_calls(rows: &[Row]) -> usize {
    rows.iter().filter(|r| r.kind == "model_call").count()
}

#[tokio::test]
async fn each_way_records_one_turn_with_its_origin() {
    for way in WAYS {
        let e = env();
        let url = engine(Engine::Replies, "x").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        let (st, body) = send(&e, &asked).await;
        assert_eq!(st, StatusCode::OK, "{}: {body}", way.label());
        let rows = finished(&e, way.label()).await;
        assert_eq!(one_turn(&rows, way, &asked.session), end("ok", None), "{}: {rows:?}", way.label());
        // Two proposals and one critique are one team turn.
        let calls = match way {
            Origin::Team => 3,
            Origin::Compaction => 0,
            _ => 1,
        };
        assert_eq!(model_calls(&rows), calls, "{}: {rows:?}", way.label());
        let compactions = rows.iter().filter(|r| r.kind == "compaction").count();
        assert_eq!(compactions, usize::from(way == Origin::Compaction), "{}: {rows:?}", way.label());
    }
}

#[tokio::test]
async fn a_refusal_ends_the_turn_as_refused() {
    for way in ASKING {
        let e = env();
        let url = engine(Engine::Replies, "x").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        match way {
            // The slot's address now points off this computer.
            Origin::ImprovePrompt | Origin::Decision => {
                e.db.with_conn(|c| Ok(c.execute("UPDATE utility_slots SET endpoint = 'http://192.0.2.1:9/v1'", [])?))
                    .unwrap();
            }
            _ => {
                e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &Value::Bool(true), true).unwrap();
            }
        }
        let (st, body) = send(&e, &asked).await;
        assert_ne!(st, StatusCode::OK, "{}: {body}", way.label());
        let rows = finished(&e, way.label()).await;
        let want = end("refused", Some("refused_before_sending"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {body} {rows:?}", way.label());
        assert!(rows.iter().all(|r| r.left_computer != Some(true)), "{rows:?}");
    }
}

#[tokio::test]
async fn a_spending_limit_refusal_is_recorded_as_one() {
    for way in PAID {
        let e = env();
        let url = engine(Engine::Replies, "x").await;
        // One call at this price is far past every limit.
        let asked = prepare(&e, way, &url, "word", 1_000_000_000.0);
        let (st, body) = send(&e, &asked).await;
        assert_ne!(st, StatusCode::OK, "{}: {body}", way.label());
        let rows = finished(&e, way.label()).await;
        let want = end("refused", Some("spend_refused"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {body} {rows:?}", way.label());
        assert_eq!(model_calls(&rows), 0, "{rows:?}");
    }
}

#[tokio::test]
async fn a_model_error_ends_the_turn_as_failed() {
    for way in ASKING {
        let e = env();
        let url = engine(Engine::Fails, "word").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        let (st, body) = send(&e, &asked).await;
        assert_ne!(st, StatusCode::OK, "{}: {body}", way.label());
        let rows = finished(&e, way.label()).await;
        let want = end("failed", Some("call_failed"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {body} {rows:?}", way.label());
    }
}

#[tokio::test]
async fn a_caller_that_goes_away_leaves_no_turn_running() {
    for way in ASKING {
        let e = env();
        let url = engine(Engine::Hangs, "x").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        let request = request("POST", &asked.uri, ROOT, Some(asked.body.clone()));
        let app = e.app.clone();
        let task = tokio::spawn(async move { app.oneshot(request).await.map(|r| r.status()) });
        for i in 0.. {
            if model_calls(&rows(&e)) > 0 {
                break;
            }
            assert!(i < 1500 && !task.is_finished(), "{}: the call never started: {:?}", way.label(), rows(&e));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        task.abort();
        let _ = task.await;
        let rows = finished(&e, way.label()).await;
        let want = end("cancelled", Some("cancelled"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {rows:?}", way.label());
    }
}

/// A cascade that escalates to a paid model at `strong`, after a draft that
/// does not pass. The request is answered with what there is.
async fn escalated(strong: Engine, usd: f64) -> (Env, Vec<Row>) {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let other = engine(strong, "word").await;
    let mut asked = prepare(&e, Origin::Cascade, &url, "word", 1.0);
    paid_model(&e, "trace-strong", &other, usd);
    asked.body["strong_provider"] = json!("openai");
    asked.body["strong_model"] = json!("trace-strong");
    asked.body["allow_paid_escalation"] = json!(true);
    let (st, body) = send(&e, &asked).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let rows = finished(&e, "cascade").await;
    (e, rows)
}

fn call_ends(rows: &[Row]) -> Vec<&str> {
    rows.iter().filter(|r| r.kind == "model_call").map(|r| r.status.as_str()).collect()
}

#[tokio::test]
async fn an_answered_turn_is_ok_and_keeps_the_last_calls_reason() {
    let (_e, rows) = escalated(Engine::Fails, 1.0).await;
    assert_eq!(one_turn(&rows, Origin::Cascade, ""), end("ok", Some("call_failed")), "{rows:?}");
    assert_eq!(call_ends(&rows), ["ok", "failed"], "{rows:?}");

    // The spending limit keeps the second request from being made.
    let (_e, rows) = escalated(Engine::Replies, 1_000_000_000.0).await;
    assert_eq!(one_turn(&rows, Origin::Cascade, ""), end("ok", Some("spend_refused")), "{rows:?}");
    assert_eq!(call_ends(&rows), ["ok"], "{rows:?}");

    let (_e, rows) = escalated(Engine::Declines, 1.0).await;
    assert_eq!(one_turn(&rows, Origin::Cascade, ""), end("ok", Some("provider_declined")), "{rows:?}");
    assert_eq!(call_ends(&rows), ["ok", "declined"], "{rows:?}");
}

#[tokio::test]
async fn a_refusal_after_a_request_was_sent_is_a_failure() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let mut asked = prepare(&e, Origin::Team, &url, "word", 1.0);
    // The second member is past the spending limit.
    paid_model(&e, "trace-critic", &url, 1_000_000_000.0);
    asked.body["participants"][1]["model_id"] = json!("trace-critic");
    let (st, body) = send(&e, &asked).await;
    assert_ne!(st, StatusCode::OK, "{body}");
    let rows = finished(&e, "team").await;
    let want = end("failed", Some("spend_refused"));
    assert_eq!(one_turn(&rows, Origin::Team, ""), want, "{body} {rows:?}");
    assert_eq!(call_ends(&rows), ["ok"], "{rows:?}");
}

#[tokio::test]
async fn a_decline_is_recorded_for_each_way() {
    for way in ASKING {
        let e = env();
        let url = engine(Engine::Declines, "x").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        let (st, body) = send(&e, &asked).await;
        let rows = finished(&e, way.label()).await;
        assert_ne!(st, StatusCode::OK, "{}: {body}", way.label());
        let want = end("declined", Some("provider_declined"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {body} {rows:?}", way.label());
        assert!(call_ends(&rows).contains(&"declined"), "{}: {rows:?}", way.label());
    }
}

#[tokio::test]
async fn a_team_whose_later_member_declines_is_declined() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let other = engine(Engine::Declines, "x").await;
    let mut asked = prepare(&e, Origin::Team, &url, "word", 1.0);
    paid_model(&e, "trace-critic", &other, 1.0);
    asked.body["participants"][1]["model_id"] = json!("trace-critic");
    let (st, body) = send(&e, &asked).await;
    assert_ne!(st, StatusCode::OK, "{body}");
    let rows = finished(&e, "team").await;
    let want = end("declined", Some("provider_declined"));
    assert_eq!(one_turn(&rows, Origin::Team, ""), want, "{body} {rows:?}");
    assert_eq!(call_ends(&rows), ["ok", "declined"], "{rows:?}");
}

#[tokio::test]
async fn an_engine_that_is_not_running_is_recorded_as_one() {
    // An address nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let url = format!("http://{closed}");
    for way in [Origin::ImprovePrompt, Origin::Decision, Origin::Team] {
        let e = env();
        let mut asked = prepare(&e, way, &url, "word", 1.0);
        if way == Origin::Team {
            for n in 0..2 {
                asked.body["participants"][n]["provider"] = json!("ollama");
                asked.body["participants"][n]["model_id"] = json!("qwen3");
                asked.body["participants"][n]["endpoint"] = json!(url);
            }
        }
        let (st, body) = send(&e, &asked).await;
        assert_ne!(st, StatusCode::OK, "{}: {body}", way.label());
        let rows = finished(&e, way.label()).await;
        let want = end("failed", Some("engine_unreachable"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {body} {rows:?}", way.label());
    }
}

#[tokio::test]
async fn a_stopped_request_ends_its_turn_as_cancelled() {
    let stoppable = [Origin::Bot, Origin::SideQuestion, Origin::ImprovePrompt, Origin::Team];
    for (n, way) in stoppable.into_iter().enumerate() {
        let e = env();
        let url = engine(Engine::Hangs, "x").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        let run = format!("{:032x}", 0x7ace_0000_u64 + n as u64);
        let mut ask = request("POST", &asked.uri, ROOT, Some(asked.body.clone()));
        ask.headers_mut().insert("x-run-id", run.parse().unwrap());
        let app = e.app.clone();
        let task = tokio::spawn(async move { app.oneshot(ask).await.map(|r| r.status()) });
        for i in 0.. {
            if model_calls(&rows(&e)) > 0 {
                break;
            }
            assert!(i < 1500 && !task.is_finished(), "{}: the call never started: {:?}", way.label(), rows(&e));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (st, body) = call(&e.app, "POST", &format!("/api/stops/{run}"), ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{}: {body}", way.label());
        assert_eq!(task.await.unwrap().unwrap(), StatusCode::CONFLICT, "{}", way.label());
        let rows = finished(&e, way.label()).await;
        let want = end("cancelled", Some("cancelled"));
        assert_eq!(one_turn(&rows, way, &asked.session), want, "{}: {rows:?}", way.label());
    }
}

#[tokio::test]
async fn a_fault_before_the_call_is_recorded_as_the_gateways() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let asked = prepare(&e, Origin::SideQuestion, &url, "word", 1.0);
    let block = "CREATE TRIGGER block_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'full'); END";
    e.db.with_conn(|c| Ok(c.execute_batch(block)?)).unwrap();
    let (st, body) = send(&e, &asked).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let rows = finished(&e, "btw").await;
    let want = end("failed", Some("internal"));
    assert_eq!(one_turn(&rows, Origin::SideQuestion, &asked.session), want, "{body} {rows:?}");
    assert_eq!(model_calls(&rows), 0, "{rows:?}");
}

#[tokio::test]
async fn a_simulated_bot_reply_records_nothing_and_two_bots_are_two_turns() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let mut asked = prepare(&e, Origin::Bot, &url, "word", 1.0);
    asked.body["simulate_only"] = json!(true);
    let (st, body) = send(&e, &asked).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(rows(&e).is_empty(), "{:?}", rows(&e));

    for name in ["first", "second"] {
        e.state
            .superbot
            .create_bot(name, "help", None, None, None, Some("openai"), Some("trace-bot"), None)
            .unwrap();
    }
    let post = json!({ "content": "@first @second hello" });
    let (st, body) = call(&e.app, "POST", "/api/channels/general/messages", ROOT, Some(post)).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let rows = finished(&e, "channel").await;
    let turns: Vec<&Row> = rows.iter().filter(|r| r.kind == "turn").collect();
    assert_eq!(turns.len(), 2, "{body} {rows:?}");
    assert_ne!(turns[0].trace_id, turns[1].trace_id);
    assert!(turns.iter().all(|r| r.origin.as_deref() == Some("bot") && r.status == "ok"), "{rows:?}");
}

#[tokio::test]
async fn an_unknown_chat_id_is_not_stored() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let mut asked = prepare(&e, Origin::ImprovePrompt, &url, "word", 1.0);
    asked.body["session_id"] = json!("zqx-not-a-chat");
    let (st, body) = send(&e, &asked).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let rows = finished(&e, "improve").await;
    assert_eq!(one_turn(&rows, Origin::ImprovePrompt, ""), end("ok", None), "{rows:?}");
    assert!(!table_text(&e.db).contains("zqx-not-a-chat"));
}

#[tokio::test]
async fn a_request_turned_away_before_a_turn_begins_has_no_row() {
    let e = env();
    let (st, body) =
        call(&e.app, "POST", "/api/sessions/no-such-chat/compact", ROOT, Some(json!({ "context_limit": 2048 }))).await;
    assert_ne!(st, StatusCode::OK, "{body}");

    // A model file that changed since it was recorded.
    let models = e.state.config.data_dir.join("models");
    std::fs::create_dir_all(&models).unwrap();
    let file = models.join("tampered-q4.gguf");
    let verify = |file: &std::path::Path| json!({ "path": file, "action": "verify" });
    // A header with no tensors and no metadata, which passes the scan.
    let header = *b"GGUF\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
    for (bytes, want) in [(&header[..], "unverified"), (b"GGUF\x03\x00\x00\x00EVIL-weights", "changed")] {
        std::fs::write(&file, bytes).unwrap();
        let (_, rec) = call(&e.app, "POST", "/api/models/integrity", ROOT, Some(verify(&file))).await;
        assert!(rec.contains(want), "{rec}");
    }
    let v1 = json!({ "model": "tampered-q4.gguf", "provider": "llamacpp",
        "messages": [ { "role": "user", "content": "hi" } ] });
    let (st, body) = call(&e.app, "POST", "/v1/chat/completions", ROOT, Some(v1)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let cascade = json!({ "prompt": "p", "test_code": "", "fast_provider": "llamacpp", "fast_model": "tampered-q4" });
    let (st, body) = call(&e.app, "POST", "/api/cascade/solve", ROOT, Some(cascade)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let team = json!({ "task": "t", "strategy": "solo", "privacy_class": "local_only",
        "participants": [ { "id": "p1", "display_name": "P1", "provider": "llamacpp",
            "model_id": "file:tampered-q4.gguf", "role": "implementer", "muted": false } ] });
    let (st, body) = call(&e.app, "POST", "/api/teams/run", ROOT, Some(team)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rows(&e).is_empty(), "{:?}", rows(&e));
}

#[tokio::test]
async fn benchmarks_council_checks_and_the_strategist_step_record_nothing() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let step = json!({ "session_id": "step-1", "prompt": "p", "target_score": 0.9, "provider": "ollama",
        "model_id": "qwen3", "endpoint": url, "privacy_class": "local_only" });
    let (st, body) = call(&e.app, "POST", "/api/router/strategist/step", ROOT, Some(step)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"model_called\":true"), "{body}");

    let reviewers: Vec<Value> = ["m-sec", "m-arch", "m-ver"]
        .iter()
        .map(|m| json!({ "provider": "ollama", "model_id": m, "endpoint": url }))
        .collect();
    let council = json!({ "submission": "pub fn a() {}", "reviewers": reviewers });
    let (st, body) = call(&e.app, "POST", "/api/council/sessions", ROOT, Some(council)).await;
    assert!(st.is_success(), "{body}");
    // The reviewers answered: their tokens were counted.
    let session: Value = serde_json::from_str(&body).unwrap();
    assert!(session["total_tokens"].as_u64().unwrap() > 0, "{body}");

    let run = json!({ "provider": "llamacpp", "model_id": "fake-model", "endpoint": format!("{url}/v1"),
        "a": {}, "b": { "temperature": 0.9 }, "trials": 1 });
    let (st, body) = call(&e.app, "POST", "/api/benchmark/run", ROOT, Some(run)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["run_id"].as_str().unwrap().to_string();
    for i in 0.. {
        let (_, body) = call(&e.app, "GET", &format!("/api/benchmark/runs/{id}/status"), ROOT, None).await;
        let state: Value = serde_json::from_str(&body).unwrap();
        if state["status"] != "running" {
            assert!(state["done_trials"].as_i64().unwrap() > 0, "{body}");
            break;
        }
        assert!(i < 1500, "{body}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(rows(&e).is_empty(), "{:?}", rows(&e));

    // Recording was on all along: a traced request writes its rows.
    let asked = prepare(&e, Origin::Decision, &url, "word", 1.0);
    let (st, body) = send(&e, &asked).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let traced = finished(&e, "decide").await;
    assert_eq!(one_turn(&traced, Origin::Decision, ""), end("ok", None), "{traced:?}");
}

/// A finished turn of `origin` (none: a row from before it was kept).
fn row_of(n: i64, origin: Option<Origin>) -> Span {
    Span {
        trace_id: format!("{n:032x}"),
        span_id: format!("{n:016x}"),
        parent_id: None,
        session_id: String::new(),
        kind: Kind::Turn,
        status: Status::Running,
        start_ns: n,
        duration_ns: None,
        attrs: Attrs { origin, ..Attrs::default() },
    }
}

/// The start times left after writing `rows` in order with a limit of 10.
fn kept(rows: &[(std::ops::Range<i64>, Option<Origin>)]) -> Vec<i64> {
    let e = env();
    for (range, origin) in rows {
        for n in range.clone() {
            store::write(&e.db, &row_of(n, *origin), 10).unwrap();
        }
    }
    self::rows(&e).iter().map(|r| r.start_ns).collect()
}

#[test]
fn many_other_requests_do_not_push_out_the_chats() {
    let v1 = Some(Origin::V1);
    for chats in [Some(Origin::Chat), None] {
        assert_eq!(kept(&[(0..4, chats), (4..30, v1)]), [0, 1, 2, 3, 24, 25, 26, 27, 28, 29], "{chats:?}");
    }
    // With the others at no more than half, the oldest row goes.
    let chat = Some(Origin::Chat);
    assert_eq!(kept(&[(0..3, v1), (3..15, chat)]), (5..15).collect::<Vec<_>>());
    assert_eq!(kept(&[(0..3, v1), (3..15, None)]), (5..15).collect::<Vec<_>>());

    // The others arrive over a table full of chats, and take half of it.
    assert_eq!(kept(&[(0..8, chat), (8..30, v1)]), [3, 4, 5, 6, 7, 25, 26, 27, 28, 29]);
    let mixed = [(0..4, chat), (4..10, v1), (10..13, chat), (13..16, v1)];
    assert_eq!(kept(&mixed), [2, 3, 8, 9, 10, 11, 12, 13, 14, 15]);
}

#[tokio::test]
async fn without_an_answer_the_last_call_decides() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let other = engine(Engine::Fails, "word").await;
    let mut asked = prepare(&e, Origin::Team, &url, "word", 1.0);
    // The critic, asked last, is a model that fails.
    paid_model(&e, "trace-critic", &other, 1.0);
    asked.body["participants"][1]["model_id"] = json!("trace-critic");
    let (st, body) = send(&e, &asked).await;
    assert_ne!(st, StatusCode::OK, "{body}");
    let rows = finished(&e, "team").await;
    let want = end("failed", Some("call_failed"));
    assert_eq!(one_turn(&rows, Origin::Team, ""), want, "{body} {rows:?}");
    assert_eq!(call_ends(&rows).last(), Some(&"failed"), "{rows:?}");
}

#[tokio::test]
async fn a_temporary_chat_records_nothing() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let body = json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": url,
        "messages": [ { "role": "user", "content": "hi" } ] });
    let (st, out) = call(&e.app, "POST", "/api/temp-chat/reply", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rows(&e).is_empty(), "{:?}", rows(&e));
}

#[tokio::test]
async fn switched_off_no_way_writes_a_row() {
    for way in WAYS {
        let e = env();
        store::set_enabled(&e.db, false).unwrap();
        let url = engine(Engine::Replies, "x").await;
        let asked = prepare(&e, way, &url, "word", 1.0);
        let (st, body) = send(&e, &asked).await;
        assert_eq!(st, StatusCode::OK, "{}: {body}", way.label());
        assert!(rows(&e).is_empty(), "{}: {:?}", way.label(), rows(&e));
    }
}

#[tokio::test]
async fn no_way_puts_content_into_the_table() {
    const WORD: &str = "zqxmarker";
    let e = env();
    let url = engine(Engine::Replies, WORD).await;
    for way in WAYS {
        let asked = prepare(&e, way, &url, WORD, 1.0);
        let (st, body) = send(&e, &asked).await;
        assert_eq!(st, StatusCode::OK, "{}: {body}", way.label());
    }
    let rows = finished(&e, "all").await;
    assert_eq!(rows.iter().filter(|r| r.kind == "turn").count(), WAYS.len(), "{rows:?}");
    let table = table_text(&e.db);
    assert!(!table.to_lowercase().contains(WORD), "{table}");
    assert!(!export::otlp(&rows).to_string().contains(WORD));
}

#[tokio::test]
async fn a_turn_inside_a_turn_is_one_turn() {
    let e = env();
    let inner = super::traced(Origin::Decision, &e.db, "", None, "local_only", |_| false, async {});
    super::traced(Origin::Team, &e.db, "", None, "local_only", |_| true, inner).await;
    let rows = finished(&e, "nested").await;
    assert_eq!(one_turn(&rows, Origin::Team, ""), end("ok", None), "{rows:?}");
    assert_eq!(rows.len(), 1, "{rows:?}");
}

#[tokio::test]
async fn the_list_and_the_export_carry_the_origin() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let asked = prepare(&e, Origin::V1, &url, "word", 1.0);
    assert_eq!(send(&e, &asked).await.0, StatusCode::OK);
    finished(&e, "v1").await;

    // Calls that belong to no chat are listed under an empty chat id.
    let (st, body) = call(&e.app, "GET", "/api/trace/turns?session_id=", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let list: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(list["turns"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(list["turns"][0][0]["origin"], "v1", "{body}");

    let (st, body) = call(&e.app, "GET", "/api/trace/export/preview?from=2000-01-01T00:00:00Z", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let preview: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(preview["chats"], 0, "{body}");
    assert!(preview["fields"].as_array().unwrap().contains(&json!("harness.origin")), "{body}");
    assert!(!preview["fields"].as_array().unwrap().contains(&json!("gen_ai.conversation.id")), "{body}");
    let doc = export::otlp(&rows(&e)).to_string();
    assert!(doc.contains("v1 turn") && doc.contains("\"harness.origin\""), "{doc}");
}

#[tokio::test]
async fn a_stored_word_outside_the_list_is_never_passed_on() {
    let e = env();
    let url = engine(Engine::Replies, "x").await;
    let asked = prepare(&e, Origin::V1, &url, "word", 1.0);
    assert_eq!(send(&e, &asked).await.0, StatusCode::OK);
    finished(&e, "v1").await;
    e.db.with_conn(|c| Ok(c.execute("UPDATE trace_spans SET origin = 'some free words'", [])?)).unwrap();
    let rows = rows(&e);
    assert!(rows.iter().all(|r| r.origin.as_deref() == Some("other")), "{rows:?}");
    assert!(!export::otlp(&rows).to_string().contains("free words"));
    for way in Origin::ALL {
        e.db.with_conn(|c| Ok(c.execute("UPDATE trace_spans SET origin = ?1", [way.label()])?)).unwrap();
        assert_eq!(self::rows(&e)[0].origin.as_deref(), Some(way.label()));
    }
}

#[test]
fn an_older_database_keeps_its_rows_and_gets_the_column() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    store::migrate(&c).unwrap();
    c.execute_batch(
        "DROP INDEX idx_trace_spans_other;
         ALTER TABLE trace_spans DROP COLUMN origin;
         INSERT INTO trace_spans (span_id, trace_id, session_id, run_id, kind, status, start_ns, harness_version)
         VALUES ('s', 't', 'chat', 'r', 'turn', 'ok', 1, '0');",
    )
    .unwrap();
    store::migrate(&c).unwrap();
    store::migrate(&c).unwrap();
    let kept: (String, Option<String>) =
        c.query_row("SELECT span_id, origin FROM trace_spans", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(kept, ("s".to_string(), None));
    let index = "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_trace_spans_other'";
    assert_eq!(c.query_row(index, [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}
