//! Messages typed while a reply is being written (#110).
//!
//! The gateway, not a browser tab, sends the next one, through the same
//! function as a typed message (`api::stream_message`), so every check a typed
//! message passes applies to a queued one.
//!
//! One task per chat (the "sender") exists only while this process was asked
//! to send. So after a restart nothing is sent until the owner presses
//! Continue. Every change to a chat's queue happens under that chat's lock.

pub mod store;

#[cfg(test)]
mod tests;

use crate::agents::sessions::{CancelOutcome, RunState};
use crate::api::{stream_message, AppState, SendMessageReq};
use crate::db::{Database, EventRecord};
use crate::principal::{ChainState, OwnerOnly, OwnerPrincipal, Principal};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use store::{Item, MODE_INTERRUPT, MODE_QUEUE, MODE_SEND_NOW, QUEUED, SENDING, UNSURE};

pub const MAX_ITEMS: usize = 20;
const MAX_NOTE: usize = 600;
const POLL: Duration = Duration::from_millis(100);

/// Appended to a saved partial reply, so both people and the model see it.
pub const CUT_OFF: &str = "[Stopped early: this reply was cut off here.]";
pub const STOPPED: &str = "You pressed Stop.";
pub const RESTARTED: &str = "TOOL restarted, so nothing waiting was sent by itself.";
pub const REPLY_FAILED: &str = "The last reply ended with an error.";
pub const NOT_SENT: &str = "A waiting message was not answered.";
pub const NOT_SURE: &str = "Not sure if this was sent.";
pub const SIGNED_OUT: &str = "The sign-in that asked for this is no longer valid.";
pub const BROKE: &str = "Something went wrong while sending, so the queue stopped.";
pub const NOT_SAVED: &str = "The stopped reply could not be saved.";
/// A queued message with this text makes the sender panic.
#[cfg(test)]
const PANIC_TEXT: &str = "panic-in-the-sender";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/chat-queue/{session_id}", get(list_handler).delete(clear_handler))
        .route("/chat-queue/{session_id}/items", post(add_handler))
        .route("/chat-queue/{session_id}/items/{id}", put(edit_handler).delete(remove_handler))
        .route("/chat-queue/{session_id}/items/{id}/now", post(now_handler))
        .route("/chat-queue/{session_id}/items/{id}/resend", post(resend_handler))
        .route("/chat-queue/{session_id}/order", post(order_handler))
        .route("/chat-queue/{session_id}/continue", post(continue_handler))
}

// ---- per chat: a lock and the sender ----

#[derive(Default)]
struct Slot {
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Token of the sender task, while one is wanted.
    sender: Option<u64>,
    /// Who last asked for something to be sent.
    principal: Option<Principal>,
    /// How often Stop was pressed.
    stops: u64,
    /// A send held itself back for a Stop that has not answered yet.
    held_back: bool,
}

type Key = (PathBuf, String);

fn slots() -> std::sync::MutexGuard<'static, HashMap<Key, Slot>> {
    static SLOTS: OnceLock<Mutex<HashMap<Key, Slot>>> = OnceLock::new();
    SLOTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn key(state: &AppState, session_id: &str) -> Key {
    (state.config.db_path.clone(), session_id.to_string())
}

pub(crate) async fn lock(state: &AppState, session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let gate = slots().entry(key(state, session_id)).or_default().gate.clone();
    gate.lock_owned().await
}

/// Noted by a send before it prepares a message, for `hold_back`.
pub(crate) fn stops(state: &AppState, session_id: &str) -> u64 {
    let mut all = slots();
    let slot = all.entry(key(state, session_id)).or_default();
    slot.held_back = false;
    slot.stops
}

/// Whether Stop was pressed since `seen`. The send then keeps the message and
/// sends nothing to the model, and Stop answers that it stopped something.
pub(crate) fn hold_back(state: &AppState, session_id: &str, seen: u64) -> bool {
    let mut all = slots();
    let slot = all.entry(key(state, session_id)).or_default();
    let stopped = slot.stops != seen;
    slot.held_back |= stopped;
    stopped
}

