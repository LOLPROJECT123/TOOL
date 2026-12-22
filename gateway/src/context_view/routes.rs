//! Owner-only, read-only routes for the Context tab.

use super::{evidence, store};
use crate::api::AppState;
use crate::principal::{OwnerOnly, OwnerPrincipal, Principal};
use crate::runtime::offload;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

const PAGE_DEFAULT: i64 = 20;
const PAGE_MAX: i64 = 50;
const SNAPSHOT_PAGE: i64 = 10;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/sessions/{id}/context", get(turns))
        .route("/sessions/{id}/context/tucked", get(tucked))
}

#[derive(Deserialize)]
struct Page {
    /// Only items older than this one.
    before: Option<i64>,
    limit: Option<i64>,
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

const UNREADABLE: &str = "Could not read the context records.";

fn known(state: &AppState, session_id: &str) -> Result<(), Response> {
    match state.db.get_session(session_id) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(fail(StatusCode::NOT_FOUND, "Session not found")),
        Err(e) => {
            tracing::warn!(error = %e, "context view: session lookup failed");
            Err(fail(StatusCode::INTERNAL_SERVER_ERROR, UNREADABLE))
        }
    }
}

fn answer(result: anyhow::Result<Value>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "context view: read failed");
            fail(StatusCode::INTERNAL_SERVER_ERROR, UNREADABLE)
        }
    }
}

/// One page of the chat's user messages, newest first, each with what was
/// sent for it and what was recorded until the next one.
async fn turns(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(q): Query<Page>,
) -> Response {
    if let Err(r) = known(&state, &session_id) {
        return r;
    }
    let limit = q.limit.unwrap_or(PAGE_DEFAULT).clamp(1, PAGE_MAX);
    let before = q.before.unwrap_or(i64::MAX);
    answer(state.db.with_conn(|c| Ok(turns_page(c, &session_id, before, limit, store::MAX_ROWS_PER_SESSION)?)))
}

/// Said plainly, so a missing request is never read as "nothing was sent".
pub fn limit_note(recorded: i64, max_rows: i64) -> Option<String> {
    let shown = if max_rows >= 1000 {
        format!("{},{:03}", max_rows / 1000, max_rows % 1000)
    } else {
        max_rows.to_string()
    };
    (recorded >= max_rows)
        .then(|| format!("Recording stopped after {shown} requests in this chat. Newer requests are not shown."))
}

