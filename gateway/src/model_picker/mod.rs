//! One model picker (#117): what can be used, whether it fits, and an
//! automatic choice that explains itself.
//!
//! All routes are owner only. The picker only reads and records a
//! preference; chat requests still pass the privacy, spend and file-check
//! gates when the model is used.

mod balance_note;
pub mod choose;
mod experts;
#[cfg(test)]
mod experts_tests;
pub mod gather;
pub mod load;
pub mod remember;
pub mod resolve;
#[cfg(test)]
mod auto_tests;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{rejection::JsonRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use choose::{choose, privacy_allows, Choice, Group, Input, Key};
use gather::{Engines, Gathered};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

pub(crate) const ALLOW_PAID_KEY: &str = "model_picker.allow_paid";
/// The context size the fit sum is worked out for, at least.
const DEFAULT_CONTEXT: u64 = 8192;
const REPLY_RESERVE: u64 = 2048;
const PIN_UNREADABLE: &str = "The saved pin for this chat cannot be read.";

fn pin_key(session_id: &str) -> String {
    format!("model_picker.pin.{}", session_id)
}

pub fn routes() -> Router<AppState> {
    router(load::global().clone())
}

#[cfg(test)]
fn routes_with(engines: Engines) -> Router<AppState> {
    router(load::Loads::new(engines, load::LoadConfig::default()))
}

fn router(loads: load::Loads) -> Router<AppState> {
    let engines = loads.engines.clone();
    Router::new()
        .route("/model-picker", post(list))
        .route("/model-picker/use", post(use_model))
        .route("/model-picker/pin", get(read_pin).put(set_pin))
        .route("/model-picker/chat", get(remember::read_chat).put(remember::set_chat))
        .route("/model-picker/resolve", post(resolve::resolve))
        .route("/model-picker/allow-paid", put(set_allow_paid))
        .route("/model-picker/starting-model", get(starting_model))
        .route("/model-picker/loads", get(load::view))
        .route("/model-picker/load", post(load::load))
        .route("/model-picker/unload", post(load::unload))
        .route("/model-picker/cancel", post(load::cancel))
        .route("/model-picker/predictive", get(load::read_predictive).put(load::set_predictive))
        .layer(Extension(engines))
        .layer(Extension(loads))
}

fn fail(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

/// The request a route expects, or a fixed answer: the extractor's own words
/// can quote the body, so they are never passed on.
fn typed<T>(body: Result<Json<T>, JsonRejection>, why: &'static str) -> Result<T, Response> {
    match body {
        Ok(Json(req)) => Ok(req),
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => Err(fail(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large.")),
        Err(_) => Err(fail(StatusCode::BAD_REQUEST, why)),
    }
}

/// The chat's class and the caller's, the stricter one. With neither, Local Only.
fn privacy_for(state: &AppState, session_id: Option<&str>, requested: Option<&str>) -> Result<String, Response> {
    let mut classes: Vec<String> = requested.map(str::to_string).into_iter().collect();
    if let Some(id) = session_id {
        match state.db.get_session(id) {
            Ok(Some(s)) => classes.push(s.privacy_class),
            Ok(None) => return Err(fail(StatusCode::NOT_FOUND, "That chat was not found.")),
            Err(_) => return Err(fail(StatusCode::INTERNAL_SERVER_ERROR, "The chat could not be read.")),
        }
    }
    if classes.is_empty() {
        classes.push(crate::privacy::LOCAL_ONLY.into());
    }
    let refs: Vec<&str> = classes.iter().map(String::as_str).collect();
    Ok(crate::privacy::effective(&state.db, &refs))
}

/// The chat's pin. A saved value that cannot be read is an error, never "no
/// pin".
fn pin_of(state: &AppState, session_id: Option<&str>) -> Result<Option<Key>, &'static str> {
    let Some(id) = session_id else { return Ok(None) };
    let saved: Option<String> = state
        .db
        .with_conn(|c| {
            Ok(c.query_row("SELECT value_json FROM settings WHERE key = ?1", [pin_key(id)], |r| r.get(0)).optional()?)
        })
        .map_err(|_| PIN_UNREADABLE)?;
    match saved {
        None => Ok(None),
        Some(text) => serde_json::from_str::<Option<Key>>(&text).map_err(|_| PIN_UNREADABLE),
    }
}

/// Tokens of the chat so far that a request would carry.
fn history_tokens(state: &AppState, session_id: Option<&str>) -> Result<u64, Response> {
    let Some(id) = session_id else { return Ok(0) };
    let events = state
        .db
        .list_events_since(id, 0)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "The chat could not be read."))?;
    Ok(events
        .iter()
        .filter(|e| matches!(e.event_type.as_str(), "message" | "compaction_summary" | "tool_output"))
        .filter(|e| e.pinned || !e.compacted)
        .filter_map(|e| e.payload["text"].as_str())
        .map(|t| crate::providers::approx_tokens(t).max(0) as u64)
        .sum())
}

/// Why a pinned model that is not listed cannot be checked right now.
fn unchecked(got: &Gathered, pin: &Key) -> Option<String> {
    if !got.scanned {
        return Some(format!("The hardware scan has not finished, so the pinned model {} cannot be checked yet.", pin.model_id));
    }
    let engine = match pin.provider.as_str() {
        "ollama" => "Ollama",
        "lmstudio" => "LM Studio",
        // A file that is gone is gone, whatever the server does.
        "llamacpp" if !std::path::Path::new(&pin.model_id).is_absolute() => "llama.cpp",
        _ => return None,
    };
    got.silent
        .contains(&pin.provider.as_str())
        .then(|| format!("{} is not answering, so the pinned model {} cannot be checked.", engine, pin.model_id))
}

pub(crate) fn allow_paid(state: &AppState) -> bool {
    matches!(state.db.get_setting(ALLOW_PAID_KEY), Ok(Some((v, _))) if v == json!(true))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ListReq {
    session_id: Option<String>,
    privacy_class: Option<String>,
    /// Only used to tell what kind of task this is. Not stored.
    prompt: Option<String>,
    context_needed: Option<u64>,
    current: Option<Key>,
}

async fn list(
    owner: OwnerOnly,
    State(state): State<AppState>,
    Extension(engines): Extension<Engines>,
    Json(req): Json<ListReq>,
) -> Response {
    let privacy = match privacy_for(&state, req.session_id.as_deref(), req.privacy_class.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let (pin, pin_error) = match pin_of(&state, req.session_id.as_deref()) {
        Ok(p) => (p, None),
        Err(why) => (None, Some(why)),
    };
    let history = match history_tokens(&state, req.session_id.as_deref()) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let prompt = req.prompt.unwrap_or_default();
    let needed = req
        .context_needed
        .unwrap_or_else(|| (crate::providers::approx_tokens(&prompt).max(0) as u64).saturating_add(REPLY_RESERVE).saturating_add(history))
        .clamp(1, 10_000_000);
    let got = gather::gather_for(&state, &engines, needed.max(DEFAULT_CONTEXT), pin.as_ref()).await;
    let task = crate::router::classify_task(&prompt, None);
    let results: BTreeMap<(String, String), (u32, u32)> = crate::router::pareto::candidates(&state.db, "python_tests")
        .unwrap_or_default()
        .into_iter()
        .map(|c| ((c.provider, c.model_id), (c.passes, c.samples)))
        .collect();
    let paid_ok = allow_paid(&state);
    let mut choice = choose(&Input {
        entries: &got.entries,
        task: task.clone(),
        context_needed: needed,
        privacy_class: &privacy,
        allow_paid: paid_ok,
        results: &results,
        pin: pin.as_ref(),
        pin_unchecked: pin.as_ref().and_then(|p| unchecked(&got, p)),
        default: req.current.as_ref(),
    });
    if let Some(why) = pin_error {
        // Unknown is not "no pin": nothing is suggested in its place.
        choice = Choice {
            status: "pinned_unavailable",
            pick: None,
            reasons: vec![why.into(), "Remove the pin or choose another model.".into()],
            runners_up: vec![],
        };
    }
    let mut entries: Vec<serde_json::Value> = got
        .entries
        .iter()
        .map(|e| {
            let mut v = json!(e);
            v["allowed_by_privacy"] = json!(privacy_allows(&privacy, e));
            v["context_short"] = json!(choose::context_short(e, needed));
            v["make"] = json!(gather::make_of(e));
            v
        })
        .collect();
    balance_note::add(&owner, &state.db, &mut entries);
    Json(json!({
        "privacy_class": privacy,
        "task": task,
        "context_needed": needed,
        "entries": entries,
        "fleet_note": gather::NO_FLEET,
        "notes": got.notes,
        "pin": pin,
        "pin_error": pin_error,
        "allow_paid": paid_ok,
        "choice": choice,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct UseReq {
    session_id: Option<String>,
    privacy_class: Option<String>,
    provider: String,
    model_id: String,
    hosted: Option<bool>,
}

/// The listed entry, if it may be used now.
async fn usable(state: &AppState, engines: &Engines, req: &UseReq) -> Result<choose::Entry, Response> {
    let privacy = privacy_for(state, req.session_id.as_deref(), req.privacy_class.as_deref())?;
    let key = Key { provider: req.provider.clone(), model_id: req.model_id.clone(), hosted: req.hosted == Some(true) };
    let got = gather::gather_for(state, engines, DEFAULT_CONTEXT, Some(&key)).await;
    let why_missing = unchecked(&got, &key);
    let Some(e) = got.entries.into_iter().find(|e| key.is(e)) else {
        return Err(fail(StatusCode::NOT_FOUND, why_missing.unwrap_or_else(|| "That model is not available.".into())));
    };
    if let Some(check) = e.file_check.as_ref().filter(|c| c.blocked) {
        return Err(fail(StatusCode::CONFLICT, format!("This model cannot be chosen: {}", check.detail)));
    }
    if let Some(check) = e.file_check.as_ref().filter(|c| c.status == "unreadable") {
        return Err(fail(StatusCode::CONFLICT, check.detail.clone()));
    }
    if e.not_for_chat == Some(choose::NOT_SENT) {
        return Err(fail(StatusCode::CONFLICT, choose::NOT_SENT));
    }
    if !privacy_allows(&privacy, &e) {
        if e.device == choose::LOCATION_UNKNOWN {
            return Err(fail(StatusCode::CONFLICT, choose::NOT_SAID));
        }
        return Err(fail(StatusCode::CONFLICT, "The privacy level does not allow this model."));
    }
    if let Some(why) = e.not_for_chat {
        return Err(fail(StatusCode::CONFLICT, why));
    }
    if e.group == Group::Fleet {
        return Err(fail(StatusCode::CONFLICT, "Using another device is not available yet."));
    }
    // The same question the send path asks, so the two cannot disagree.
    if e.running && crate::providers::is_local_engine(&e.provider) {
        if let Some(base) = &e.endpoint {
            if let Err(why) = crate::providers::model_origin::check(&e.provider, base, &e.model_id).await {
                return Err(fail(StatusCode::CONFLICT, why.to_string()));
            }
        }
    }
    Ok(e)
}

/// Check a choice again at the moment it is taken.
async fn use_model(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Extension(engines): Extension<Engines>,
    Json(req): Json<UseReq>,
) -> Response {
    match usable(&state, &engines, &req).await {
        // A local engine with no address would reach whatever has the default port.
        Ok(e) if !e.running || (crate::providers::is_local_engine(&e.provider) && e.endpoint.is_none()) => {
            fail(StatusCode::CONFLICT, "That model is not running. Start it in your engine first.")
        }
        Ok(e) => Json(json!({ "provider": e.provider, "model_id": e.model_id, "hosted": e.hosted, "endpoint": e.endpoint, "name": e.name }))
            .into_response(),
        Err(r) => r,
    }
}

#[derive(Debug, Deserialize)]
struct PinQuery {
    session_id: String,
}

/// The chat's pin alone, without looking at any engine.
async fn read_pin(_o: OwnerOnly, State(state): State<AppState>, Query(q): Query<PinQuery>) -> Response {
    match pin_of(&state, Some(&q.session_id)) {
        Ok(pin) => Json(json!({ "pin": pin })).into_response(),
        Err(why) => fail(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

#[derive(Debug, Deserialize)]
struct PinReq {
    session_id: String,
    privacy_class: Option<String>,
    /// Absent: remove the pin.
    model: Option<Key>,
}

async fn set_pin(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Extension(engines): Extension<Engines>,
    Json(req): Json<PinReq>,
) -> Response {
    if !matches!(state.db.get_session(&req.session_id), Ok(Some(_))) {
        return fail(StatusCode::NOT_FOUND, "That chat was not found.");
    }
    if let Some(model) = &req.model {
        let check = UseReq {
            session_id: Some(req.session_id.clone()),
            privacy_class: req.privacy_class.clone(),
            provider: model.provider.clone(),
            model_id: model.model_id.clone(),
            hosted: Some(model.hosted),
        };
        if let Err(r) = usable(&state, &engines, &check).await {
            return r;
        }
    }
    match state.db.set_setting(&pin_key(&req.session_id), &json!(req.model), true) {
        Ok(()) => Json(json!({ "pin": req.model })).into_response(),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "The pin could not be saved."),
    }
}

/// The model a new chat starts with. Reads only.
async fn starting_model(_o: OwnerOnly, State(state): State<AppState>, Extension(engines): Extension<Engines>) -> Response {
    let Some(report) = state.discovery.read().unwrap().clone() else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "The hardware scan has not finished.");
    };
    match gather::starting_model(&report, &engines).await {
        Ok(starting) => Json(starting).into_response(),
        Err(why) => fail(StatusCode::SERVICE_UNAVAILABLE, why),
    }
}

#[derive(Debug, Deserialize)]
struct AllowPaidReq {
    allow: bool,
}

async fn set_allow_paid(_o: OwnerOnly, State(state): State<AppState>, Json(req): Json<AllowPaidReq>) -> Response {
    match state.db.set_setting(ALLOW_PAID_KEY, &json!(req.allow), true) {
        Ok(()) => Json(json!({ "allow_paid": req.allow })).into_response(),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "The setting could not be saved."),
    }
}
