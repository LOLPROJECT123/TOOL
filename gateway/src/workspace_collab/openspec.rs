//! OpenSpec-format local change folders: proposal/tasks/approve-before-apply/archive (issue #40).
//!
//! Stores changes purely as local markdown + JSON under `<workspace>/openspec/changes/<id>/`
//! (zero telemetry, zero external services) and enforces fail-closed server-side approval
//! binding + SHA-256 content-integrity verification before apply.

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use anyhow::{anyhow, Result};
use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OpenSpecState {
    Proposed,
    Approved,
    Applied,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenSpecStatus {
    pub change_id: String,
    pub session_id: String,
    pub title: String,
    pub state: OpenSpecState,
    pub content_sha256: String,
    pub approved_content_sha256: Option<String>,
    pub created_at: String,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub applied_at: Option<String>,
    pub archived_at: Option<String>,
    pub telemetry_enabled: bool,
}

fn validate_change_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(anyhow!(
            "Invalid OpenSpec change_id '{}': must be 1..64 ASCII [a-zA-Z0-9_-]",
            raw
        ));
    }
    Ok(trimmed.to_string())
}

fn change_dir(workspace: &Path, change_id: &str) -> PathBuf {
    workspace.join("openspec").join("changes").join(change_id)
}

fn archive_dir(workspace: &Path, change_id: &str) -> PathBuf {
    workspace.join("openspec").join("archive").join(change_id)
}

fn compute_dir_content_sha256(dir: &Path) -> Result<String> {
    let proposal = std::fs::read_to_string(dir.join("proposal.md"))
        .map_err(|e| anyhow!("Missing proposal.md: {}", e))?;
    let tasks = std::fs::read_to_string(dir.join("tasks.md"))
        .map_err(|e| anyhow!("Missing tasks.md: {}", e))?;
    let mut h = Sha256::new();
    h.update(proposal.as_bytes());
    h.update(b"\n---TASKS---\n");
    h.update(tasks.as_bytes());
    Ok(format!("{:x}", h.finalize()))
}

fn approval_summary(change_id: &str, content_sha256: &str) -> String {
    format!("openspec:{}:{}", change_id, content_sha256)
}

pub fn create_change(
    db: &Database,
    workspace: &Path,
    session_id: &str,
    change_id: &str,
    title: &str,
    proposal_md: &str,
    tasks: &[String],
) -> Result<(OpenSpecStatus, String)> {
    let id = validate_change_id(change_id)?;
    let dir = change_dir(workspace, &id);
    if dir.exists() {
        return Err(anyhow!("OpenSpec change '{}' already exists", id));
    }
    std::fs::create_dir_all(&dir)?;

    let proposal_doc = format!("# Proposal: {}\n\n{}\n", title.trim(), proposal_md.trim());
    std::fs::write(dir.join("proposal.md"), proposal_doc)?;

    let tasks_doc = format!(
        "# Tasks: {}\n\n{}\n",
        title.trim(),
        tasks
            .iter()
            .map(|t| format!("- [ ] {}", t.trim()))
            .collect::<Vec<_>>()
            .join("\n")
    );
    std::fs::write(dir.join("tasks.md"), tasks_doc)?;

    let content_sha256 = compute_dir_content_sha256(&dir)?;
    let expires = (Utc::now() + ChronoDuration::hours(24)).to_rfc3339();
    let summary = approval_summary(&id, &content_sha256);
    let (rec, _secret_code_never_returned_to_creator) =
        db.create_pending_approval(session_id, &summary, "high", &expires)?;
    let approval_ticket_id = rec["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    let status = OpenSpecStatus {
        change_id: id,
        session_id: session_id.to_string(),
        title: title.trim().to_string(),
        state: OpenSpecState::Proposed,
        content_sha256,
        approved_content_sha256: None,
        created_at: Utc::now().to_rfc3339(),
        approved_by: None,
        approved_at: None,
        applied_at: None,
        archived_at: None,
        telemetry_enabled: false,
    };
    std::fs::write(
        dir.join("status.json"),
        serde_json::to_string_pretty(&status)?,
    )?;
    Ok((status, approval_ticket_id))
}

fn load_status(dir: &Path) -> Result<OpenSpecStatus> {
    let raw = std::fs::read_to_string(dir.join("status.json"))
        .map_err(|e| anyhow!("Failed to read OpenSpec status.json: {}", e))?;
    Ok(serde_json::from_str(&raw)?)
}

fn save_status(dir: &Path, status: &OpenSpecStatus) -> Result<()> {
    std::fs::write(
        dir.join("status.json"),
        serde_json::to_string_pretty(status)?,
    )?;
    Ok(())
}