pub fn turns_page(c: &Connection, sid: &str, before: i64, limit: i64, max_rows: i64) -> rusqlite::Result<Value> {
    const TURN: &str = "session_id = ?1 AND event_type = 'message' AND actor_kind = 'user'";
    let mut stmt = c.prepare(&format!("SELECT seq, ts FROM events WHERE {TURN} AND seq < ?2 ORDER BY seq DESC LIMIT ?3"))?;
    let page = stmt
        .query_map(params![sid, before, limit + 1], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let now = Utc::now();
    let mut out = Vec::new();
    for (seq, ts) in page.iter().take(limit as usize) {
        let next: Option<String> = c
            .query_row(
                &format!("SELECT ts FROM events WHERE {TURN} AND seq > ?2 ORDER BY seq ASC LIMIT 1"),
                params![sid, seq],
                |r| r.get(0),
            )
            .optional()?;
        let actions = evidence::in_window(c, sid, ts, next.as_deref(), now)?;
        out.push(json!({
            "seq": seq,
            "at": ts,
            // Null: "not recorded" (older chat, limit reached, or a failed write).
            "request": store::row_for_turn(c, sid, *seq)?,
            "no_actions_note": actions.is_empty().then_some(evidence::NOTHING),
            "actions": actions,
        }));
    }
    let first: Option<String> = c
        .query_row(&format!("SELECT ts FROM events WHERE {TURN} ORDER BY seq ASC LIMIT 1"), params![sid], |r| r.get(0))
        .optional()?;
    let more = page.len() as i64 > limit;
    Ok(json!({
        "turns": out,
        "next_before": if more { page.get(limit as usize - 1).map(|p| p.0) } else { None },
        "limit_note": limit_note(store::row_count(c, sid)?, max_rows),
        "not_linked": evidence::not_linked(c, sid, first.as_deref(), now)?,
    }))
}

/// What one tucking-away saved, and whether it can still be put back.
async fn tucked(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(q): Query<Page>,
) -> Response {
    if let Err(r) = known(&state, &session_id) {
        return r;
    }
    answer(tucked_page(&state, &session_id, q.before.unwrap_or(i64::MAX)))
}

struct Snapshot {
    row: i64,
    id: String,
    created_at: String,
    verified_format: bool,
    put_back: bool,
    summary_event_id: Option<String>,
}

struct Member {
    blob_id: String,
    size: Option<i64>,
}

fn tucked_page(state: &AppState, sid: &str, before: i64) -> anyhow::Result<Value> {
    let snapshots = state.db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT rowid, id, created_at, format IS NOT NULL, undone, summary_event_id FROM compaction_snapshots
             WHERE session_id = ?1 AND rowid < ?2 ORDER BY rowid DESC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![sid, before, SNAPSHOT_PAGE + 1], |r| {
                Ok(Snapshot {
                    row: r.get(0)?,
                    id: r.get(1)?,
                    created_at: r.get(2)?,
                    verified_format: r.get(3)?,
                    put_back: r.get(4)?,
                    summary_event_id: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let more = snapshots.len() as i64 > SNAPSHOT_PAGE;
    let shown = &snapshots[..snapshots.len().min(SNAPSHOT_PAGE as usize)];
    let out = shown.iter().map(|s| one_snapshot(state, sid, s)).collect::<anyhow::Result<Vec<_>>>()?;
    Ok(json!({ "tucked": out, "next_before": if more { shown.last().map(|s| s.row) } else { None } }))
}

/// Every stored original present and matching its recorded hash, checked by
/// the same verified read the owner uses to open one.
fn can_put_back(state: &AppState, members: &[Member]) -> Result<(), String> {
    if members.is_empty() {
        return Err("The list of tucked-away messages is missing.".into());
    }
    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    for m in members {
        offload::read_blob_as(&state.db, &owner, &m.blob_id).map_err(|e| match e {
            offload::ContextError::NotFound(_) => "A stored copy is missing.".to_string(),
            offload::ContextError::Conflict { message, .. } => message,
            _ => "A stored copy could not be read.".to_string(),
        })?;
    }
    Ok(())
}

fn one_snapshot(state: &AppState, sid: &str, s: &Snapshot) -> anyhow::Result<Value> {
    let (members, summary) = state.db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT m.blob_id, b.size FROM compaction_members m LEFT JOIN context_blobs b ON b.id = m.blob_id
             WHERE m.snapshot_id = ?1 ORDER BY m.seq ASC",
        )?;
        let members = stmt
            .query_map(params![s.id], |r| Ok(Member { blob_id: r.get(0)?, size: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let summary: Option<(i64, Option<i64>)> = match &s.summary_event_id {
            Some(id) => c
                .query_row(
                    "SELECT seq, CASE WHEN json_valid(payload_json)
                        THEN length(CAST(json_extract(payload_json, '$.text') AS BLOB)) END
                     FROM events WHERE id = ?1 AND session_id = ?2",
                    params![id, sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
            None => None,
        };
        Ok((members, summary))
    })?;

    // All or nothing: a missing copy leaves the size unknown, not smaller.
    let originals: Option<i64> = if s.verified_format && !members.is_empty() {
        members.iter().map(|m| m.size).sum()
    } else {
        None
    };
    let summary_bytes = summary.and_then(|(_, len)| len);
    let (state_name, reason) = if !s.verified_format {
        ("unknown", Some("unknown (older version)".to_string()))
    } else {
        match can_put_back(state, &members) {
            Ok(()) if s.put_back => ("already_put_back", None),
            Ok(()) => ("yes", None),
            Err(why) => ("no", Some(why)),
        }
    };
    let (before_row, after_row) = match summary {
        Some((seq, _)) => state.db.with_conn(|c| Ok(store::around_summary(c, sid, seq)?))?,
        None => (None, None),
    };
    Ok(json!({
        "snapshot_id": s.id,
        "at": s.created_at,
        "messages": members.len(),
        "original_bytes": originals,
        "summary_bytes": summary_bytes,
        "saved_bytes": originals.zip(summary_bytes).map(|(a, b)| a - b),
        "can_put_back": state_name,
        "reason": reason,
        "input_tokens_before": before_row.and_then(|r| r.input_tokens),
        "input_tokens_after": after_row.and_then(|r| r.input_tokens),
    }))
}
