//! A hand-off that goes on in a task of its own (#33): it is accepted at once,
//! both bots' chats get what came of it, and the owner can stop it by its id
//! (`POST /api/stops/{id}`). The turn itself is `execute_bot_turn`, so the
//! privacy level, the spend gate and the bot's monthly limit are the same.

use super::*;
use crate::superbot::BotProfile;
use std::path::PathBuf;

/// Hand-offs running at once.
const MAX_RUNNING: usize = 4;

const STOPPED: &str = "The request may already have been sent to the model; what was used stays counted.";
const NOT_KNOWN: &str = "Whether anything was sent is not known.";

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct Handoff {
    id: String,
    from_bot_id: String,
    from_name: String,
    to_bot_id: String,
    to_name: String,
    /// The database it belongs to.
    #[serde(skip)]
    data: PathBuf,
}

static RUNNING: std::sync::LazyLock<std::sync::Mutex<Vec<Handoff>>> = std::sync::LazyLock::new(Default::default);

/// Where both are taken, `bot_turns` comes first.
fn running() -> std::sync::MutexGuard<'static, Vec<Handoff>> {
    RUNNING.lock().unwrap_or_else(|held| held.into_inner())
}

/// The running hand-offs from or to this bot.
pub(super) fn running_for(state: &AppState, bot_id: &str) -> Vec<Handoff> {
    let mine = |h: &&Handoff| h.data == state.config.db_path && (h.from_bot_id == bot_id || h.to_bot_id == bot_id);
    running().iter().filter(mine).cloned().collect()
}

/// What the bot's turn mark says. While a hand-off to it runs it names who
/// handed off, so that the next start can tell both chats.
pub(super) fn mark(state: &AppState, bot_id: &str, turn_running: bool) -> serde_json::Value {
    let running = running();
    match running.iter().find(|h| h.data == state.config.db_path && h.to_bot_id == bot_id) {
        Some(h) => serde_json::json!({ "handoff_from": h.from_bot_id }),
        None => serde_json::Value::Bool(turn_running),
    }
}

/// The same line, in each one's words, in both chats.
fn tell(state: &AppState, h: &Handoff, from_says: &str, to_says: &str) {
    let log = &state.superbot;
    let _ = log.append_message(&h.from_bot_id, "handoff", &h.from_name, from_says, Some(&h.to_bot_id), None, None);
    let _ = log.append_message(&h.to_bot_id, "handoff", &h.from_name, to_says, None, None, None);
}

fn did_not_finish(state: &AppState, h: &Handoff, why: &str) {
    tell(
        state,
        h,
        &format!("The hand-off to **{}** did not finish{why}", h.to_name),
        &format!("The task from **{}** did not finish{why}", h.from_name),
    );
}

/// At start: a hand-off this gateway was running ended with it.
pub(super) fn cut_off_by_restart(state: &AppState, from_id: &str, to: &BotProfile) {
    let from_name = state.superbot.get_bot(from_id).ok().flatten().map_or_else(|| from_id.to_string(), |b| b.name);
    let h = Handoff {
        id: String::new(),
        from_bot_id: from_id.to_string(),
        from_name,
        to_bot_id: to.id.clone(),
        to_name: to.name.clone(),
        data: state.config.db_path.clone(),
    };
    did_not_finish(state, &h, &format!(": TOOL was restarted while it was running. {NOT_KNOWN}"));
}

/// The one turn a bot takes from hand-offs, and one of the places. Dropped
/// without an outcome (the turn crashed), it says so in both chats.
struct Place {
    state: AppState,
    handoff: Handoff,
    told: bool,
}

impl Drop for Place {
    fn drop(&mut self) {
        if !self.told {
            did_not_finish(&self.state, &self.handoff, &format!(". {NOT_KNOWN}"));
        }
        running().retain(|h| h.id != self.handoff.id);
        let turns = bot_turns();
        let to = &self.handoff.to_bot_id;
        set_turn_mark(&self.state, to, turns.contains_key(to));
    }
}

