//! `GET /usage-report?days=1..90`, for the owner only.

use super::{open_read, report, Limits};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Semaphore;

const DEFAULT_DAYS: i64 = 30;
const MAX_DAYS: i64 = 90;
/// Reports that may run at once. The rest wait without holding a thread.
const READS_AT_ONCE: usize = 2;
type Turns = Arc<Semaphore>;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/usage-report", get(report_handler))
        .layer(Extension::<Turns>(Arc::new(Semaphore::new(READS_AT_ONCE))))
}

/// Nothing else of the request is read.
#[derive(Deserialize)]
struct ReportQuery {
    days: Option<i64>,
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "usage report: could not read the records");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the usage records.")
}

async fn report_handler(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Extension(turns): Extension<Turns>,
    query: Result<Query<ReportQuery>, QueryRejection>,
) -> Response {
    let days = query.ok().map(|Query(q)| q.days.unwrap_or(DEFAULT_DAYS));
    let Some(days) = days.filter(|d| (1..=MAX_DAYS).contains(d)) else {
        return fail(StatusCode::BAD_REQUEST, "Choose a number of days from 1 to 90.");
    };
    let path = state.config.db_path.clone();
    let Ok(turn) = turns.acquire_owned().await else {
        return unreadable(anyhow::anyhow!("the report is shutting down"));
    };
    // The turn goes with the thread, also if the request is given up.
    let read = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        report(&open_read(&path)?, Utc::now(), days, Limits::default())
    });
    match read.await.unwrap_or_else(|e| Err(e.into())) {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => unreadable(e),
    }
}