fn has_sender(state: &AppState, session_id: &str) -> bool {
    slots().get(&key(state, session_id)).is_some_and(|s| s.sender.is_some())
}

/// Start the sender if this chat has none. Call with the chat's lock held.
fn arm(state: &AppState, session_id: &str) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let token = {
        let mut all = slots();
        let slot = all.entry(key(state, session_id)).or_default();
        if slot.sender.is_some() {
            return;
        }
        let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        slot.sender = Some(token);
        token
    };
    // A run that already ended was seen by whoever is asking now.
    let seen = state
        .agents
        .runs
        .snapshot(session_id)
        .filter(|r| r.state != RunState::Working)
        .map(|r| r.epoch);
    tokio::spawn(sender(state.clone(), session_id.to_string(), token, seen));
}

/// What a restart left behind, settled before anything else is done with the
/// queue. Call with the chat's lock held.
fn settle(state: &AppState, session_id: &str) -> anyhow::Result<()> {
    if has_sender(state, session_id) {
        return Ok(());
    }
    let db = &state.db;
    for item in store::pending(db, session_id)?.iter().filter(|i| i.state == SENDING) {
        // The user event carries the item's id. No event means it never left.
        let events: Vec<EventRecord> =
            db.list_events_since(session_id, 0)?.into_iter().filter(|e| e.event_type == "message").collect();
        let Some(at) = events.iter().rposition(|e| e.payload["queue_item"] == item.id.as_str()) else {
            store::put_back(db, &item.id, QUEUED, None, None)?;
            continue;
        };
        let after = &events[at + 1..];
        // `event_id` still naming that line means this attempt neither wrote it
        // nor took it over: a later reply answers something else.
        let earlier = item.event_id.as_deref() == Some(events[at].id.as_str());
        if earlier && after.iter().any(|e| e.actor_kind == "assistant") {
            store::put_back(db, &item.id, QUEUED, None, Some(&events[at].id))?;
        } else if !earlier && after.first().is_some_and(|e| e.actor_kind == "assistant") {
            store::mark_sent(db, &item.id)?;
        } else {
            store::put_back(db, &item.id, UNSURE, Some(NOT_SURE), Some(&events[at].id))?;
            store::set_paused(db, session_id, Some(NOT_SURE))?;
        }
    }
    if !store::pending(db, session_id)?.is_empty() {
        // Nothing asked for before the restart goes by itself.
        store::calm(db, session_id)?;
        if store::paused(db, session_id)?.is_none() {
            store::set_paused(db, session_id, Some(RESTARTED))?;
        }
    }
    Ok(())
}

/// Pause, so that nothing waiting goes by itself, however it was asked for.
fn pause(db: &Database, session_id: &str, reason: &str) -> anyhow::Result<()> {
    store::calm(db, session_id)?;
    store::set_paused(db, session_id, Some(reason))
}

/// An empty queue has nothing to be paused.
fn tidy(db: &Database, session_id: &str) -> anyhow::Result<()> {
    if store::pending(db, session_id)?.is_empty() {
        store::set_paused(db, session_id, None)?;
    }
    Ok(())
}

// ---- sending ----

enum Step {
    Wait,
    Send(Box<(Item, Principal)>),
    Exit,
}

