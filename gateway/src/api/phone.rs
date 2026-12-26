//! Phone approvals and inbox lanes (#45, #54; replaces #90 and #97).
//!
//! - `GET /api/phone/approvals` (phone with `read_approvals`, or the owner):
//!   every pending, unexpired approval, read directly from the approvals
//!   table (no newest-N cap): id, redacted summary, risk, expiry, the
//!   inbox's keyed `payload_hash`, the chat (id and title) and the
//!   workspace folder name for sandbox commands. Never the approval code,
//!   secrets, full paths, or question / secret-request cards.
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
//!   Also approvals whose stored summary does not show what is approved:
//!   redacted when the approval was created (`[REDACTED...`), `file_write`
//!   / `file_edit` (path, sizes and a content hash only), and approvals stored
//!   by the removed agents playbooks (the draft is not in the summary).
//!   Denying works for all of them.
//! - `GET /api/inbox/lanes` (owner only): the inbox snapshot grouped as
//!   Waiting for you / Working / Idle, each item counted once.
//!
//! Not here (stated, not faked): the gateway still listens on 127.0.0.1 and
//! refuses non-loopback Host headers, so a phone reaches these routes only
//! through something like an SSH port forward (untested). No phone client
//! ships in this PR, and there is no push or offline queue.

use super::AppState;
use crate::db::PendingApproval;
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

/// Plain-language note shown when an approval is bound to the current git
/// commit (`HEAD`) only and does not cover uncommitted file edits.
pub const HEAD_BINDING_NOTE: &str = "Approving binds this request to the current git commit (HEAD) only. Uncommitted file edits made after approval will not stop it.";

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
    /// The chat the request came from (server-derived from the approval).
    pub session: PhoneSession,
    /// Folder name of the workspace a sandbox request would run in
    /// ("workspace", or an agent worktree's task id). `None` for approvals
    /// that are not sandbox commands. Never a full path.
    pub workspace: Option<String>,
    /// Who asked (server-derived: `owner` / `agent:<id>`); only that
    /// requester can use the approval. `None` when none was recorded.
    pub requested_by: Option<String>,
    /// False when the phone cannot show exactly what would be approved
    /// (OpenSpec changes; summaries that are cut, redacted, hold hidden
    /// characters, or name an action without its content). Approve those on
    /// this computer; deny works here.
    pub can_approve_here: bool,
    pub note: Option<&'static str>,
    /// Plain-language note when the approval binds the current git commit
    /// (`HEAD`) only. Omitted for non-git approvals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_note: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhoneSession {
    pub id: String,
    /// The chat's title, or `None` when the id is not a chat (for example
    /// `egress-manifest` or `agents_inbox`).
    pub title: Option<String>,
}

/// Longest chat title or workspace name shown on a phone card.
pub const PHONE_LABEL_MAX_CHARS: usize = 80;

const OPENSPEC_NOTE: &str = "Approve on this computer, in Change proposals, where the exact text is shown. You can deny it here.";
const NOT_EXACT_NOTE: &str = "The phone cannot show this request exactly (it is too long, has parts hidden for safety, or has characters that hide text). Approve on this computer, where the full request is shown. You can deny it here.";
const OMITTED_NOTE: &str = "This card does not show what would be approved: part of it was hidden for safety when it was requested, or only a fingerprint of the file content or draft is kept. Approve it on this computer, after checking the request there. You can deny it here.";

/// Session id of approvals stored by the removed agents playbooks. Their
/// summary names the action ("Send drafted message reply to ...") but not
/// the draft.
pub const AGENTS_INBOX_SESSION: &str = "agents_inbox";

/// True when the stored summary names an action without showing what
/// would be approved. Redaction happens when the approval is CREATED, so the
/// stored summary already holds the marker and showing it "exactly" would
/// still hide the secret part. `file_write` / `file_edit` summaries carry
/// only the path, sizes and a SHA-256 prefix of the content.
pub fn omits_content(session_id: &str, summary: &str) -> bool {
    summary.contains("[REDACTED")
        || summary.contains("REDACTED]")
        || summary.starts_with("file_write (")
        || summary.starts_with("file_edit (")
        || session_id == AGENTS_INBOX_SESSION
}