/// Looks and takes the place in one step.
fn claim(state: &AppState, from: &BotProfile, to: &BotProfile) -> Result<Place, (StatusCode, String)> {
    let turns = bot_turns();
    let mut running = running();
    let here = |h: &&Handoff| h.data == state.config.db_path;
    if turns.contains_key(&to.id) || running.iter().filter(here).any(|h| h.to_bot_id == to.id) {
        let said = format!("{} is busy with another task. Nothing was started.", to.name);
        return Err((StatusCode::CONFLICT, said));
    }
    if running.iter().filter(here).count() >= MAX_RUNNING {
        let said = format!("{MAX_RUNNING} hand-offs are already running. Wait for one to end or stop it. Nothing was started.");
        return Err((StatusCode::TOO_MANY_REQUESTS, said));
    }
    let handoff = Handoff {
        // 32 hex characters: the form `/api/stops/{id}` takes.
        id: Uuid::new_v4().simple().to_string(),
        from_bot_id: from.id.clone(),
        from_name: from.name.clone(),
        to_bot_id: to.id.clone(),
        to_name: to.name.clone(),
        data: state.config.db_path.clone(),
    };
    running.push(handoff.clone());
    Ok(Place { state: state.clone(), handoff, told: false })
}

/// Accepts the hand-off and starts its turn. `handed_off` writes the two lines
/// that say what was handed over.
pub(super) fn start(
    state: AppState,
    owner: &crate::principal::Principal,
    from: BotProfile,
    to: BotProfile,
    task: String,
    simulate_only: bool,
    handed_off: impl FnOnce(),
) -> axum::response::Response {
    let mut place = match claim(&state, &from, &to) {
        Ok(place) => place,
        Err((status, error)) => {
            return (status, Json(serde_json::json!({ "error": error, "sent": false }))).into_response();
        }
    };
    let id = place.handoff.id.clone();
    let Some(tracked) = crate::stops::track(owner, &id) else {
        place.told = true;
        let error = "TOOL could not start the hand-off. Nothing was started.";
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": error, "sent": false }))).into_response();
    };
    // Marked before the answer, so that a restart from here on is told.
    set_turn_mark(&state, &to.id, true);
    handed_off();
    let accepted = serde_json::json!({ "id": id, "from": from.name, "to": to.name });
    tokio::spawn(run(place, tracked, from, to, task, simulate_only));
    (StatusCode::ACCEPTED, Json(accepted)).into_response()
}

/// What is known about whether a failed turn's task left this computer.
fn sent_note(status: StatusCode, reason: &str) -> &'static str {
    if reason.to_lowercase().contains("nothing was sent") {
        ""
    } else if matches!(status, StatusCode::PAYMENT_REQUIRED | StatusCode::SERVICE_UNAVAILABLE) {
        // Only the spend gate answers these in a turn, before anything is sent.
        "Nothing was sent."
    } else {
        NOT_KNOWN
    }
}

async fn run(
    mut place: Place,
    tracked: crate::stops::Tracked,
    from: BotProfile,
    to: BotProfile,
    task: String,
    simulate_only: bool,
) {
    let state = place.state.clone();
    let outcome = {
        // The owner can stop it, so a local answer may take longer.
        let turn = crate::providers::net::with_stop(execute_bot_turn(&state, &to, &task, simulate_only));
        tokio::pin!(turn);
        tokio::select! {
            // A reply that is ready wins over a stop that came with it.
            biased;
            out = &mut turn => Some(out),
            _ = tracked.stopped() => None,
        }
        // The turn's future is dropped here: its reservation and state settle.
    };
    let stopped = outcome.is_none();
    match outcome {
        Some(Ok((reply, model, cost, cut_off))) => {
            let note = if cut_off { "\n\n(The reply was cut off: it reached the length limit.)" } else { "" };
            report_hand_off(&state, &from, &to, &reply, &model, cost, note);
        }
        Some(Err((status, reason))) => {
            let why = format!(": {reason} {}", sent_note(status, &reason));
            did_not_finish(&state, &place.handoff, why.trim_end());
        }
        None => tell(
            &state,
            &place.handoff,
            &format!("The hand-off to **{}** was stopped. {STOPPED}", to.name),
            &format!("The task from **{}** was stopped. {STOPPED}", from.name),
        ),
    }
    place.told = true;
    // The place first, then the stop: "stopped" is said when both chats say it.
    drop(place);
    if !stopped {
        tracked.finished();
    }
}