/// The message to send next: one the owner asked to send at once, else the
/// first in line unless the queue is paused. Nothing is skipped.
fn next(db: &Database, session_id: &str) -> anyhow::Result<Option<Item>> {
    let items = store::pending(db, session_id)?;
    if let Some(urgent) = items.iter().find(|i| i.state == QUEUED && i.mode != MODE_QUEUE) {
        return Ok(Some(urgent.clone()));
    }
    if store::paused(db, session_id)?.is_some() {
        return Ok(None);
    }
    match items.into_iter().next() {
        Some(first) if first.state == QUEUED => Ok(Some(first)),
        // A live sender has it. One that no sender has is for `settle`, which
        // every route runs first, so nothing is written here.
        Some(first) if first.state == SENDING => Ok(None),
        Some(_) => {
            store::set_paused(db, session_id, Some(NOT_SURE))?;
            Ok(None)
        }
        None => Ok(None),
    }
}

/// Whether the chat has a card waiting. `None` when that could not be read.
fn open_question(state: &AppState, session_id: &str) -> Option<bool> {
    state.inbox.snapshot(&state.db).ok().map(|s| s.needs_you.iter().any(|c| c.session_id == session_id))
}

fn waiting_for_owner(state: &AppState, session_id: &str) -> bool {
    // A read that failed counts as waiting, never as nothing waiting.
    open_question(state, session_id).unwrap_or(true)
}

/// Is the owner sign-in still good? The root token has no session to revoke.
fn signed_in(db: &Database, principal: &Principal) -> bool {
    match principal {
        Principal::Owner(OwnerPrincipal { session_id: None }) => true,
        Principal::Owner(OwnerPrincipal { session_id: Some(id) }) => {
            matches!(crate::principal::chain_state(db, std::slice::from_ref(id)), Ok(ChainState::Live))
        }
        _ => false,
    }
}

fn step(state: &AppState, session_id: &str, seen: &mut Option<String>) -> anyhow::Result<Step> {
    let db = &state.db;
    if next(db, session_id)?.is_none() {
        return Ok(Step::Exit);
    }
    if let Some(run) = state.agents.runs.snapshot(session_id) {
        if run.state == RunState::Working {
            return Ok(Step::Wait);
        }
        if seen.as_deref() != Some(run.epoch.as_str()) {
            *seen = Some(run.epoch);
            if run.state == RunState::Failed {
                pause(db, session_id, REPLY_FAILED)?;
            }
        }
    }
    let Some(item) = next(db, session_id)? else { return Ok(Step::Exit) };
    if waiting_for_owner(state, session_id) {
        return Ok(Step::Wait);
    }
    let principal = slots().get(&key(state, session_id)).and_then(|s| s.principal.clone());
    let Some(principal) = principal.filter(|p| signed_in(db, p)) else {
        pause(db, session_id, SIGNED_OUT)?;
        return Ok(Step::Exit);
    };
    if !store::claim(db, &item.id)? {
        return Ok(Step::Wait);
    }
    Ok(Step::Send(Box::new((item, principal))))
}

/// A sender that panics leaves its chat free for another, and paused.
struct Guard {
    state: AppState,
    session_id: String,
    token: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        if let Some(s) = slots().get_mut(&key(&self.state, &self.session_id)) {
            if s.sender == Some(self.token) {
                s.sender = None;
            }
        }
        // Storage may be what broke: a second panic here would abort.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pause(&self.state.db, &self.session_id, BROKE);
        }));
    }
}

async fn sender(state: AppState, session_id: String, token: u64, mut seen: Option<String>) {
    let _guard = Guard { state: state.clone(), session_id: session_id.clone(), token };
    loop {
        let gate = lock(&state, &session_id).await;
        if slots().get(&key(&state, &session_id)).and_then(|s| s.sender) != Some(token) {
            return;
        }
        match step(&state, &session_id, &mut seen) {
            Ok(Step::Wait) => {
                drop(gate);
                tokio::time::sleep(POLL).await;
            }
            Ok(Step::Send(claimed)) => {
                let (item, principal) = *claimed;
                // The lock is held until the run exists, so Stop and interrupt
                // can't slip in between the claim and the run.
                let sent = send(&state, &principal, &session_id, &item).await;
                drop(gate);
                if let Some(epoch) = sent {
                    watch(&state, &session_id, &item, &epoch).await;
                    seen = Some(epoch);
                }
            }
            // An unreadable queue sends nothing.
            Ok(Step::Exit) | Err(_) => {
                if let Some(s) = slots().get_mut(&key(&state, &session_id)) {
                    s.sender = None;
                }
                return;
            }
        }
    }
}

