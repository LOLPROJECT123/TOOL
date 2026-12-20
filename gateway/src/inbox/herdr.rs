//! Addenda 5–6 inbox extensions for #54:
//! - **Herdr unified sidebar**: classifies active sessions into `blocked` / `working` / `idle`.
//! - **limen `needs_owner` flag**: marks blocked sessions requiring owner action.
//! - **Synara ambient inbox exact-hash approvals**: verifies both `db.decide_approval` binding
//!   AND exact `SHA-256(session_id + "\n" + action_summary)` before deciding.
//! - **MonoCode phone approvals**: routes mobile approval submissions through the exact-hash
//!   approval verifier with `monocode:<device_id>` attribution.

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use crate::inbox::InboxState;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HerdrLane {
    Blocked,
    Working,
    Idle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HerdrSidebarEntry {
    pub session_id: String,
    pub title: String,
    pub lane: HerdrLane,
    /// limen `needs_owner` indicator (true iff lane == Blocked).
    pub needs_owner: bool,
    pub open_cards: usize,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HerdrSidebarSnapshot {
    pub blocked: Vec<HerdrSidebarEntry>,
    pub working: Vec<HerdrSidebarEntry>,
    pub idle: Vec<HerdrSidebarEntry>,
    pub needs_owner_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExactHashApprovalReq {
    pub session_id: String,
    pub action_summary: String,
    /// Exact 64-char hex SHA-256 of `format!("{}\n{}", session_id, action_summary)`.
    pub expected_action_sha256: String,
    pub approval_code: String,
    pub decision: String, // approved | denied
    /// Optional MonoCode phone device ID (when approved from mobile).
    pub monocode_device_id: Option<String>,
    pub approver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExactHashApprovalResult {
    pub decided: bool,
    pub decision: String,
    pub decided_by: String,
    pub verified_action_sha256: String,
}

pub fn compute_exact_action_sha256(session_id: &str, action_summary: &str) -> String {
    let mut h = Sha256::new();
    h.update(session_id.as_bytes());
    h.update(b"\n");
    h.update(action_summary.as_bytes());
    format!("{:x}", h.finalize())
}

/// Build the unified Herdr `blocked` / `working` / `idle` sidebar view with limen `needs_owner`.
pub fn build_herdr_sidebar(db: &Database, inbox: &InboxState) -> HerdrSidebarSnapshot {
    let snap = inbox.snapshot(db);
    let mut blocked_sessions: HashSet<String> = HashSet::new();
    let mut card_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for card in &snap.needs_you {
        if card.status == "open" {
            blocked_sessions.insert(card.session_id.clone());
            *card_counts.entry(card.session_id.clone()).or_insert(0) += 1;
        }
    }
    if let Ok(approvals) = db.list_approvals() {
        for a in approvals {
            if a["status"].as_str() == Some("pending") {
                if let Some(sid) = a["session_id"].as_str() {
                    blocked_sessions.insert(sid.to_string());
                    *card_counts.entry(sid.to_string()).or_insert(0) += 1;
                }
            }
        }
    }

    let mut blocked = Vec::new();
    let mut working = Vec::new();
    let mut idle = Vec::new();

    if let Ok(sessions) = db.list_sessions() {
        for s in sessions {
            let open_cards = *card_counts.get(&s.id).unwrap_or(&0);
            if blocked_sessions.contains(&s.id) {
                blocked.push(HerdrSidebarEntry {
                    session_id: s.id,
                    title: s.title,
                    lane: HerdrLane::Blocked,
                    needs_owner: true,
                    open_cards,
                    status: s.status,
                });
            } else if s.status == "running" {
                working.push(HerdrSidebarEntry {
                    session_id: s.id,
                    title: s.title,
                    lane: HerdrLane::Working,
                    needs_owner: false,
                    open_cards: 0,
                    status: s.status,
                });
            } else {
                idle.push(HerdrSidebarEntry {
                    session_id: s.id,
                    title: s.title,
                    lane: HerdrLane::Idle,
                    needs_owner: false,
                    open_cards: 0,
                    status: s.status,
                });
            }
        }
    }

    let needs_owner_count = blocked.len();
    HerdrSidebarSnapshot {
        blocked,
        working,
        idle,
        needs_owner_count,
    }
}

/// Synara exact-hash + MonoCode phone approval verifier (fail-closed).
pub fn decide_exact_hash_approval(
    db: &Database,
    req: &ExactHashApprovalReq,
) -> Result<ExactHashApprovalResult> {
    let decision = match req.decision.as_str() {
        "approved" | "denied" => req.decision.as_str(),
        other => return Err(anyhow!("Invalid decision '{}': expected approved|denied", other)),
    };
    let actual_sha = compute_exact_action_sha256(&req.session_id, &req.action_summary);
    if !actual_sha.eq_ignore_ascii_case(req.expected_action_sha256.trim()) {
        return Err(anyhow!(
            "Exact-hash mismatch: approval payload does not match expected_action_sha256."
        ));
    }

    let decided_by = if let Some(ref dev) = req.monocode_device_id {
        let trimmed = dev.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("monocode_device_id must not be empty when provided"));
        }
        format!("monocode:{}", trimmed)
    } else {
        req.approver
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("owner")
            .to_string()
    };

    let binding = ApprovalBinding {
        session_id: &req.session_id,
        action_summary: &req.action_summary,
    };
    match db.decide_approval(&req.approval_code, decision, &decided_by, Some(binding))? {
        ApprovalOutcome::Decided(_) => Ok(ExactHashApprovalResult {
            decided: true,
            decision: decision.into(),
            decided_by,
            verified_action_sha256: actual_sha,
        }),
        ApprovalOutcome::BoundElsewhere(_) => Err(anyhow!(
            "Approval code is bound to a different session or action."
        )),
        ApprovalOutcome::LockedOut { .. } => Err(anyhow!("Approval code locked out.")),
        ApprovalOutcome::NotFound => Err(anyhow!("Approval code not found or already consumed.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::tempdir;

    #[test]
    fn herdr_sidebar_classifies_lanes_and_synara_monocode_enforces_exact_hash() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let inbox = InboxState::open(&dir.path().join("test.db"), "test-token").unwrap();

        let s_blocked = db
            .create_session("Blocked job", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();
        let s_working = db
            .create_session("Running job", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();
        db.update_session_status(&s_working.id, "running").unwrap();
        let s_idle = db
            .create_session("Idle job", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();

        let expires = (Utc::now() + ChronoDuration::minutes(5)).to_rfc3339();
        let (_rec, code) = db
            .create_pending_approval(&s_blocked.id, "deploy production", "high", &expires)
            .unwrap();

        // 1. Herdr sidebar groups into blocked (needs_owner=true), working, idle
        let sidebar = build_herdr_sidebar(&db, &inbox);
        assert_eq!(sidebar.needs_owner_count, 1);
        assert_eq!(sidebar.blocked[0].session_id, s_blocked.id);
        assert!(sidebar.blocked[0].needs_owner);
        assert_eq!(sidebar.working[0].session_id, s_working.id);
        assert_eq!(sidebar.idle[0].session_id, s_idle.id);

        // 2. Synara exact-hash rejects mismatched hash
        assert!(decide_exact_hash_approval(
            &db,
            &ExactHashApprovalReq {
                session_id: s_blocked.id.clone(),
                action_summary: "deploy production".into(),
                expected_action_sha256: "0".repeat(64),
                approval_code: code.clone(),
                decision: "approved".into(),
                monocode_device_id: Some("iphone-16".into()),
                approver: None,
            }
        )
        .is_err());

        // 3. Exact hash + MonoCode device succeeds and clears blocked lane
        let exact_sha = compute_exact_action_sha256(&s_blocked.id, "deploy production");
        let res = decide_exact_hash_approval(
            &db,
            &ExactHashApprovalReq {
                session_id: s_blocked.id.clone(),
                action_summary: "deploy production".into(),
                expected_action_sha256: exact_sha,
                approval_code: code,
                decision: "approved".into(),
                monocode_device_id: Some("iphone-16".into()),
                approver: None,
            },
        )
        .unwrap();
        assert!(res.decided);
        assert_eq!(res.decided_by, "monocode:iphone-16");
        assert_eq!(build_herdr_sidebar(&db, &inbox).needs_owner_count, 0);
    }
}
