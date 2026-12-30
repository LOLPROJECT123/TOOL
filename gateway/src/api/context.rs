//! Context offload and reversible compaction routes (#34).
//!
//! - `POST /api/sessions/{id}/compact` — owner only; optional body
//!   `{"context_limit": <tokens>}`.
//! - `POST /api/compaction/{snapshot_id}/undo` — owner only ("Put back"):
//!   verified restore, 409 on any hash/chain/blob problem.
//! - `PUT /api/compaction/{snapshot_id}/summary` — owner only: replace the
//!   active summary with an append-only edited `compaction_summary` event.
//! - `GET /api/context/blobs/{id}` — hash-verified read. Owner: any blob;
//!   agent: only its own chat's (the agent route allowlist does not include
//!   this route yet, so agent tokens are refused at the middleware today).
//!
//! Local only: everything stays in the gateway's SQLite file.
use super::AppState;
use crate::principal::{OwnerOnly, Principal};
use crate::runtime::offload::{self, ContextError};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/sessions/{id}/compact", post(manual_compact))
        .route("/compaction/{snapshot_id}/undo", post(undo_compact))
        .route(
            "/compaction/{snapshot_id}/summary",
            put(edit_summary).layer(DefaultBodyLimit::max(MAX_SUMMARY_EDIT_BODY_BYTES)),
        )
        .route("/context/blobs/{id}", get(get_blob))
}

const DEFAULT_CONTEXT_LIMIT: i64 = 16384;
const MAX_CONTEXT_LIMIT: i64 = 10_000_000;
const MAX_SUMMARY_EDIT_BODY_BYTES: usize = 32 * 1024;