/// The strictest of what was stored with the message, what the chat says now
/// and the app-wide lock.
fn send_class(db: &Database, stored: &str, chat: &str) -> String {
    crate::privacy::effective(db, &[stored, chat])
}

fn event_of(db: &Database, session_id: &str, item_id: &str) -> Option<EventRecord> {
    let events = db.list_events_since(session_id, 0).ok()?;
    events.into_iter().rev().find(|e| e.payload["queue_item"] == item_id)
}

/// Hand one claimed message to the same function a typed message goes
/// through. Returns the run's epoch when a run started.
async fn send(state: &AppState, principal: &Principal, session_id: &str, item: &Item) -> Option<String> {
    let db = &state.db;
    #[cfg(test)]
    assert!(item.text != PANIC_TEXT, "test panic");
    let Ok(Some(session)) = db.get_session(session_id) else {
        refuse(db, session_id, item, "This chat no longer exists.");
        return None;
    };
    // A message that is already the last thing in the chat (refused earlier)
    // is answered where it stands instead of being written twice.
    let stored = item.event_id.as_deref().and_then(|id| {
        let last = db.list_events_since(session_id, 0).ok()?.pop()?;
        (last.id == id && last.payload["text"] == item.text.as_str()).then_some(last)
    });
    if stored.is_some() && store::reusing(db, &item.id).is_err() {
        refuse(db, session_id, item, "Could not update the message queue.");
        return None;
    }
    let req = SendMessageReq {
        text: item.text.clone(),
        provider: Some(item.provider.clone()),
        model_id: Some(item.model_id.clone()),
        endpoint: item.endpoint.clone(),
        // The send applies the lock itself; what is asked for stays as chosen.
        privacy_class: Some(crate::privacy::to_save(db, &[&item.privacy_class, &session.privacy_class])),
        explanation_level: Some(item.explanation_level.clone()),
        pinned: None,
        context_limit: None,
        queued: Some(Queued { item_id: item.id.clone(), stored }),
    };
    let response = stream_message(state.clone(), principal.clone(), session_id.to_string(), req).await;
    let status = response.status();
    if status.is_success() {
        // Dropping the body only stops watching; the run goes on.
        return state.agents.runs.snapshot(session_id).map(|r| r.epoch);
    }
    let body: Value = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if status == StatusCode::CONFLICT && body["status"] == "working" {
        // Someone else's reply got there first: wait for it.
        let _ = store::unclaim(db, &item.id, item.event_id.as_deref());
        return None;
    }
    let why = body["error"].as_str().unwrap_or("The gateway refused it.");
    refuse(db, session_id, item, why);
    None
}

/// Keep a message that got no reply, say why and pause.
fn refuse(db: &Database, session_id: &str, item: &Item, why: &str) {
    let why: String = why.chars().take(MAX_NOTE).collect();
    let event = event_of(db, session_id, &item.id).map(|e| e.id).or_else(|| item.event_id.clone());
    let _ = store::put_back(db, &item.id, QUEUED, Some(&why), event.as_deref());
    let _ = pause(db, session_id, NOT_SENT);
    audit(db, session_id, "not sent");
}

