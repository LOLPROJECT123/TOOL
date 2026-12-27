//! `/notices*`, for the owner only. Agents, helpers and phones are refused.

use super::{current, put_away, report, set_limit};
use crate::api::AppState;
use crate::balances::{self, Provider};
use crate::principal::{json_error, OwnerOnly};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/notices", get(list))
        .route("/notices/{key}/put-away", post(put_away_handler))
        .route("/notices/low-balance/{provider}", put(set_low_balance))
}

/// The reads can be many rows, so they run off the request threads.
async fn blocking(f: impl FnOnce() -> Response + Send + 'static) -> Response {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| failed(e.into()))
}

fn failed(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "notices: could not read or write the records");
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not read or save the notices.",
    )
}

async fn list(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    blocking(move || match report(&state, Utc::now()) {
        Ok(found) => Json(found).into_response(),
        Err(e) => failed(e),
    })
    .await
}

/// Which occurrence the owner saw.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutAway {
    event: String,
}

async fn put_away_handler(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(key): Path<String>,
    body: Result<Json<PutAway>, JsonRejection>,
) -> Response {
    let Ok(Json(seen)) = body else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Send only event, the one of the notice.",
        );
    };
    blocking(move || {
        let found = match current(&state, Utc::now()) {
            Ok(found) => found,
            Err(e) => return failed(e),
        };
        // Only what is there is stored, with the key and event TOOL made.
        let Some(notice) = found.notices.into_iter().find(|n| n.key == key) else {
            // Not there, or only not readable now: the two are not the same.
            let source = if key.starts_with(super::REMINDER_KEY) {
                super::UNREAD_REMINDERS
            } else if key.starts_with("chat-") {
                super::UNREAD_CHATS
            } else {
                super::UNREAD_CAPS
            };
            if !key.starts_with("low-balance.") && found.unread.contains(&source) {
                return json_error(
                    StatusCode::CONFLICT,
                    "The records could not be read, so the notice was not put away.",
                );
            }
            return json_error(StatusCode::NOT_FOUND, "This notice is not there any more.");
        };
        if notice.event != seen.event {
            return json_error(StatusCode::CONFLICT, "This notice has changed. Look again.");
        }
        match put_away(&state.db, &notice.key, &notice.event) {
            Ok(()) => Json(json!({ "ok": true })).into_response(),
            Err(e) => failed(e),
        }
    })
    .await
}

/// `limit` is decimal text, so it is never rounded. Empty removes the limit.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LowBalance {
    currency: String,
    limit: String,
}

async fn set_low_balance(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(provider): Path<String>,
    body: Result<Json<LowBalance>, JsonRejection>,
) -> Response {
    let Some(p) = Provider::from_id(&provider) else {
        return json_error(
            StatusCode::NOT_FOUND,
            "TOOL cannot ask this provider for a balance.",
        );
    };
    let refused = || {
        json_error(
            StatusCode::BAD_REQUEST,
            "Send only currency (three capital letters) and limit (a number above 0, or empty to remove it).",
        )
    };
    let Ok(Json(req)) = body else {
        return refused();
    };
    let currency_ok =
        req.currency.len() == 3 && req.currency.bytes().all(|b| b.is_ascii_uppercase());
    // A plain number above 0: no exponent.
    let limit_ok =
        !req.limit.contains(['e', 'E']) && balances::scaled(&req.limit).is_some_and(|n| n > 0);
    if !currency_ok || !(req.limit.is_empty() || limit_ok) {
        return refused();
    }
    blocking(move || {
        let amount = (!req.limit.is_empty()).then_some(req.limit.as_str());
        match set_limit(&state.db, p, &req.currency, amount).and_then(|()| super::limits(&state.db))
        {
            Ok(limits) => Json(json!({ "limits": limits })).into_response(),
            Err(e) => failed(e),
        }
    })
    .await
}