pub(crate) fn context_error(e: &ContextError) -> Response {
    let (status, code) = match e {
        ContextError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
        ContextError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        ContextError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
        ContextError::Conflict { code, .. } => (StatusCode::CONFLICT, *code),
        ContextError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage"),
    };
    (status, Json(serde_json::json!({ "ok": false, "error": e.to_string(), "code": code }))).into_response()
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CompactReq {
    context_limit: Option<i64>,
}

async fn manual_compact(
    OwnerOnly(_owner): OwnerOnly,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let req: CompactReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        CompactReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "error": "Send {} or {\"context_limit\": <tokens>}." })),
                )
                    .into_response()
            }
        }
    };
    let context_limit = req.context_limit.unwrap_or(DEFAULT_CONTEXT_LIMIT);
    if !(1..=MAX_CONTEXT_LIMIT).contains(&context_limit) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "context_limit must be between 1 and 10000000 tokens." })),
        )
            .into_response();
    }
    // Nothing is moved under a reply that is being written.
    let writing = state.agents.runs.is_working(&session_id);
    match state.db.get_session(&session_id) {
        Ok(Some(s)) if writing || s.status == "running" => {
            return context_error(&ContextError::Conflict {
                code: "working",
                message: "This chat is still working on a reply. Wait for it, or press Stop first.".into(),
            })
        }
        Ok(Some(_)) => {}
        Ok(None) => return context_error(&ContextError::NotFound("Session not found".into())),
        Err(e) => return context_error(&ContextError::Storage(e)),
    }
    let opts = crate::runtime::CompactOptions::new(context_limit, 0.0, true);
    // Trace (#48): the owner's "compact now". Turned away above: no record.
    use crate::trace_log::{ErrorClass, Origin, Status, Turn};
    let trace = Turn::start_as(Origin::Compaction, &state.db, &session_id, None, "");
    let done = crate::runtime::maybe_compact(&state.db, &session_id, &opts);
    match &done {
        Ok(res) => {
            trace.prepared(res.is_some());
            trace.ended(Status::Ok, None);
        }
        Err(ContextError::Storage(_)) => trace.ended(Status::Failed, Some(ErrorClass::Internal)),
        Err(_) => trace.ended(Status::Refused, Some(ErrorClass::RefusedBeforeSending)),
    }
    match done {
        Ok(Some(res)) => Json(serde_json::json!({ "ok": true, "compaction": res })).into_response(),
        Ok(None) => Json(serde_json::json!({
            "ok": false,
            "reason": "Need more than 4 messages that are not pinned to tuck any away."
        }))
        .into_response(),
        Err(e) => context_error(&e),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UndoReq {
    /// The chat the caller is looking at. A branch carries a copy of its
    /// parent's summary; putting that back from the branch is refused
    /// instead of silently restoring the parent chat.
    session_id: Option<String>,
}

async fn undo_compact(
    principal: Principal,
    State(state): State<AppState>,
    Path(snapshot_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let req: UndoReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        UndoReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "error": "Send {} or {\"session_id\": \"...\"}." })),
                )
                    .into_response()
            }
        }
    };
    if let Some(expected) = req.session_id.as_deref() {
        if principal.is_owner() {
            match offload::snapshot_session(&state.db, &snapshot_id) {
                Ok(Some(actual)) if actual != expected => {
                    return context_error(&ContextError::Conflict {
                        code: "other_chat",
                        message: "These messages were tucked away in the chat this one was branched from. Open that chat to put them back.".into(),
                    })
                }
                Ok(_) => {}
                Err(e) => return context_error(&e),
            }
        }
    }
    // Newest first: an older round's messages are listed in the newer summary.
    if principal.is_owner() {
        match offload::newer_holds(&state.db, &snapshot_id) {
            Ok(true) => {
                return context_error(&ContextError::Conflict {
                    code: "newer_first",
                    message: "Put the newer ones back first.".into(),
                })
            }
            Ok(false) => {}
            Err(e) => return context_error(&e),
        }
    }
    match offload::restore(&state.db, &snapshot_id, &principal) {
        Ok(out) => {
            // What the owner put back stays until automatic compaction is
            // turned on again (#145).
            if !out.already_restored {
                if let Err(e) = state.db.with_conn(|c| Ok(crate::autocompact::store::pause(c, &out.session_id)?)) {
                    tracing::warn!(error = %e, "auto-compaction could not be paused after Undo");
                }
            }
            Json(serde_json::json!({
                "ok": true,
                "session_id": out.session_id,
                "restored": out,
            }))
            .into_response()
        }
        Err(e) => context_error(&e),
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EditSummaryReq {
    summary: String,
    session_id: Option<String>,
}

async fn edit_summary(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Path(snapshot_id): Path<String>,
    payload: Result<Json<EditSummaryReq>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(r) => r,
        Err(rej) if rej.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "Request body exceeds 32 KiB limit.",
                    "code": "payload_too_large"
                })),
            )
                .into_response();
        }
        Err(_) => {
            return context_error(&ContextError::InvalidInput(
                "Send {\"summary\": \"...\", \"session_id\"?: \"...\"}.".into(),
            ))
        }
    };
    let sid = match offload::snapshot_session(&state.db, &snapshot_id) {
        Ok(Some(s)) => s,
        Ok(None) => return context_error(&ContextError::NotFound("No tucked-away messages with that id.".into())),
        Err(e) => return context_error(&e),
    };
    if let Some(expected) = req.session_id.as_deref() {
        if expected != sid {
            return context_error(&ContextError::Conflict {
                code: "session_mismatch",
                message: "These messages were tucked away in a different chat. Open that chat to edit the summary.".into(),
            });
        }
    }
    let _gate = crate::chat_queue::lock(&state, &sid).await;
    let writing = state.agents.runs.is_working(&sid);
    match state.db.get_session(&sid) {
        Ok(Some(s)) if writing || s.status == "running" => {
            return context_error(&ContextError::Conflict {
                code: "working",
                message: "This chat is still working on a reply. Wait for it, or press Stop first.".into(),
            })
        }
        Ok(Some(_)) => {}
        Ok(None) => return context_error(&ContextError::NotFound("Session not found".into())),
        Err(e) => return context_error(&ContextError::Storage(e)),
    }
    match offload::edit_compaction_summary(
        &state.db,
        &snapshot_id,
        req.session_id.as_deref(),
        &req.summary,
        &owner,
    ) {
        Ok(edited) => Json(serde_json::json!({
            "ok": true,
            "snapshot_id": edited.snapshot_id,
            "session_id": edited.session_id,
            "summary_event_id": edited.summary_event_id,
            "text": edited.text,
            "redacted": edited.redacted,
            "edited": true,
        }))
        .into_response(),
        Err(e) => context_error(&e),
    }
}

async fn get_blob(principal: Principal, State(state): State<AppState>, Path(blob_id): Path<String>) -> Response {
    match offload::read_blob_as(&state.db, &principal, &blob_id) {
        Ok((meta, body)) => {
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            Json(serde_json::json!({
                "blob": meta,
                "verified": true,
                "payload": payload,
            }))
            .into_response()
        }
        Err(e) => context_error(&e),
    }
}