/// Wait for the run of a sent message and record how it ended.
async fn watch(state: &AppState, session_id: &str, item: &Item, epoch: &str) {
    let (failed, kept) = loop {
        match state.agents.runs.snapshot(session_id) {
            Some(r) if r.epoch == epoch && r.state == RunState::Working => tokio::time::sleep(POLL).await,
            Some(r) if r.epoch == epoch && r.state == RunState::Failed => {
                break (Some(r.error.unwrap_or_default()), r.kept_partial)
            }
            _ => break (None, false),
        }
    };
    let _gate = lock(state, session_id).await;
    match failed {
        Some(why) if !kept => refuse(&state.db, session_id, item, &why),
        // With part of the reply saved, the message counts as sent, so that
        // Continue does not send it again. The queue pauses, as after Stop.
        failed => {
            let _ = store::mark_sent(&state.db, &item.id);
            if failed.is_some() {
                let _ = pause(&state.db, session_id, REPLY_FAILED);
            }
            let _ = tidy(&state.db, session_id);
            audit(&state.db, session_id, "sent");
        }
    }
}

/// The queue item behind a message, when the sender is the caller.
#[derive(Debug, Clone)]
pub struct Queued {
    pub item_id: String,
    /// The message is already in the chat: don't write it again.
    pub stored: Option<EventRecord>,
}

/// Write a user message. A queued one carries its item id, so a restart can
/// tell whether it was written.
pub fn user_event(
    db: &Database,
    session_id: &str,
    text: &str,
    pinned: bool,
    queued: Option<&Queued>,
) -> anyhow::Result<EventRecord> {
    let mut payload = json!({ "text": text });
    if let Some(q) = queued {
        if let Some(e) = &q.stored {
            return Ok(e.clone());
        }
        payload["queue_item"] = json!(q.item_id);
    }
    db.append_event(session_id, "user", "owner", "message", payload, pinned)
}

// ---- stopping ----

/// Stop the reply and keep what was written, saved once. A reply that already
/// finished is left to be saved in full. The flag is false when what was
/// written could not be saved.
fn cancel_keeping_partial(state: &AppState, session_id: &str) -> (CancelOutcome, bool) {
    let db = &state.db;
    let (outcome, saved) = state.agents.runs.cancel_keeping(session_id, |partial, provider, model| {
        if partial.trim().is_empty() {
            return true;
        }
        let payload = json!({
            "text": format!("{partial}\n\n{CUT_OFF}"),
            "provider": provider,
            "model": model,
            "stopped_early": true,
        });
        let saved = db.append_event(session_id, "assistant", model, "message", payload, false).is_ok();
        if !saved {
            tracing::warn!(session_id, "could not save a stopped reply");
        }
        saved
    });
    if outcome == CancelOutcome::Cancelled {
        let _ = db.update_session_status(session_id, "cancelled");
    }
    (outcome, saved)
}

/// The Stop button: pause the queue, then stop the reply.
pub async fn stop(state: &AppState, session_id: &str) -> (CancelOutcome, bool) {
    // Noted before waiting: a send that holds the lock must see it.
    slots().entry(key(state, session_id)).or_default().stops += 1;
    let _gate = lock(state, session_id).await;
    let paused = settle(state, session_id).and_then(|()| {
        if store::pending(&state.db, session_id)?.is_empty() {
            return Ok(());
        }
        pause(&state.db, session_id, STOPPED)
    });
    if paused.is_err() {
        tracing::warn!(session_id, "could not pause the message queue");
        if let Some(s) = slots().get_mut(&key(state, session_id)) {
            s.sender = None;
        }
    }
    let (outcome, saved) = cancel_keeping_partial(state, session_id);
    let held = slots().get_mut(&key(state, session_id)).is_some_and(|s| std::mem::take(&mut s.held_back));
    match outcome {
        CancelOutcome::NotRunning if held => (CancelOutcome::Cancelled, saved),
        outcome => (outcome, saved),
    }
}

// ---- routes: owner only ----

type Reply = Result<Response, Response>;

