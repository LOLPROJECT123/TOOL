//! Owner-only, read-only routes for the Context tab.

use super::{compaction_metrics, evidence, store};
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
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

const PAGE_DEFAULT: i64 = 20;
const PAGE_MAX: i64 = 50;
const SNAPSHOT_PAGE: i64 = 10;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/sessions/{id}/context", get(turns))
        .route("/sessions/{id}/context/tucked", get(tucked))
        .route("/sessions/{id}/context/compaction-metrics", get(compaction_metrics_route))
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

/// Metadata-only summary of reversible compaction for one session.
async fn compaction_metrics_route(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(r) = known(&state, &session_id) {
        return r;
    }
    let read = tokio::task::spawn_blocking(move || compaction_metrics::summarize_session(&state.db, &session_id)).await;
    match read {
        Ok(Ok(metrics)) => Json(metrics).into_response(),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "context view: compaction metrics read failed");
            fail(StatusCode::INTERNAL_SERVER_ERROR, UNREADABLE)
        }
        Err(e) => {
            tracing::warn!(error = %e, "context view: compaction metrics task failed");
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
    answer(turns_page(&state, &session_id, before, limit, store::MAX_ROWS_PER_SESSION))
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

const TURN: &str = "session_id = ?1 AND event_type = 'message' AND actor_kind = 'user'";

/// How many of this chat's events were copied from the chat it was branched
/// from. Known only until the gateway restarts.
fn copied_through(state: &AppState, session_id: &str) -> i64 {
    state
        .engine
        .session_branches
        .read()
        .ok()
        .and_then(|l| l.iter().find(|b| b.branch_id == session_id).map(|b| b.fork_at_event_index as i64))
        .unwrap_or(0)
}

pub const COPIED: &str = "Copied from another chat. Actions are recorded there.";

/// Whether this turn's static prefix digest differs from the immediately
/// preceding turn's. `None` on the first turn or when either row lacks a hash.
pub fn prefix_changed(request: Option<&store::RequestRow>, previous: Option<&store::RequestRow>) -> Option<bool> {
    let curr = request?.prefix_sha256.as_deref()?;
    let prev = previous?.prefix_sha256.as_deref()?;
    Some(curr != prev)
}

/// Ratio of cached read tokens to input tokens, rounded to 4 decimal places.
/// `None` unless the provider reported both `cached_tokens` and `input_tokens > 0`.
pub fn cache_hit_ratio(request: Option<&store::RequestRow>) -> Option<f64> {
    let r = request?;
    let input = r.input_tokens?;
    if input <= 0 {
        return None;
    }
    let cached = r.cached_tokens?;
    if cached < 0 {
        return None;
    }
    let ratio = (cached as f64 / input as f64).clamp(0.0, 1.0);
    Some((ratio * 10_000.0).round() / 10_000.0)
}

/// The database lock is taken for one step at a time, never for the page.
pub fn turns_page(state: &AppState, sid: &str, before: i64, limit: i64, max_rows: i64) -> anyhow::Result<Value> {
    let db = &state.db;
    let copied = copied_through(state, sid);
    let (mut page, newer, first) = db.with_conn(|c| {
        let mut stmt =
            c.prepare(&format!("SELECT seq, ts FROM events WHERE {TURN} AND seq < ?2 ORDER BY seq DESC LIMIT ?3"))?;
        let page = stmt
            .query_map(params![sid, before, limit + 1], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let one = |filter: &str, bound: i64| {
            c.query_row(
                &format!("SELECT ts FROM events WHERE {TURN} AND {filter} ORDER BY seq ASC LIMIT 1"),
                params![sid, bound],
                |r| r.get::<_, String>(0),
            )
            .optional()
        };
        // The end of the newest turn on the page, and this chat's own start.
        Ok((page, one("seq >= ?2", before)?, one("seq > ?2", copied)?))
    })?;
    let more = page.len() as i64 > limit;
    page.truncate(limit as usize);
    let now = Utc::now();

    let mut records = evidence::Records::default();
    let oldest_own = page.iter().rev().find(|(seq, _)| *seq > copied).map(|(_, ts)| ts.clone());
    if let Some(from) = &oldest_own {
        db.with_conn(|c| Ok(evidence::read_audit_range(c, sid, from, newer.as_deref(), &mut records)?))?;
        db.with_conn(|c| Ok(evidence::read_events(c, sid, from, &mut records)?))?;
    }
    let rows = db.with_conn(|c| {
        page.iter()
            .map(|(seq, _)| Ok((store::row_for_turn(c, sid, *seq)?, store::row_before(c, sid, *seq)?)))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    })?;

    let mut out = Vec::new();
    for (i, ((seq, ts), (request, previous))) in page.iter().zip(rows).enumerate() {
        let until = if i == 0 { newer.as_deref() } else { Some(page[i - 1].1.as_str()) };
        let is_copy = *seq <= copied;
        let (actions, more_actions) =
            if is_copy { (Vec::new(), false) } else { records.window(ts, until, now) };
        let note = if is_copy { Some(COPIED) } else { evidence::note_for(&actions) };
        let prefix_changed = prefix_changed(request.as_ref(), previous.as_ref());
        let cache_hit_ratio = cache_hit_ratio(request.as_ref());
        out.push(json!({
            "seq": seq,
            "at": ts,
            // Null: "not recorded" (older chat, limit reached, never sent, or
            // a failed write).
            "request": request,
            "previous": previous,
            "prefix_changed": prefix_changed,
            "cache_hit_ratio": cache_hit_ratio,
            "note": note,
            "actions": actions,
            "more_actions": more_actions,
        }));
    }
    let count = db.with_conn(|c| Ok(store::row_count(c, sid)?))?;
    let (not_linked, more_not_linked) =
        db.with_conn(|c| Ok(evidence::not_linked(c, sid, first.as_deref())?))?;
    let not_linked = evidence::shown(&not_linked, now);
    Ok(json!({
        "turns": out,
        "next_before": if more { page.last().map(|p| p.0) } else { None },
        "limit_note": limit_note(count, max_rows),
        "not_linked": not_linked,
        "more_not_linked": more_not_linked,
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
    let before = q.before.unwrap_or(i64::MAX);
    // Stored copies are read and hashed away from the async workers.
    let read = tokio::task::spawn_blocking(move || tucked_page(&state, &session_id, before)).await;
    answer(read.unwrap_or_else(|e| Err(e.into())))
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

/// Bytes of a text as the egress gate would send it.
fn sent_bytes(text: &str) -> i64 {
    crate::sandbox::redact_persisted(text).len() as i64
}

/// The full text of the stored originals, and their size on disk.
struct Originals {
    full_text: i64,
    on_disk: i64,
}

/// Every stored original present and matching its recorded hash, checked by
/// the same verified read the owner uses to open one, and measured as the
/// full message text, or the pointer for a large tool output. A small-window
/// prompt may have carried less.
fn read_originals(state: &AppState, members: &[Member]) -> Result<Originals, String> {
    if members.is_empty() {
        return Err("The list of tucked-away messages is missing.".into());
    }
    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    let mut out = Originals { full_text: 0, on_disk: 0 };
    for m in members {
        let (meta, body) = offload::read_blob_as(&state.db, &owner, &m.blob_id).map_err(|e| match e {
            offload::ContextError::NotFound(_) => "A stored copy is missing.".to_string(),
            offload::ContextError::Conflict { message, .. } => message,
            _ => "A stored copy could not be read.".to_string(),
        })?;
        let payload: Value = serde_json::from_slice(&body).map_err(|_| "A stored copy could not be read.".to_string())?;
        let text = payload["text"].as_str().unwrap_or("");
        let tool = payload["tool"].as_str();
        out.full_text += match tool {
            Some(tool) if text.len() > offload::OFFLOAD_THRESHOLD_BYTES => {
                sent_bytes(&offload::pointer_text(&meta, tool, text))
            }
            Some(tool) => sent_bytes(&format!("[Tool output: {tool}]\n{text}")),
            None => sent_bytes(text),
        };
        out.on_disk += body.len() as i64;
    }
    Ok(out)
}

fn one_snapshot(state: &AppState, sid: &str, s: &Snapshot) -> anyhow::Result<Value> {
    let (members, summary) = state.db.with_conn(|c| {
        let mut stmt = c.prepare("SELECT blob_id FROM compaction_members WHERE snapshot_id = ?1 ORDER BY seq ASC")?;
        let members = stmt
            .query_map(params![s.id], |r| Ok(Member { blob_id: r.get(0)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let summary: Option<(i64, Option<String>)> = match &s.summary_event_id {
            Some(id) => c
                .query_row(
                    "SELECT seq, CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.text') END
                     FROM events WHERE id = ?1 AND session_id = ?2",
                    params![id, sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
            None => None,
        };
        Ok((members, summary))
    })?;

    // All or nothing: a copy that fails leaves the sizes unknown.
    let mut originals = None;
    let (state_name, reason) = if !s.verified_format {
        ("unknown", Some("unknown (older version)".to_string()))
    } else {
        match read_originals(state, &members) {
            Ok(o) => {
                originals = Some(o);
                (if s.put_back { "already_put_back" } else { "intact" }, None)
            }
            Err(why) => ("damaged", Some(why)),
        }
    };
    let summary_bytes = summary.as_ref().and_then(|(_, text)| text.as_deref()).map(sent_bytes);
    let (before_row, after_row) = match summary {
        Some((seq, _)) => state.db.with_conn(|c| Ok(store::around_summary(c, sid, seq)?))?,
        None => (None, None),
    };
    let full_text_bytes = originals.as_ref().map(|o| o.full_text);
    Ok(json!({
        "snapshot_id": s.id,
        "at": s.created_at,
        "messages": members.len(),
        "full_text_bytes": full_text_bytes,
        "summary_bytes": summary_bytes,
        // Negative: the summary is longer than what it replaced.
        "difference_bytes": full_text_bytes.zip(summary_bytes).map(|(a, b)| a - b),
        "stored_bytes": originals.as_ref().map(|o| o.on_disk),
        "stored_copies": state_name,
        "reason": reason,
        "input_tokens_before": before_row.and_then(|r| r.input_tokens),
        "input_tokens_after": after_row.and_then(|r| r.input_tokens),
    }))
}
