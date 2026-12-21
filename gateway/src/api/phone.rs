//! Phone approvals and inbox lanes (#45, #54; replaces #90 and #97).
//!
//! - `GET /api/phone/approvals` (phone with `read_approvals`, or the owner):
//!   pending, unexpired approval cards only: id, redacted summary, risk,
//!   expiry and the inbox's keyed `payload_hash`. Never the approval code,
//!   secrets, or question / secret-request cards.
//! - `POST /api/phone/approvals/{id}/decide {payload_hash, code, decision}`
//!   (phone with `decide_approvals`, or the owner): goes through the existing
//!   `InboxState::decide_approval_card`, so the card hash, expiry, the
//!   single-use code and its session/action binding are all checked there.
//!   `decided_by` is the caller's server-derived label (`phone:<id8>`).
//!   There is no decide-by-id path. OpenSpec change approvals are approved
//!   only on this computer (they show the exact text being approved). So
//!   are approvals whose summary the phone cannot show exactly: longer
//!   than `PHONE_SUMMARY_MAX_CHARS`, changed by redaction, or holding
//!   characters that hide text (control, bidi, zero-width, ...). Without
//!   this, `echo <padding>; <harmful>` would show only the harmless start.
//!   Denying works for all of them.
//! - `GET /api/inbox/lanes` (owner only): the inbox snapshot grouped as
//!   Waiting for you / Working / Idle, each item counted once.
//!
//! Not here (stated, not faked): the gateway still listens on 127.0.0.1 and
//! refuses non-loopback Host headers, so a phone reaches these routes only
//! through something like an SSH port forward (untested). No phone client
//! ships in this PR, and there is no push or offline queue.

use super::AppState;
use crate::inbox::{InboxCard, InboxCardKind, InboxSnapshot};
use crate::principal::{json_error, DeviceScope, OwnerOnly, PhoneCaller};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

/// Longest summary shown on a phone card.
pub const PHONE_SUMMARY_MAX_CHARS: usize = 300;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/phone/approvals", get(list_handler))
        .route("/phone/approvals/{id}/decide", post(decide_handler))
        .route("/inbox/lanes", get(lanes_handler))
}

/// One approval as a phone sees it. Deliberately has no `code` field.
#[derive(Debug, Clone, Serialize)]
pub struct PhoneApprovalCard {
    pub id: String,
    pub summary: String,
    pub risk: String,
    pub expires_at: String,
    pub payload_hash: String,
    /// False when the phone cannot show exactly what would be approved
    /// (OpenSpec changes; summaries that are cut, redacted or hold hidden
    /// characters). Approve those on this computer; deny works here.
    pub can_approve_here: bool,
    pub note: Option<&'static str>,
}

const OPENSPEC_NOTE: &str = "Approve on this computer, in Change proposals, where the exact text is shown. You can deny it here.";
const NOT_EXACT_NOTE: &str = "The phone cannot show this request exactly (it is too long, has parts hidden for safety, or has characters that hide text). Approve on this computer, where the full request is shown. You can deny it here.";

/// Unparseable or past expiry counts as expired (fail closed).
fn is_expired(expires_at: &str, now: DateTime<Utc>) -> bool {
    match DateTime::parse_from_rfc3339(expires_at) {
        Ok(e) => now > e.with_timezone(&Utc),
        Err(_) => true,
    }
}

/// Risk level and stored summary of each pending approval, by id. The rows
/// also hold the secret code; it is never read from them here.
fn pending_approvals(state: &AppState) -> HashMap<String, (String, String)> {
    state
        .db
        .list_approvals()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a["status"].as_str() == Some("pending"))
        .filter_map(|a| {
            Some((
                a["id"].as_str()?.to_string(),
                (
                    a["risk_level"].as_str().unwrap_or("medium").to_string(),
                    a["action_summary"].as_str().unwrap_or("").to_string(),
                ),
            ))
        })
        .collect()
}