fn fail(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn internal<E>(_: E) -> Response {
    // Database errors are not echoed: they could quote a value.
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read or write the message queue.")
}

/// Audit says what happened, never what was written.
fn audit(db: &Database, session_id: &str, action: &str) {
    let waiting = store::pending(db, session_id).map(|v| v.len()).unwrap_or(0);
    let what = format!("{action}; {waiting} waiting");
    let _ = db.record_audit(session_id, "owner", "chat_queue", &what, "none", None, None, "ok", "");
}

/// Lock the chat and settle what a restart left.
async fn open(state: &AppState, session_id: &str) -> Result<tokio::sync::OwnedMutexGuard<()>, Response> {
    if !matches!(state.db.get_session(session_id), Ok(Some(_))) {
        return Err(fail(StatusCode::NOT_FOUND, "Session not found"));
    }
    let gate = lock(state, session_id).await;
    settle(state, session_id).map_err(internal)?;
    Ok(gate)
}

fn view(state: &AppState, session_id: &str) -> Reply {
    view_after(state, session_id, true)
}

/// The queue. `saved` is false when a stopped reply could not be saved.
fn view_after(state: &AppState, session_id: &str, saved: bool) -> Reply {
    let db = &state.db;
    let chat = db.get_session(session_id).map_err(internal)?.map(|s| s.privacy_class).unwrap_or_default();
    let items: Vec<Value> = store::pending(db, session_id)
        .map_err(internal)?
        .into_iter()
        .map(|i| {
            let now = send_class(db, &i.privacy_class, &chat);
            let changed = (now != i.privacy_class).then(|| {
                let own = crate::privacy::chosen_for_words(db, Some(&chat), &i.privacy_class);
                // A switch that holds it is named, with where it is turned off.
                if now == crate::privacy::LOCAL_ONLY && crate::privacy::local_only_locked(db) {
                    let cause = crate::privacy::cause(db, crate::privacy::Of::Chat, &own, own == crate::privacy::LOCAL_ONLY);
                    return crate::privacy::sentence(cause, "only a model on this computer can answer this", "send it");
                }
                format!("Privacy is stricter than when you queued this: it will be sent as {}.", now.replace('_', " "))
            });
            let mut v = serde_json::to_value(&i).unwrap_or_default();
            v["changed"] = json!(changed);
            v
        })
        .collect();
    let run = state.agents.runs.snapshot(session_id);
    let question = open_question(state, session_id);
    Ok(Json(json!({
        "items": items,
        "paused": store::paused(db, session_id).map_err(internal)?,
        "running": run.is_some_and(|r| r.state == RunState::Working),
        "waiting_for_you": question.unwrap_or(true),
        "questions_unchecked": question.is_none(),
        "limit": MAX_ITEMS,
        "saved": saved,
    }))
    .into_response())
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>, Path(sid): Path<String>) -> Reply {
    let _gate = open(&state, &sid).await?;
    view(&state, &sid)
}

#[derive(Deserialize)]
struct AddReq {
    text: String,
    client_key: String,
    mode: Option<String>,
    provider: Option<String>,
    model_id: Option<String>,
    endpoint: Option<String>,
    privacy_class: Option<String>,
    explanation_level: Option<String>,
}

fn mode_of(mode: Option<&str>) -> Result<&'static str, Response> {
    match mode.unwrap_or(MODE_QUEUE) {
        MODE_QUEUE => Ok(MODE_QUEUE),
        MODE_INTERRUPT => Ok(MODE_INTERRUPT),
        MODE_SEND_NOW => Ok(MODE_SEND_NOW),
        _ => Err(fail(StatusCode::BAD_REQUEST, "Unknown way of sending.")),
    }
}

