//! `/api/failures*`. Owner only: the rows hold commands and model replies.
//! Agents, helpers and phones are refused.

use super::cases::{self, SaveError, MAX_CASES};
use super::chat_turns;
use super::finder::{self, Limits};
use crate::api::AppState;
use crate::principal::{json_error, OwnerOnly};
use crate::trace_log::store::Recorder;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/failures", get(report_handler))
        .route("/failures/draft", get(draft_handler))
        .route("/failures/cases", get(list_handler).post(save_handler))
        .route("/failures/cases/export", get(export_handler))
}

/// The scan reads many rows, so it runs off the request threads.
async fn blocking(f: impl FnOnce() -> Response + Send + 'static) -> Response {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| internal(e.into()))
}

fn internal(e: anyhow::Error) -> Response {
    json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
}

async fn report_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    blocking(move || match finder::scan_with_drops(&state.db, Limits::default(), Recorder::global().dropped()) {
        Ok(report) => {
            let mut v = serde_json::to_value(report).unwrap_or_default();
            v["types"] = json!(chat_turns::all_types().collect::<Vec<_>>());
            Json(v).into_response()
        }
        Err(e) => internal(e),
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    table: String,
    row_id: String,
    type_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    table: String,
    row_id: String,
    type_id: String,
    /// Of the draft the owner was shown.
    digest: String,
}

const NOT_FOUND: &str = "That finding is not in the records any more.";

async fn draft_handler(_o: OwnerOnly, State(state): State<AppState>, Query(q): Query<Source>) -> Response {
    blocking(move || match cases::draft(&state.db, &q.table, &q.row_id, &q.type_id) {
        Ok(Some(d)) => Json(json!({ "digest": d.digest(), "draft": d })).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, NOT_FOUND),
        Err(e) => internal(e),
    })
    .await
}

async fn save_handler(_o: OwnerOnly, State(state): State<AppState>, Json(req): Json<SaveRequest>) -> Response {
    blocking(move || match cases::save(&state.db, &req.table, &req.row_id, &req.type_id, &req.digest) {
        Ok(case) => (StatusCode::CREATED, Json(case)).into_response(),
        Err(SaveError::NotFound) => json_error(StatusCode::NOT_FOUND, NOT_FOUND),
        Err(SaveError::Changed) => json_error(
            StatusCode::CONFLICT,
            "The text is not the one you reviewed. Review it again. Nothing was saved.",
        ),
        Err(SaveError::Duplicate) => json_error(StatusCode::CONFLICT, "This case is already saved."),
        Err(SaveError::Full) => json_error(
            StatusCode::CONFLICT,
            &format!("{MAX_CASES} cases are saved, which is the limit. Nothing was saved."),
        ),
        Err(SaveError::Other(e)) => internal(e),
    })
    .await
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    match cases::list(&state.db) {
        Ok(list) => Json(json!({ "cases": list, "limit": MAX_CASES })).into_response(),
        Err(e) => internal(e),
    }
}

async fn export_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    blocking(move || {
        let list = match cases::list(&state.db) {
            Ok(list) => list,
            Err(e) => {
                tracing::warn!(error = %e, "failed to read saved regression cases for export");
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read saved regression cases.");
            }
        };
        let exported_at = chrono::Utc::now().to_rfc3339();
        let pack = match super::regressions::build_regression_pack(&list, &exported_at) {
            Ok(pack) => pack,
            Err(e) => {
                tracing::warn!(error = ?std::mem::discriminant(&e), "regression pack build failed");
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to build regression pack.");
            }
        };
        if let Err(e) = super::regressions::verify_regression_pack(&pack) {
            tracing::warn!(error = ?std::mem::discriminant(&e), "regression pack verification failed");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to verify regression pack.");
        }
        (StatusCode::OK, Json(pack)).into_response()
    })
    .await
}