/// A short, single-line label: characters that hide text become U+FFFD and
/// it is cut at `PHONE_LABEL_MAX_CHARS`.
fn label(s: &str) -> String {
    let mut out: String = s.chars().take(PHONE_LABEL_MAX_CHARS).map(|c| if hides_text(c) { '\u{FFFD}' } else { c }).collect();
    if s.chars().count() > PHONE_LABEL_MAX_CHARS {
        out.push('…');
    }
    out
}

/// Unparseable or past expiry counts as expired (fail closed).
fn is_expired(expires_at: &str, now: DateTime<Utc>) -> bool {
    match DateTime::parse_from_rfc3339(expires_at) {
        Ok(e) => now > e.with_timezone(&Utc),
        Err(_) => true,
    }
}

/// Every pending, unexpired approval, read directly (no newest-N cap). The
/// rows carry no code.
fn open_approvals(state: &AppState) -> Vec<PendingApproval> {
    state.db.list_open_approvals().unwrap_or_default()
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
fn approve_block(a: &PendingApproval) -> Option<&'static str> {
    if a.risk_level == crate::workspace_collab::openspec::OPENSPEC_RISK {
        Some(OPENSPEC_NOTE)
    } else if omits_content(&a.session_id, &a.action_summary) {
        Some(OMITTED_NOTE)
    } else if !phone_text(&a.action_summary).1 {
        Some(NOT_EXACT_NOTE)
    } else {
        None
    }
}

/// True when a stored approval summary ends with the exact ` @ HEAD ...`
/// suffix emitted by `expected_action_summary` (accepting pre-change pending
/// rows without the trailing parenthetical).
fn has_head_binding_suffix(summary: &str) -> bool {
    let s = summary.strip_suffix(" (commit only; uncommitted edits not bound)").unwrap_or(summary);
    match s.rsplit_once(" @ HEAD ") {
        Some((_, "(no commits yet)")) => true,
        Some((_, tail)) => tail.len() == 12 && tail.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        None => false,
    }
}

/// Phone cards for pending approvals. Expired ones are left out.
pub fn phone_cards(state: &AppState, pending: &[PendingApproval], now: DateTime<Utc>) -> Vec<PhoneApprovalCard> {
    let mut seen = HashSet::new();
    let mut titles: HashMap<String, Option<String>> = HashMap::new();
    pending
        .iter()
        .filter(|a| !a.is_expired(now) && seen.insert(a.id.clone()))
        .map(|a| {
            let card = state.inbox.approval_card(a);
            let title = titles
                .entry(a.session_id.clone())
                .or_insert_with(|| state.db.get_session(&a.session_id).ok().flatten().map(|s| label(&s.title)))
                .clone();
            let block = approve_block(a);
            PhoneApprovalCard {
                id: a.id.clone(),
                summary: phone_text(&a.action_summary).0,
                risk: a.risk_level.clone(),
                expires_at: a.expires_at.clone(),
                payload_hash: card.payload_hash,
                session: PhoneSession { id: label(&a.session_id), title },
                workspace: a.workspace.as_deref().map(label),
                requested_by: a.requested_by.as_deref().map(label),
                can_approve_here: block.is_none(),
                note: block,
                binding_note: (a.workspace.is_some() && has_head_binding_suffix(&a.action_summary)).then_some(HEAD_BINDING_NOTE),
            }
        })
        .collect()
}

async fn list_handler(caller: PhoneCaller, State(state): State<AppState>) -> Response {
    if !caller.has_scope(DeviceScope::ReadApprovals) {
        return json_error(StatusCode::FORBIDDEN, "This phone cannot see approvals.");
    }
    let cards = phone_cards(&state, &open_approvals(&state), Utc::now());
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
    // Looked up by id directly (no newest-N cap). Expiry is left to
    // `decide_approval_card`, which answers 410 for it.
    let Some(pending) = state.db.get_pending_approval(&id).ok().flatten() else {
        return refuse(StatusCode::NOT_FOUND, "No pending approval has this id. Reload the list. Nothing was decided.");
    };
    // Approve only what the phone could show exactly; checked before the
    // code is tried, so a refusal here never counts as a wrong code.
    if req.decision == "approved" {
        if let Some(why) = approve_block(&pending) {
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