/// Characters that can hide, reorder or break text on a screen: control
/// characters (newlines, tabs, escapes), bidi marks, overrides and isolates,
/// zero-width and other invisible format characters, line/paragraph
/// separators, Hangul fillers, variation selectors and tag characters.
pub fn hides_text(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FFF9}'..='\u{FFFC}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}')
}

/// What the phone shows for a stored summary, and whether that is exactly
/// the stored summary (the text the approval's hash and code binding cover).
/// Not exact when redaction changed it, it was cut, or it holds characters
/// that hide text (shown as U+FFFD).
pub fn phone_text(summary: &str) -> (String, bool) {
    let redacted = crate::sandbox::redact_persisted(summary);
    let hidden = summary.chars().any(hides_text);
    let visible: String = redacted.chars().map(|c| if hides_text(c) { '\u{FFFD}' } else { c }).collect();
    let cut = visible.chars().count() > PHONE_SUMMARY_MAX_CHARS;
    let text = if cut {
        let mut t: String = visible.chars().take(PHONE_SUMMARY_MAX_CHARS).collect();
        t.push('…');
        t
    } else {
        visible
    };
    (text, !cut && !hidden && redacted == summary)
}

/// Why the phone may not approve this one (`None`: it may).
fn approve_block(risk: &str, summary: &str) -> Option<&'static str> {
    if risk == crate::workspace_collab::openspec::OPENSPEC_RISK {
        Some(OPENSPEC_NOTE)
    } else if !phone_text(summary).1 {
        Some(NOT_EXACT_NOTE)
    } else {
        None
    }
}

pub fn phone_cards(
    snap: &InboxSnapshot,
    pending: &HashMap<String, (String, String)>,
    now: DateTime<Utc>,
) -> Vec<PhoneApprovalCard> {
    let mut seen = HashSet::new();
    snap.needs_you
        .iter()
        .filter(|c| c.kind == InboxCardKind::Approval && !is_expired(&c.expires_at, now))
        .filter_map(|c| {
            let (risk, _) = pending.get(&c.id)?;
            if !seen.insert(c.id.clone()) {
                return None;
            }
            let block = approve_block(risk, &c.summary);
            Some(PhoneApprovalCard {
                id: c.id.clone(),
                summary: phone_text(&c.summary).0,
                risk: risk.clone(),
                expires_at: c.expires_at.clone(),
                payload_hash: c.payload_hash.clone(),
                can_approve_here: block.is_none(),
                note: block,
            })
        })
        .collect()
}

async fn list_handler(caller: PhoneCaller, State(state): State<AppState>) -> Response {
    if !caller.has_scope(DeviceScope::ReadApprovals) {
        return json_error(StatusCode::FORBIDDEN, "This phone cannot see approvals.");
    }
    let pending = pending_approvals(&state);
    let cards = phone_cards(&state.inbox.snapshot(&state.db), &pending, Utc::now());
    Json(json!({ "approvals": cards })).into_response()
}

#[derive(Debug, Deserialize)]
struct DecideReq {
    payload_hash: String,
    code: String,
    decision: String,
}

fn refuse(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg, "decided": false }))).into_response()
}

