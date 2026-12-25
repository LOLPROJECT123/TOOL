//! Each chat's choice between Automatic and a fixed model, with its effort
//! level. Stored in the settings table, the way the chat's pin is.

use super::choose::{Effort, Key};
use super::{fail, typed};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{rejection::JsonRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub(super) const UNREADABLE: &str = "The saved choice for this chat cannot be read. Set it again.";

fn setting_key(session_id: &str) -> String {
    format!("model_picker.auto.{}", session_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Auto,
    Fixed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub mode: Mode,
    pub effort: Effort,
    /// The last model Automatic chose or kept; a pinned answer is not recorded.
    /// Only resolve writes it.
    pub last_model: Option<Key>,
}

/// What a chat with nothing stored has: a fixed model, and the chat's own
/// efficiency word as the first effort value where it is a known one.
fn unset(efficiency_mode: &str) -> Saved {
    let effort = Effort::parse(&efficiency_mode.to_ascii_lowercase()).unwrap_or(Effort::Auto);
    Saved { mode: Mode::Fixed, effort, last_model: None }
}

fn read(c: &Connection, session_id: &str) -> anyhow::Result<Option<String>> {
    Ok(c.query_row("SELECT value_json FROM settings WHERE key = ?1", [setting_key(session_id)], |r| r.get(0)).optional()?)
}

fn write(c: &Connection, session_id: &str, saved: &Saved) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO settings (key, value_json, pinned, updated_at) VALUES (?1, ?2, 1, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![setting_key(session_id), serde_json::to_string(saved)?, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

/// The stored choice. A value that cannot be read is an error, never "none".
pub(super) fn saved_of(state: &AppState, session_id: &str) -> Result<Option<Saved>, &'static str> {
    let text = state.db.with_conn(|c| read(c, session_id)).map_err(|_| UNREADABLE)?;
    text.map(|t| serde_json::from_str(&t).map_err(|_| UNREADABLE)).transpose()
}

/// Record what Automatic answered with. Only the model is changed, in one
/// step, so a choice the owner saved in the meantime is not undone.
pub(super) fn keep_last(state: &AppState, session_id: &str, model: &Key) -> anyhow::Result<()> {
    state.db.with_conn(|c| {
        let Some(text) = read(c, session_id)? else { return Ok(()) };
        let mut saved: Saved = serde_json::from_str(&text)?;
        saved.last_model = Some(model.clone());
        write(c, session_id, &saved)
    })
}

fn chat_efficiency(state: &AppState, session_id: &str) -> Result<String, Response> {
    match state.db.get_session(session_id) {
        Ok(Some(s)) => Ok(s.efficiency_mode),
        Ok(None) => Err(fail(StatusCode::NOT_FOUND, "That chat was not found.")),
        Err(_) => Err(fail(StatusCode::INTERNAL_SERVER_ERROR, "The chat could not be read.")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChatQuery {
    session: String,
}

pub(super) async fn read_chat(_o: OwnerOnly, State(state): State<AppState>, Query(q): Query<ChatQuery>) -> Response {
    let efficiency = match chat_efficiency(&state, &q.session) {
        Ok(e) => e,
        Err(r) => return r,
    };
    match saved_of(&state, &q.session) {
        Ok(saved) => Json(saved.unwrap_or_else(|| unset(&efficiency))).into_response(),
        Err(why) => fail(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PutReq {
    session_id: String,
    mode: String,
    /// Absent: the effort stays as it is.
    effort: Option<String>,
}

const BAD_CHOICE: &str =
    "Send session_id, mode (auto or fixed) and, if it changes, effort (low, medium, high, max or auto). Nothing was saved.";

pub(super) async fn set_chat(_o: OwnerOnly, State(state): State<AppState>, body: Result<Json<PutReq>, JsonRejection>) -> Response {
    let req = match typed(body, BAD_CHOICE) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mode = match req.mode.as_str() {
        "auto" => Mode::Auto,
        "fixed" => Mode::Fixed,
        _ => return fail(StatusCode::BAD_REQUEST, BAD_CHOICE),
    };
    let effort = match req.effort.as_deref().map(Effort::parse) {
        Some(None) => return fail(StatusCode::BAD_REQUEST, BAD_CHOICE),
        parsed => parsed.flatten(),
    };
    let efficiency = match chat_efficiency(&state, &req.session_id) {
        Ok(e) => e,
        Err(r) => return r,
    };
    let stored = state.db.with_conn(|c| {
        // A value that cannot be read is replaced by the owner's new choice.
        let old = read(c, &req.session_id)?.and_then(|t| serde_json::from_str::<Saved>(&t).ok());
        let mut saved = old.unwrap_or_else(|| unset(&efficiency));
        saved.mode = mode;
        saved.effort = effort.unwrap_or(saved.effort);
        write(c, &req.session_id, &saved)?;
        Ok(saved)
    });
    match stored {
        Ok(saved) => Json(saved).into_response(),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "The choice could not be saved."),
    }
}
