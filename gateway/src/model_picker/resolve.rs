//! "Which model for this message in this chat?" for chats set to Automatic.
//! It only reads and answers: nothing is sent to a model, started or loaded.
//! The page then sends as usual, so every send check still applies. The
//! message text is looked at in memory only, never stored or logged.

use super::choose::{choose_for, privacy_allows, Choice, Effort, Input, Key};
use super::gather::{self, Engines};
use super::remember::{self, Mode};
use super::{allow_paid, fail, history_tokens, pin_of, privacy_for, typed, unchecked, DEFAULT_CONTEXT, REPLY_RESERVE};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use crate::router::TaskType;
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

pub(super) const NOT_AUTOMATIC: &str = "This chat is not set to Automatic. It uses the model you chose.";
pub(super) const NONE_PRIVATE: &str = "No model that the privacy level allows is available now. Choose one yourself.";
pub(super) const NONE_CHOSEN: &str = "No model could be chosen automatically. Choose one yourself.";
const NOT_SCANNED: &str = "The hardware scan has not finished, so no model can be chosen yet.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResolveReq {
    session_id: String,
    privacy_class: String,
    prompt: String,
    /// Only asking why: the answer is the same, and it is not kept as the
    /// chat's last model, so it has no effect on later messages.
    #[serde(default)]
    explain: bool,
}

pub(super) async fn resolve(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Extension(engines): Extension<Engines>,
    body: Result<Json<ResolveReq>, JsonRejection>,
) -> Response {
    let req = match typed(body, "Send session_id, privacy_class, prompt and, only to ask why, explain, and nothing else.") {
        Ok(r) => r,
        Err(r) => return r,
    };
    let id = req.session_id.as_str();
    let session = match state.db.get_session(id) {
        Ok(Some(s)) => s,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "That chat was not found."),
        Err(_) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "The chat could not be read."),
    };
    // The stricter of the chat's class and the request's.
    let privacy = match privacy_for(&state, Some(id), Some(&req.privacy_class)) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let saved = match remember::saved_of(&state, id) {
        Ok(Some(s)) if s.mode == Mode::Auto => s,
        Ok(_) => return fail(StatusCode::CONFLICT, NOT_AUTOMATIC),
        Err(why) => return fail(StatusCode::CONFLICT, why),
    };
    let pin = match pin_of(&state, Some(id)) {
        Ok(p) => p,
        Err(why) => return fail(StatusCode::CONFLICT, format!("{why} Remove the pin or choose another model.")),
    };
    let history = match history_tokens(&state, Some(id)) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let needed = (crate::providers::approx_tokens(&req.prompt).max(0) as u64)
        .saturating_add(REPLY_RESERVE)
        .saturating_add(history)
        .clamp(1, 10_000_000);
    let got = gather::gather_for(&state, &engines, needed.max(DEFAULT_CONTEXT), pin.as_ref()).await;
    let task = crate::router::classify_task(&req.prompt, None);
    let effort = saved.effort.for_task(&task);
    let results: BTreeMap<(String, String), (u32, u32)> = crate::router::pareto::candidates(&state.db, "python_tests")
        .unwrap_or_default()
        .into_iter()
        .map(|c| ((c.provider, c.model_id), (c.passes, c.samples)))
        .collect();
    let current = Key { provider: session.provider.clone(), model_id: session.model_id.clone(), hosted: false };
    let choice: Choice = choose_for(
        &Input {
            entries: &got.entries,
            task: task.clone(),
            context_needed: needed,
            privacy_class: &privacy,
            allow_paid: allow_paid(&state),
            results: &results,
            pin: pin.as_ref(),
            pin_unchecked: pin.as_ref().and_then(|p| unchecked(&got, p)),
            default: Some(&current),
        },
        effort,
        saved.last_model.as_ref(),
    );
    let found = choice.pick.as_ref().and_then(|pick| got.entries.iter().find(|e| pick.is(e)).map(|e| (pick, e)));
    let Some((pick, e)) = found else {
        let chat_model = |e: &super::choose::Entry| privacy_allows(&privacy, e) && e.not_for_chat.is_none();
        let why = if choice.status == "pinned_unavailable" {
            choice.reasons.join(" ")
        } else if !got.scanned {
            NOT_SCANNED.into()
        } else if privacy != crate::privacy::API_OK && !got.entries.iter().any(chat_model) {
            NONE_PRIVATE.into()
        } else {
            NONE_CHOSEN.into()
        };
        return fail(StatusCode::CONFLICT, why);
    };
    // A pinned answer is the pin's choice, not Automatic's.
    if !req.explain && choice.status != "pinned" && remember::keep_last(&state, id, pick).is_err() {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "The choice could not be saved.");
    }
    let mut reasons = choice.reasons.clone();
    if choice.status == "chosen" && effort != saved.effort && task == TaskType::HighStakes {
        reasons.push("This looks like a high-stakes task, so effort counts as at least high.".into());
    }
    answer(e, reasons, &choice, effort, &privacy)
}

/// The model is named as the picker's other answers name it.
fn answer(e: &super::choose::Entry, reasons: Vec<String>, choice: &Choice, effort: Effort, privacy: &str) -> Response {
    Json(json!({
        "provider": e.provider,
        "model_id": e.model_id,
        "hosted": e.hosted,
        "endpoint": e.endpoint,
        "name": e.name,
        "status": choice.status,
        "reasons": reasons,
        "runners_up": choice.runners_up,
        "effort": effort,
        "privacy_class": privacy,
    }))
    .into_response()
}
