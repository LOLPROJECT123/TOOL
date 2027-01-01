//! Settings and outlook of automatic compaction. Owner only.
//!
//! - `GET|PUT /api/autocompact` — the setting for every chat.
//! - `GET|PUT /api/sessions/{id}/autocompact` — one chat's setting, and what
//!   the next message would do. `GET` takes what a message can name and the
//!   window depends on: `provider`, `model_id`, `endpoint`, `context_limit`.

use super::{store, Target};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::json;

const MAX_LIMIT: i64 = 10_000_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/autocompact", get(get_global).put(put_global))
        .route("/sessions/{id}/autocompact", get(get_chat).put(put_chat))
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "auto-compaction: could not read or write its settings");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "The compaction settings could not be read or saved.")
}

fn checked(s: store::Setting) -> Result<store::Setting, Response> {
    match s.limit_tokens {
        Some(n) if !(1..=MAX_LIMIT).contains(&n) => {
            Err(fail(StatusCode::BAD_REQUEST, "limit_tokens must be between 1 and 10000000."))
        }
        _ => Ok(s),
    }
}

async fn get_global(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    match state.db.with_conn(|c| Ok(store::global(c)?)) {
        Ok(s) => Json(s).into_response(),
        Err(e) => unreadable(e),
    }
}

async fn put_global(_owner: OwnerOnly, State(state): State<AppState>, Json(s): Json<store::Setting>) -> Response {
    let s = match checked(s) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state.db.with_conn(|c| Ok(store::put_global(c, s)?)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => unreadable(e),
    }
}

#[derive(serde::Deserialize)]
struct Next {
    provider: Option<String>,
    model_id: Option<String>,
    endpoint: Option<String>,
    context_limit: Option<i64>,
}

async fn get_chat(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Query(next): Query<Next>,
) -> Response {
    let session = match state.db.get_session(&sid) {
        Ok(Some(s)) => s,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return unreadable(e),
    };
    let provider = next.provider.unwrap_or(session.provider);
    let model = next.model_id.unwrap_or(session.model_id);
    // As a send reads them: only an engine on this computer is asked.
    let target =
        Target { provider: &provider, model: &model, stated: next.context_limit, endpoint: next.endpoint.as_deref() };
    let outlook = match super::outlook(&state, &sid, &target).await {
        Ok(o) => o,
        Err(e) => return unreadable(e),
    };
    let settings = state.db.with_conn(|c| Ok((store::effective(c, &sid)?, store::chat(c, &sid)?, store::global(c)?)));
    match settings {
        Ok((effective, chat, global)) => Json(json!({
            "enabled": effective.enabled,
            "paused": effective.paused,
            "limit_tokens": effective.limit_tokens,
            "chat": chat,
            "global": global,
            "outlook": outlook,
        }))
        .into_response(),
        Err(e) => unreadable(e),
    }
}

async fn put_chat(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(s): Json<store::Setting>,
) -> Response {
    let s = match checked(s) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state.db.get_session(&sid) {
        Ok(Some(_)) => {}
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return unreadable(e),
    }
    match state.db.with_conn(|c| Ok(store::put_chat(c, &sid, s)?)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => unreadable(e),
    }
}