/// Server-side approval: verifies a bound `approval_code` via `db.decide_approval` against
/// the current SHA-256 of `proposal.md + tasks.md`.
pub fn approve_change(
    db: &Database,
    workspace: &Path,
    change_id: &str,
    approval_code: &str,
    approver: &str,
) -> Result<OpenSpecStatus> {
    let id = validate_change_id(change_id)?;
    let who = approver.trim();
    if who.is_empty() {
        return Err(anyhow!("Approver must not be empty"));
    }
    let dir = change_dir(workspace, &id);
    let mut status = load_status(&dir)?;
    if status.state != OpenSpecState::Proposed {
        return Err(anyhow!(
            "Change '{}' is in state {:?}, cannot approve",
            id,
            status.state
        ));
    }

    let current_sha = compute_dir_content_sha256(&dir)?;
    if current_sha != status.content_sha256 {
        return Err(anyhow!(
            "OpenSpec change '{}' files were modified after proposal creation; re-propose before approving",
            id
        ));
    }

    let summary = approval_summary(&id, &current_sha);
    let binding = ApprovalBinding {
        session_id: &status.session_id,
        action_summary: &summary,
    };
    match db.decide_approval(approval_code, "approved", who, Some(binding))? {
        ApprovalOutcome::Decided(_) => {}
        ApprovalOutcome::BoundElsewhere(_) => {
            return Err(anyhow!(
                "Approval code is bound to a different OpenSpec change or content hash"
            ));
        }
        ApprovalOutcome::LockedOut { .. } => {
            return Err(anyhow!("Approval code locked out"));
        }
        ApprovalOutcome::NotFound => {
            return Err(anyhow!("Approval code not found or already consumed"));
        }
    }

    status.state = OpenSpecState::Approved;
    status.approved_content_sha256 = Some(current_sha);
    status.approved_by = Some(who.to_string());
    status.approved_at = Some(Utc::now().to_rfc3339());
    save_status(&dir, &status)?;
    Ok(status)
}

/// Fail-closed apply gate: unapproved or post-approval tampered changes CANNOT be applied.
pub fn apply_change(workspace: &Path, change_id: &str) -> Result<OpenSpecStatus> {
    let id = validate_change_id(change_id)?;
    let dir = change_dir(workspace, &id);
    let mut status = load_status(&dir)?;
    if status.state != OpenSpecState::Approved || status.approved_by.is_none() {
        return Err(anyhow!(
            "Cannot apply unapproved OpenSpec change '{}' (current state: {:?})",
            id,
            status.state
        ));
    }
    let current_sha = compute_dir_content_sha256(&dir)?;
    if status.approved_content_sha256.as_deref() != Some(current_sha.as_str()) {
        return Err(anyhow!(
            "Cannot apply OpenSpec change '{}': proposal/tasks modified after approval (SHA-256 mismatch)",
            id
        ));
    }
    status.state = OpenSpecState::Applied;
    status.applied_at = Some(Utc::now().to_rfc3339());
    save_status(&dir, &status)?;
    Ok(status)
}

pub fn archive_change(workspace: &Path, change_id: &str) -> Result<OpenSpecStatus> {
    let id = validate_change_id(change_id)?;
    let src = change_dir(workspace, &id);
    let mut status = load_status(&src)?;
    if status.state != OpenSpecState::Applied {
        return Err(anyhow!(
            "Cannot archive OpenSpec change '{}' before it is applied (state: {:?})",
            id,
            status.state
        ));
    }
    status.state = OpenSpecState::Archived;
    status.archived_at = Some(Utc::now().to_rfc3339());
    save_status(&src, &status)?;

    let dst = archive_dir(workspace, &id);
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&src, &dst)?;
    Ok(status)
}

pub fn list_changes(workspace: &Path) -> Vec<OpenSpecStatus> {
    let mut out = Vec::new();
    for sub in ["changes", "archive"] {
        let root = workspace.join("openspec").join(sub);
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                if let Ok(st) = load_status(&entry.path()) {
                    out.push(st);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn unapproved_or_tampered_openspec_cannot_apply_and_bound_approval_archives_cleanly() {
        let ws = tempdir().unwrap();
        let db = Database::open(&ws.path().join("test.db")).unwrap();
        let sess = db
            .create_session("openspec", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();

        let (created, ticket_id) = create_change(
            &db,
            ws.path(),
            &sess.id,
            "add-local-cache",
            "Add Local Cache",
            "Store parsed metadata locally.",
            &["Implement cache".into(), "Add unit test".into()],
        )
        .unwrap();
        assert_eq!(created.state, OpenSpecState::Proposed);
        assert!(!created.telemetry_enabled);
        assert!(!ticket_id.is_empty());

        // Owner reads the secret approval code strictly from the owner inbox
        let approvals = db.list_approvals().unwrap();
        let code = approvals[0]["code"].as_str().unwrap().to_string();
        assert_ne!(ticket_id, code);

        // Unapproved cannot apply
        assert!(apply_change(ws.path(), "add-local-cache").is_err());

        // Fake approval code rejected
        assert!(approve_change(&db, ws.path(), "add-local-cache", "FAKE-CODE", "owner").is_err());

        // Real bound approval succeeds
        let approved = approve_change(&db, ws.path(), "add-local-cache", &code, "owner").unwrap();
        assert_eq!(approved.state, OpenSpecState::Approved);

        // Tampering with tasks.md after approval blocks apply (SHA-256 mismatch)
        let tasks_path = ws.path().join("openspec/changes/add-local-cache/tasks.md");
        let orig_tasks = std::fs::read_to_string(&tasks_path).unwrap();
        std::fs::write(&tasks_path, format!("{}\n- [ ] sneaky backdoor\n", orig_tasks)).unwrap();
        let tamper_err = apply_change(ws.path(), "add-local-cache").unwrap_err();
        assert!(tamper_err.to_string().contains("SHA-256 mismatch"));

        // Restore original approved tasks -> Apply -> Archive succeeds
        std::fs::write(&tasks_path, orig_tasks).unwrap();
        let applied = apply_change(ws.path(), "add-local-cache").unwrap();
        assert_eq!(applied.state, OpenSpecState::Applied);
        let archived = archive_change(ws.path(), "add-local-cache").unwrap();
        assert_eq!(archived.state, OpenSpecState::Archived);
        assert!(ws.path().join("openspec/archive/add-local-cache/proposal.md").exists());
    }
}
