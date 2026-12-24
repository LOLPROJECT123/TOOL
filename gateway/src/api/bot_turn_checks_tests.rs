//! A message the owner-only word list matches, on every way to a bot's turn.
//! Loopback only: the "model" is a local mock that must not be called; where
//! it must not, it answers at once with an error, so a miss fails quickly.
use super::bot_turn_tests::{bot, call, env, restarted, shown, Env};
use super::*;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

const SECRET: &str = "hunter2-ZQX";

fn secret_text() -> String {
    format!("my password is {SECRET}")
}

/// No turn started and the bot's state is as it was.
async fn untouched(e: &Env, id: &str) {
    let (_, agents) = call(&e.app, "GET", "/api/agents/lifecycle", None).await;
    assert_eq!(agents["agents"], json!([]));
    assert_eq!(e.state.superbot.get_bot(id).unwrap().unwrap().status, "idle");
}

/// Every file the gateway wrote, and every list it can show.
async fn nowhere_stored(e: &Env, answer: &Value) {
    for entry in std::fs::read_dir(&e.state.config.data_dir).unwrap() {
        let path = entry.unwrap().path();
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "{path:?}");
        }
    }
    let (_, agents) = call(&e.app, "GET", "/api/agents/lifecycle", None).await;
    assert!(!format!("{agents}{answer}").contains(SECRET));
}

fn logged(e: &Env, id: &str) -> String {
    serde_json::to_string(&e.state.superbot.list_messages(id).unwrap()).unwrap()
}

fn not_called(heard: &mut UnboundedReceiver<()>) {
    assert!(heard.try_recv().is_err(), "the model was called");
}

fn held(status: StatusCode, answer: &Value) {
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["held_back"], json!(true), "{answer}");
    assert_eq!(answer["notice"], json!(format!("{HELD_BACK} {HELD_BACK_NEXT}")));
}