async fn add_handler(
    OwnerOnly(principal): OwnerOnly,
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<AddReq>,
) -> Reply {
    let mode = mode_of(req.mode.as_deref())?;
    let text = req.text.trim();
    if text.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "Type a message first."));
    }
    if req.client_key.is_empty() || req.client_key.len() > 100 {
        return Err(fail(StatusCode::BAD_REQUEST, "A client_key of 1 to 100 characters is needed."));
    }
    let _gate = open(&state, &sid).await?;
    let db = &state.db;
    // A repeated request adds nothing and stops nothing.
    if store::known_key(db, &sid, &req.client_key).map_err(internal)? {
        return view(&state, &sid);
    }
    let waiting = store::pending(db, &sid).map_err(internal)?.len();
    if waiting >= MAX_ITEMS {
        return Err(fail(StatusCode::CONFLICT, "20 messages are already waiting in this chat."));
    }
    let session = db.get_session(&sid).map_err(internal)?.ok_or_else(|| fail(StatusCode::NOT_FOUND, "Session not found"))?;
    let provider = req.provider.unwrap_or(session.provider.clone());
    let model_id = req.model_id.unwrap_or(session.model_id.clone());
    let asked = req.privacy_class.as_deref().unwrap_or(&session.privacy_class);
    let class = crate::privacy::to_save(db, &[asked, &session.privacy_class]);
    let level = req.explanation_level.unwrap_or(session.explanation_level.clone());
    store::insert(
        db,
        &store::New {
            session_id: &sid,
            client_key: &req.client_key,
            mode: MODE_QUEUE,
            text,
            provider: &provider,
            model_id: &model_id,
            endpoint: req.endpoint.as_deref(),
            privacy_class: &class,
            explanation_level: &level,
        },
    )
    .map_err(internal)?;
    audit(db, &sid, "added");
    let mut saved = true;
    if mode != MODE_QUEUE {
        let id = store::id_for_key(db, &sid, &req.client_key).map_err(internal)?.unwrap_or_default();
        saved = send_at_once(&state, &sid, &id, mode)?;
    } else if waiting == 0 {
        // Stop on an empty queue leaves no mark, and this message may have been
        // on its way when it was pressed.
        let ended = match state.agents.runs.snapshot(&sid).map(|r| r.state) {
            Some(RunState::Cancelled) => Some(STOPPED),
            Some(RunState::Failed) => Some(REPLY_FAILED),
            _ => None,
        };
        if let Some(why) = ended {
            pause(db, &sid, why).map_err(internal)?;
        }
    }
    start(&state, &principal, &sid)?;
    view_after(&state, &sid, saved)
}

/// Put a waiting message first and stop the reply, keeping what was written.
/// If the reply just finished, it is saved in full and the message follows.
fn send_at_once(state: &AppState, sid: &str, id: &str, mode: &str) -> Result<bool, Response> {
    if !store::move_first(&state.db, sid, id, mode).map_err(internal)? {
        return Err(fail(StatusCode::CONFLICT, "That message can't be sent now."));
    }
    let (_, saved) = cancel_keeping_partial(state, sid);
    if !saved {
        // The unsaved text is still on screen: don't start a reply over it.
        pause(&state.db, sid, NOT_SAVED).map_err(internal)?;
    }
    audit(&state.db, sid, mode);
    Ok(saved)
}

/// Remember who asked, and start the sender if there is something to send.
fn start(state: &AppState, principal: &Principal, sid: &str) -> Result<(), Response> {
    slots().entry(key(state, sid)).or_default().principal = Some(principal.clone());
    if next(&state.db, sid).map_err(internal)?.is_some() {
        arm(state, sid);
    }
    Ok(())
}

#[derive(Deserialize)]
struct EditReq {
    text: String,
}

const STARTED: &str = "That message already started, or is gone.";

async fn edit_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path((sid, id)): Path<(String, String)>,
    Json(req): Json<EditReq>,
) -> Reply {
    if req.text.trim().is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "Type a message first."));
    }
    let _gate = open(&state, &sid).await?;
    if !store::edit(&state.db, &sid, &id, req.text.trim()).map_err(internal)? {
        return Err(fail(StatusCode::CONFLICT, STARTED));
    }
    audit(&state.db, &sid, "edited");
    view(&state, &sid)
}