#[cfg(test)]
mod tests {
    use super::super::bot_turn_tests::{bot, call, env, restarted, shown, Env};
    use super::*;
    use serde_json::{json, Value};
    use std::time::Duration;

    async fn hand_off(e: &Env, from: &str, to: &str, task: &str) -> (StatusCode, Value) {
        let body = json!({ "target_bot_id": to, "task": task, "background": true });
        call(&e.app, "POST", &format!("/api/bots/{from}/delegate"), Some(body)).await
    }

    fn chat(e: &Env, id: &str) -> String {
        let lines = e.state.superbot.list_messages(id).unwrap();
        lines.into_iter().map(|m| m.content).collect::<Vec<_>>().join("\n")
    }

    async fn heard_by(hear: &mut tokio::sync::mpsc::UnboundedReceiver<()>) {
        tokio::time::timeout(Duration::from_secs(20), hear.recv()).await.expect("the task reaches the model");
    }

    /// Waits until no hand-off of this bot runs.
    async fn ended(e: &Env, id: &str) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !running_for(&e.state, id).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the hand-off ends");
    }

    async fn listed(e: &Env, id: &str) -> Value {
        call(&e.app, "GET", &format!("/api/bots/{id}/messages"), None).await.1["handoffs"].clone()
    }

    fn mark_of(e: &Env, id: &str) -> Value {
        e.state.db.get_setting(&turn_key(id)).unwrap().unwrap().0
    }

    #[tokio::test]
    async fn a_hand_off_is_accepted_at_once_and_can_be_stopped() {
        let e = env();
        let (from, _) = bot(&e, "handoff-stop-from", None).await;
        let (to, mut heard) = bot(&e, "handoff-stop-to", None).await;
        let (status, accepted) = hand_off(&e, &from, &to, "sum up").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        let id = accepted["id"].as_str().unwrap().to_string();
        heard_by(&mut heard).await;
        assert!(chat(&e, &from).contains("Handed off to"));
        assert!(chat(&e, &to).contains("Delegated from"));
        assert_eq!(listed(&e, &from).await[0]["id"], json!(id));
        assert_eq!(listed(&e, &to).await[0]["id"], json!(id));

        // The conversation with the first bot goes on.
        let body = json!({ "content": "meanwhile", "simulate_only": true });
        let (status, _) = call(&e.app, "POST", &format!("/api/bots/{from}/messages"), Some(body)).await;
        assert_eq!(status, StatusCode::OK);

        let (status, said) = call(&e.app, "POST", &format!("/api/stops/{id}"), None).await;
        assert_eq!((status, &said["state"]), (StatusCode::OK, &json!("stopped")));
        assert!(chat(&e, &from).contains("was stopped. The request may already have been sent"));
        assert!(chat(&e, &to).contains("was stopped. The request may already have been sent"));
        assert!(!chat(&e, &from).contains("finished"));
        assert_eq!(listed(&e, &from).await, json!([]));
        assert_eq!(shown(&e, &to).await.2, "idle");
        assert_eq!(mark_of(&e, &to), json!(false));
    }

    #[tokio::test]
    async fn a_finished_hand_off_is_in_both_chats() {
        let e = env();
        let (from, _) = bot(&e, "handoff-done-from", None).await;
        let (to, _heard) = bot(&e, "handoff-done-to", Some(200)).await;
        assert_eq!(hand_off(&e, &from, &to, "sum up").await.0, StatusCode::ACCEPTED);
        ended(&e, &to).await;
        assert!(chat(&e, &to).contains("Part"));
        let back = chat(&e, &from);
        assert!(back.contains("finished and reported back:\n\nPart") && back.contains("was cut off"), "{back}");
        assert_eq!(mark_of(&e, &to), json!(false));
    }

    #[tokio::test]
    async fn a_failed_hand_off_says_so_in_both_chats() {
        let e = env();
        let (from, _) = bot(&e, "handoff-fail-from", None).await;
        let (to, _heard) = bot(&e, "handoff-fail-to", Some(400)).await;
        assert_eq!(hand_off(&e, &from, &to, "sum up").await.0, StatusCode::ACCEPTED);
        ended(&e, &to).await;
        for id in [&from, &to] {
            let said = chat(&e, id);
            assert!(said.contains("did not finish: ") && said.contains(NOT_KNOWN), "{said}");
            assert!(!said.contains("finished and reported back"), "{said}");
        }
    }

    /// On this computer a call without a Stop has 800 ms in the short limits,
    /// and one with a Stop 1400. The limits are this thread's, which is the
    /// one this test's runtime runs the hand-off on.
    #[tokio::test]
    async fn a_hand_off_waits_as_long_as_a_call_that_can_be_stopped() {
        use crate::providers::net::{SHORT_WAITS, TEST_WAITS};
        TEST_WAITS.set(Some(SHORT_WAITS));
        let e = env();
        let (from, _) = bot(&e, "handoff-wait-from", None).await;
        let (to, _heard) = bot(&e, "handoff-wait-to", None).await;
        assert_eq!(hand_off(&e, &from, &to, "sum up").await.0, StatusCode::ACCEPTED);
        ended(&e, &to).await;
        let said = chat(&e, &from);
        assert!(said.contains("did not answer within 1400 milliseconds"), "{said}");
    }

    #[test]
    fn nothing_sent_is_said_only_when_it_is_known() {
        assert_eq!(sent_note(StatusCode::PAYMENT_REQUIRED, "Over the limit."), "Nothing was sent.");
        assert_eq!(sent_note(StatusCode::SERVICE_UNAVAILABLE, "No price."), "Nothing was sent.");
        assert_eq!(sent_note(StatusCode::INTERNAL_SERVER_ERROR, "Local Only is on, so nothing was sent."), "");
        assert_eq!(sent_note(StatusCode::INTERNAL_SERVER_ERROR, "connection reset"), NOT_KNOWN);
        assert_eq!(sent_note(StatusCode::UNPROCESSABLE_ENTITY, "It was declined."), NOT_KNOWN);
    }

    #[tokio::test]
    async fn a_second_hand_off_to_a_busy_bot_is_refused_by_name() {
        let e = env();
        let (from, _) = bot(&e, "handoff-busy-from", None).await;
        let (to, mut heard) = bot(&e, "handoff-busy-to", None).await;
        assert_eq!(hand_off(&e, &from, &to, "one").await.0, StatusCode::ACCEPTED);
        heard_by(&mut heard).await;
        let before = (chat(&e, &from), chat(&e, &to));
        let (status, refused) = hand_off(&e, &from, &to, "two").await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"], json!("Helper is busy with another task. Nothing was started."));
        assert_eq!((chat(&e, &from), chat(&e, &to)), before);
        // A turn that is no hand-off makes a bot busy too.
        let _held = BotTurn::start(&e.state, &from, "Helper");
        assert_eq!(hand_off(&e, &to, &from, "three").await.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn at_most_four_hand_offs_run_at_once() {
        let e = env();
        let (from, _) = bot(&e, "handoff-four-from", None).await;
        let mut targets = Vec::new();
        for n in 0..=MAX_RUNNING {
            targets.push(bot(&e, &format!("handoff-four-{n}"), None).await.0);
        }
        for to in &targets[..MAX_RUNNING] {
            assert_eq!(hand_off(&e, &from, to, "go").await.0, StatusCode::ACCEPTED);
        }
        let (status, refused) = hand_off(&e, &from, &targets[MAX_RUNNING], "go").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refused}");
        assert!(!chat(&e, &targets[MAX_RUNNING]).contains("Delegated from"));
    }

    #[tokio::test]
    async fn a_hand_off_cut_off_by_a_restart_is_told_in_both_chats() {
        let e = env();
        let (from, _) = bot(&e, "handoff-restart-from", None).await;
        let (to, mut heard) = bot(&e, "handoff-restart-to", None).await;
        assert_eq!(hand_off(&e, &from, &to, "sum up").await.0, StatusCode::ACCEPTED);
        // Marked before the turn itself has run.
        assert_eq!(mark_of(&e, &to), json!({ "handoff_from": from }));
        heard_by(&mut heard).await;
        assert_eq!(mark_of(&e, &to), json!({ "handoff_from": from }));

        let state = restarted(&e);
        settle_turns_cut_off_by_restart(&state);
        for id in [&from, &to] {
            let said = chat(&e, id);
            assert!(said.contains("did not finish: TOOL was restarted while it was running."), "{said}");
        }
        assert_eq!(state.superbot.get_bot(&to).unwrap().unwrap().status, "idle");
    }
}