async fn decide_handler(
    caller: PhoneCaller,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<DecideReq>,
) -> Response {
    if !caller.has_scope(DeviceScope::DecideApprovals) {
        return refuse(StatusCode::FORBIDDEN, "This phone cannot decide approvals.");
    }
    if !matches!(req.decision.as_str(), "approved" | "denied") {
        return refuse(StatusCode::BAD_REQUEST, "decision must be \"approved\" or \"denied\". Nothing was decided.");
    }
    let Some((risk, summary)) = pending_approvals(&state).remove(&id) else {
        return refuse(StatusCode::NOT_FOUND, "No pending approval has this id. Reload the list. Nothing was decided.");
    };
    // Approve only what the phone could show exactly; checked before the
    // code is tried, so a refusal here never counts as a wrong code.
    if req.decision == "approved" {
        if let Some(why) = approve_block(&risk, &summary) {
            return refuse(StatusCode::CONFLICT, why);
        }
    }
    // Server-derived: a `decided_by` in the body is ignored.
    let who = caller.0.label();
    match state.inbox.decide_approval_card(&id, &req.payload_hash, &req.code, &req.decision, &who, &state.db) {
        Ok(v) => Json(json!({
            "ok": true,
            "approval": { "id": v["id"], "status": v["status"], "decided_by": v["decided_by"] },
        }))
        .into_response(),
        Err(e) => {
            // `decide_approval_card` reports these as text; map to plain words.
            let m = e.to_string();
            if m.contains("hash mismatch") {
                refuse(StatusCode::CONFLICT, "This approval is not the one your phone showed. Reload the list. Nothing was decided.")
            } else if m.contains("expired") && !m.contains("already-used") {
                refuse(StatusCode::GONE, "This approval has expired. Nothing was decided.")
            } else if m.contains("bound to a different") {
                refuse(StatusCode::CONFLICT, "This code belongs to a different approval. Nothing was decided.")
            } else if m.contains("locked out") {
                refuse(StatusCode::TOO_MANY_REQUESTS, "Too many wrong approval codes. Approvals are locked for a while. Nothing was decided.")
            } else if m.contains("not found") {
                refuse(StatusCode::NOT_FOUND, "No pending approval has this id. Reload the list. Nothing was decided.")
            } else {
                refuse(StatusCode::BAD_REQUEST, "Wrong or already-used code. Nothing was decided.")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Lanes (owner only)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct LaneItem {
    pub id: String,
    pub session_id: String,
    pub kind: InboxCardKind,
    pub title: String,
    pub summary: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Lane {
    pub key: &'static str,
    pub label: &'static str,
    pub count: usize,
    pub items: Vec<LaneItem>,
}

fn item(c: &InboxCard) -> LaneItem {
    LaneItem {
        id: c.id.clone(),
        session_id: c.session_id.clone(),
        kind: c.kind,
        title: c.title.clone(),
        summary: c.summary.clone(),
        expires_at: c.expires_at.clone(),
    }
}

/// Waiting for you: open, unexpired cards (each card once). Working:
/// running chats with nothing waiting. Idle: idle chats with nothing
/// waiting. A chat with a waiting card is listed only under Waiting.
pub fn build_lanes(snap: &InboxSnapshot, now: DateTime<Utc>) -> Vec<Lane> {
    let mut seen = HashSet::new();
    let waiting: Vec<LaneItem> = snap
        .needs_you
        .iter()
        .filter(|c| c.status == "open" && !is_expired(&c.expires_at, now))
        .filter(|c| seen.insert(c.id.clone()))
        .map(item)
        .collect();
    let blocked: HashSet<&str> = waiting.iter().map(|i| i.session_id.as_str()).collect();
    let mut sessions_seen = HashSet::new();
    let working: Vec<LaneItem> = snap
        .working
        .iter()
        .filter(|c| !blocked.contains(c.session_id.as_str()) && sessions_seen.insert(c.session_id.clone()))
        .map(item)
        .collect();
    let idle: Vec<LaneItem> = snap
        .unread
        .iter()
        .filter(|c| c.status == "unread")
        .filter(|c| !blocked.contains(c.session_id.as_str()) && sessions_seen.insert(c.session_id.clone()))
        .map(item)
        .collect();
    vec![
        Lane { key: "waiting", label: "Waiting for you", count: waiting.len(), items: waiting },
        Lane { key: "working", label: "Working", count: working.len(), items: working },
        Lane { key: "idle", label: "Idle", count: idle.len(), items: idle },
    ]
}

async fn lanes_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let lanes = build_lanes(&state.inbox.snapshot(&state.db), Utc::now());
    Json(json!({ "lanes": lanes })).into_response()
}

#[cfg(test)]
mod tests;
