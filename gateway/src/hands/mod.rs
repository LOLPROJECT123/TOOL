//! Computer control: the rules, ahead of any code that reads a screen or sends
//! input. Nothing here can read or control anything; the one address says so.

// Nothing outside the tests starts a session until a route does.
#![cfg_attr(not(test), allow(dead_code))]

mod never;
mod rules;
mod types;

// The session and its gate, and what they need from the computer.
mod desk;
mod gate;
mod record_db;
mod run;
mod session;
mod sign;
mod state;
mod trace_report;
mod watch;

// Cards and the owner's yes or no.
mod cards;

// The running program's one session and the thread that runs it.
mod host;

/// Called as the program ends: ends a session that runs, and never waits
/// without a limit.
pub fn shutdown() {
    host::shutdown();
}

#[cfg(test)]
mod answer_tests;
#[cfg(test)]
mod cards_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod record_db_tests;
#[cfg(test)]
mod rig;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tick_tests;
#[cfg(test)]
mod trace_report_tests;

#[cfg(test)]
mod http_tests;
#[cfg(test)]
mod never_tests;
#[cfg(test)]
mod rules_tests;
#[cfg(test)]
mod samples;
#[cfg(test)]
mod types_tests;

use crate::principal::OwnerOnly;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const NOT_BUILT: &str = "Computer control is not built into this version yet.";

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/hands/status", get(status))
        .route("/hands/trace-report", get(trace_report_route))
}

async fn status(_owner: OwnerOnly) -> Json<Value> {
    Json(json!({ "available": false, "state": "off", "why": NOT_BUILT }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TraceReportQuery {
    session_id: Option<String>,
}

async fn trace_report_route(
    _owner: OwnerOnly,
    State(state): State<crate::api::AppState>,
    request: axum::http::Request<axum::body::Body>,
) -> (StatusCode, Json<Value>) {
    let query = match Query::<TraceReportQuery>::try_from_uri(request.uri()) {
        Ok(Query(q)) => q,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "available": false,
                    "state": "off",
                    "why": NOT_BUILT,
                    "error": "Invalid trace report query parameters.",
                })),
            );
        }
    };
    let db_path = state.config.data_dir.join(record_db::RECORD_DB_FILE);
    match record_db::read_trace_report(&db_path, query.session_id.as_deref()) {
        Ok(report) => (
            StatusCode::OK,
            Json(json!({
                "available": false,
                "state": "off",
                "why": NOT_BUILT,
                "report": report,
            })),
        ),
        Err(trace_report::ReportError::EmptySessionId) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "available": false,
                "state": "off",
                "why": NOT_BUILT,
                "error": "Invalid session_id.",
            })),
        ),
        Err(err) => {
            tracing::warn!(error = %err, "hands trace-report failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "available": false,
                    "state": "off",
                    "why": NOT_BUILT,
                    "error": "Failed to read hands trace report.",
                })),
            )
        }
    }
}