#[tokio::test]
async fn an_owner_task_made_from_an_action_repeats_none_of_it() {
    let e = env();
    let (status, answer) = call(&e.app, "POST", "/api/actions/classify", Some(json!({ "action": secret_text() }))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(HELD_BACK.contains(" PIN,") && OWNER_STEP_REASON.contains(" PIN,"));
    assert_eq!(answer["owner_task"]["reason"], json!(OWNER_STEP_REASON));
    let (_, tasks) = call(&e.app, "GET", "/api/owner-tasks", None).await;
    assert!(tasks.to_string().contains(OWNER_STEP_REASON), "the task does not give the reason");
    assert!(!format!("{tasks}{}", answer["owner_task"]).contains(SECRET));
}

#[tokio::test]
async fn a_direct_message_is_held_back() {
    let e = env();
    let (id, mut heard) = bot(&e, "bot-check-direct", Some(400)).await;
    let (status, answer) =
        call(&e.app, "POST", &format!("/api/bots/{id}/messages"), Some(json!({ "content": secret_text() }))).await;
    held(status, &answer);
    not_called(&mut heard);
    assert_eq!(answer["blocked"], json!(true));
    assert_eq!(answer["reply"]["content"], json!(format!("I stopped before doing anything. {HELD_BACK}")));
    assert!(!logged(&e, &id).contains("Owner Task"));
    assert_eq!(shown(&e, &id).await.0, "blocked");
    nowhere_stored(&e, &answer).await;
}

#[tokio::test]
async fn a_delegated_task_is_held_back() {
    let e = env();
    let (from, _) = bot(&e, "bot-check-sender", None).await;
    let (to, mut heard) = bot(&e, "bot-check-delegated", Some(400)).await;
    let body = json!({ "target_bot_id": to, "task": secret_text() });
    let (status, answer) = call(&e.app, "POST", &format!("/api/bots/{from}/delegate"), Some(body)).await;
    held(status, &answer);
    not_called(&mut heard);
    assert!(logged(&e, &from).contains("held back") && logged(&e, &to).contains("held back"));
    untouched(&e, &to).await;
    assert_eq!(answer["blocked"], Value::Null);
    nowhere_stored(&e, &answer).await;
}

async fn channel(e: &Env, id: &str) -> String {
    let body = json!({ "name": "room", "topic": "t", "owner_bot_id": id, "member_bot_ids": [id] });
    let (_, made) = call(&e.app, "POST", "/api/channels", Some(body)).await;
    format!("/api/channels/{}/messages", made["id"].as_str().unwrap())
}

#[tokio::test]
async fn a_channel_mention_is_held_back() {
    let e = env();
    let (id, mut heard) = bot(&e, "bot-check-mention", Some(400)).await;
    let uri = channel(&e, &id).await;
    let body = json!({ "content": format!("@{id} {}", secret_text()) });
    let (status, answer) = call(&e.app, "POST", &uri, Some(body)).await;
    held(status, &answer);
    not_called(&mut heard);
    let (_, list) = call(&e.app, "GET", &uri, None).await;
    assert!(list.to_string().contains(HELD_BACK), "{list}");
    untouched(&e, &id).await;
    nowhere_stored(&e, &answer).await;
}

#[tokio::test]
async fn a_channel_message_that_starts_no_bot_is_stored_as_written() {
    let e = env();
    let (id, mut heard) = bot(&e, "bot-check-nomention", None).await;
    let uri = channel(&e, &id).await;
    let (status, posted) = call(&e.app, "POST", &uri, Some(json!({ "content": secret_text() }))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(posted["message"]["content"], json!(secret_text()));
    not_called(&mut heard);
}

#[tokio::test]
async fn an_ordinary_direct_message_still_gets_its_turn() {
    let e = env();
    let (id, _heard) = bot(&e, "bot-check-ordinary", None).await;
    let body = json!({ "content": "reset my sign-in page", "simulate_only": true });
    let (status, answer) = call(&e.app, "POST", &format!("/api/bots/{id}/messages"), Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["held_back"], Value::Null, "{answer}");
    assert!(logged(&e, &id).contains("reset my sign-in page"));
}

#[tokio::test]
async fn a_turn_that_was_not_checked_does_not_start() {
    let e = env();
    let (id, mut heard) = bot(&e, "bot-check-net", Some(400)).await;
    let made = e.state.superbot.get_bot(&id).unwrap().unwrap();
    let out = execute_bot_turn(&e.state, &made, &secret_text(), false).await;
    assert_eq!(out.unwrap_err().0, StatusCode::UNPROCESSABLE_ENTITY);
    not_called(&mut heard);
    assert!(e.state.durable.lifecycles.read().unwrap().is_empty());
}

#[tokio::test]
async fn a_wait_for_the_owner_outlasts_other_work() {
    let e = env();
    let (from, _) = bot(&e, "bot-check-wait-from", None).await;
    let (id, _heard) = bot(&e, "bot-check-wait", None).await;
    let direct = format!("/api/bots/{id}/messages");
    let waiting = ("blocked".to_string(), WAITING_FOR_OWNER.to_string(), "blocked".to_string());
    call(&e.app, "POST", &direct, Some(json!({ "content": secret_text() }))).await;
    assert_eq!(shown(&e, &id).await, waiting);

    let task = json!({ "target_bot_id": id, "task": "tidy up", "simulate_only": true });
    let (status, _) = call(&e.app, "POST", &format!("/api/bots/{from}/delegate"), Some(task)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown(&e, &id).await, waiting, "after a delegated task");

    let mention = json!({ "content": format!("@{id} hello"), "simulate_only": true });
    let (status, _) = call(&e.app, "POST", &channel(&e, &id).await, Some(mention)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(shown(&e, &id).await, waiting, "after a mention");

    let next = json!({ "content": "done, go on", "simulate_only": true });
    call(&e.app, "POST", &direct, Some(next)).await;
    assert_eq!(shown(&e, &id).await.0, "done");
}

#[tokio::test]
async fn a_wait_for_the_owner_outlasts_a_restart_during_other_work() {
    let e = env();
    let (from, _) = bot(&e, "bot-check-restart-from", None).await;
    let (id, mut heard) = bot(&e, "bot-check-restart", None).await;
    call(&e.app, "POST", &format!("/api/bots/{id}/messages"), Some(json!({ "content": secret_text() }))).await;
    let app = e.app.clone();
    let uri = format!("/api/bots/{from}/delegate");
    let task = json!({ "target_bot_id": id, "task": "tidy up" });
    let turn = tokio::spawn(async move { call(&app, "POST", &uri, Some(task)).await });
    tokio::time::timeout(std::time::Duration::from_secs(20), heard.recv()).await.expect("the task reaches the model");
    assert_eq!(shown(&e, &id).await.0, "working");

    let state = restarted(&e);
    settle_turns_cut_off_by_restart(&state);
    let listed = state.durable.lifecycles.read().unwrap().get(&id).map(|a| a.detail.clone());
    assert_eq!(listed.as_deref(), Some(WAITING_FOR_OWNER));
    assert_eq!(state.superbot.get_bot(&id).unwrap().unwrap().status, "blocked");
    turn.abort();
}
