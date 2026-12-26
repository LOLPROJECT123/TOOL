//! Owner-only routes: see the timeline, switch tracing on or off, export.

use super::{export, store};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

const TURNS_DEFAULT: i64 = 20;
const TURNS_MAX: i64 = 50;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/trace/status", get(status))
        .route("/trace/enabled", put(switch))
        .route("/trace/turns", get(turns))
        .route("/trace/export/preview", get(preview))
        .route("/trace/export", get(download))
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "tracing: could not read the records");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the timing records.")
}

async fn status(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    match store::count(&state.db) {
        Ok(spans) => Json(json!({
            "enabled": store::enabled(&state.db),
            "spans": spans,
            "max_spans": store::MAX_SPANS,
            "dropped": store::Recorder::global().dropped(),
            "declined": store::declined_count(&state.db).unwrap_or_default(),
        }))
        .into_response(),
        Err(e) => unreadable(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    enabled: bool,
}

async fn switch(OwnerOnly(owner): OwnerOnly, State(state): State<AppState>, Json(req): Json<Switch>) -> Response {
    // The audit row comes first: a change that cannot be recorded is not made.
    let what = if req.enabled { "enabled=true" } else { "enabled=false" };
    if let Err(e) = state.db.record_audit("", &owner.label(), "trace_log_switch", what, "none", None, None, "ok", "") {
        tracing::warn!(error = %e, "tracing: the switch was not audited");
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not record the change, so nothing was changed.");
    }
    if let Err(e) = store::set_enabled(&state.db, req.enabled) {
        tracing::warn!(error = %e, "tracing: the switch was not saved");
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not save the setting.");
    }
    Json(json!({ "enabled": req.enabled })).into_response()
}

#[derive(Deserialize)]
struct TurnsQuery {
    session_id: String,
    limit: Option<i64>,
}

async fn turns(_owner: OwnerOnly, State(state): State<AppState>, Query(q): Query<TurnsQuery>) -> Response {
    let limit = q.limit.unwrap_or(TURNS_DEFAULT).clamp(1, TURNS_MAX);
    match store::turns(&state.db, &q.session_id, limit) {
        Ok(turns) => Json(json!({ "turns": turns })).into_response(),
        Err(e) => unreadable(e),
    }
}

/// One chat, or a time range (RFC 3339), or both.
#[derive(Deserialize)]
struct Scope {
    session_id: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

impl Scope {
    fn rows(&self, state: &AppState) -> Result<Vec<store::Row>, Response> {
        let time = |v: &Option<String>, default: i64| match v.as_deref().filter(|s| !s.is_empty()) {
            None => Ok(default),
            Some(s) => chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .and_then(|t| t.timestamp_nanos_opt())
                .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "Give times like 2026-01-31T09:00:00Z.")),
        };
        let session = self.session_id.as_deref().filter(|s| !s.is_empty());
        if session.is_none() && self.from.is_none() && self.to.is_none() {
            return Err(fail(StatusCode::BAD_REQUEST, "Choose a chat or a time range."));
        }
        let (from, to) = (time(&self.from, 0)?, time(&self.to, i64::MAX)?);
        store::spans(&state.db, session, from, to).map_err(unreadable)
    }
}

/// What a download with the same choice would hold. `upto` is the end time to
/// download with, so that newer spans are not added in between.
async fn preview(_owner: OwnerOnly, State(state): State<AppState>, Query(mut q): Query<Scope>) -> Response {
    let now = chrono::Utc::now();
    let upto = q
        .to
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map_or(now, |t| t.with_timezone(&chrono::Utc).min(now))
        .to_rfc3339();
    if q.to.as_deref().is_none_or(str::is_empty) {
        q.to = Some(upto.clone());
    }
    let rows = match q.rows(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    // An empty id is a call that belongs to no chat.
    let chats: std::collections::BTreeSet<&str> =
        rows.iter().map(|r| r.session_id.as_str()).filter(|id| !id.is_empty()).collect();
    Json(json!({
        "spans": rows.len(),
        "turns": rows.iter().filter(|r| r.kind == "turn").count(),
        "chats": chats.len(),
        "from_ns": rows.first().map(|r| r.start_ns.to_string()),
        "to_ns": rows.last().map(|r| r.start_ns.to_string()),
        "upto": upto,
        "fields": export::present_fields(&rows),
    }))
    .into_response()
}

async fn download(OwnerOnly(owner): OwnerOnly, State(state): State<AppState>, Query(q): Query<Scope>) -> Response {
    let rows = match q.rows(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let what = format!("spans={}", rows.len());
    if let Err(e) = state.db.record_audit("", &owner.label(), "trace_log_export", &what, "none", None, None, "ok", "") {
        tracing::warn!(error = %e, "tracing: the export was not audited");
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not record the export, so nothing was exported.");
    }
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"harness-trace.json\""),
        ],
        export::otlp(&rows).to_string(),
    )
        .into_response()
}