fn drop_items(state: &AppState, sid: &str, id: Option<&str>) -> Reply {
    let removed = store::remove(&state.db, sid, id).map_err(internal)?;
    if removed == 0 && id.is_some() {
        return Err(fail(StatusCode::CONFLICT, STARTED));
    }
    tidy(&state.db, sid).map_err(internal)?;
    audit(&state.db, sid, "removed");
    view(state, sid)
}

async fn remove_handler(_o: OwnerOnly, State(state): State<AppState>, Path((sid, id)): Path<(String, String)>) -> Reply {
    let _gate = open(&state, &sid).await?;
    drop_items(&state, &sid, Some(&id))
}

async fn clear_handler(_o: OwnerOnly, State(state): State<AppState>, Path(sid): Path<String>) -> Reply {
    let _gate = open(&state, &sid).await?;
    drop_items(&state, &sid, None)
}

#[derive(Deserialize)]
struct OrderReq {
    ids: Vec<String>,
}

async fn order_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<OrderReq>,
) -> Reply {
    let _gate = open(&state, &sid).await?;
    let mut have: Vec<String> = store::pending(&state.db, &sid).map_err(internal)?.into_iter().map(|i| i.id).collect();
    let mut want = req.ids.clone();
    have.sort();
    want.sort();
    if have != want {
        return Err(fail(StatusCode::CONFLICT, "The queue changed. Look at it and try again."));
    }
    store::reorder(&state.db, &sid, &req.ids).map_err(internal)?;
    audit(&state.db, &sid, "reordered");
    view(&state, &sid)
}

#[derive(Deserialize)]
struct NowReq {
    mode: String,
}

async fn now_handler(
    OwnerOnly(principal): OwnerOnly,
    State(state): State<AppState>,
    Path((sid, id)): Path<(String, String)>,
    Json(req): Json<NowReq>,
) -> Reply {
    let mode = mode_of(Some(&req.mode))?;
    if mode == MODE_QUEUE {
        return Err(fail(StatusCode::BAD_REQUEST, "Unknown way of sending."));
    }
    let _gate = open(&state, &sid).await?;
    let saved = send_at_once(&state, &sid, &id, mode)?;
    start(&state, &principal, &sid)?;
    view_after(&state, &sid, saved)
}

/// The owner's answer to "Not sure if this was sent": send it again. Only that
/// message goes; the rest waits for Continue.
async fn resend_handler(
    OwnerOnly(principal): OwnerOnly,
    State(state): State<AppState>,
    Path((sid, id)): Path<(String, String)>,
) -> Reply {
    let _gate = open(&state, &sid).await?;
    let db = &state.db;
    let items = store::pending(db, &sid).map_err(internal)?;
    let item = items
        .iter()
        .find(|i| i.id == id && i.state == UNSURE)
        .ok_or_else(|| fail(StatusCode::CONFLICT, STARTED))?;
    store::put_back(db, &id, QUEUED, None, item.event_id.as_deref()).map_err(internal)?;
    pause(db, &sid, RESTARTED).map_err(internal)?;
    store::move_first(db, &sid, &id, MODE_SEND_NOW).map_err(internal)?;
    audit(db, &sid, "send again");
    start(&state, &principal, &sid)?;
    view(&state, &sid)
}

async fn continue_handler(OwnerOnly(principal): OwnerOnly, State(state): State<AppState>, Path(sid): Path<String>) -> Reply {
    let _gate = open(&state, &sid).await?;
    let db = &state.db;
    let first = store::pending(db, &sid).map_err(internal)?.into_iter().next();
    if first.is_some_and(|i| i.state == UNSURE) {
        return Err(fail(StatusCode::CONFLICT, "Choose Send again or Remove for the message marked not sure."));
    }
    store::set_paused(db, &sid, None).map_err(internal)?;
    audit(db, &sid, "continued");
    start(&state, &principal, &sid)?;
    view(&state, &sid)
}
