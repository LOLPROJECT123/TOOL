//! OpenSpec-format local change folders: proposal/tasks/approve-before-apply/archive (issue #40).
//!
//! Stores changes purely as local markdown + JSON under `<workspace>/openspec/changes/<id>/`
//! (zero telemetry, zero external services) and enforces fail-closed approve-before-apply.

use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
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
    pub title: String,
    pub state: OpenSpecState,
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

pub fn create_change(
    workspace: &Path,
    change_id: &str,
    title: &str,
    proposal_md: &str,
    tasks: &[String],
) -> Result<OpenSpecStatus> {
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

    let status = OpenSpecStatus {
        change_id: id,
        title: title.trim().to_string(),
        state: OpenSpecState::Proposed,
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
    Ok(status)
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

pub fn approve_change(workspace: &Path, change_id: &str, approver: &str) -> Result<OpenSpecStatus> {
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
    status.state = OpenSpecState::Approved;
    status.approved_by = Some(who.to_string());
    status.approved_at = Some(Utc::now().to_rfc3339());
    save_status(&dir, &status)?;
    Ok(status)
}

/// Fail-closed apply gate: unapproved changes CANNOT be applied.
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
    fn unapproved_openspec_change_cannot_apply_and_full_lifecycle_archives_cleanly() {
        let ws = tempdir().unwrap();

        let created = create_change(
            ws.path(),
            "add-local-cache",
            "Add Local Cache",
            "Store parsed metadata locally.",
            &["Implement cache".into(), "Add unit test".into()],
        )
        .unwrap();
        assert_eq!(created.state, OpenSpecState::Proposed);
        assert!(!created.telemetry_enabled);
        assert!(ws.path().join("openspec/changes/add-local-cache/proposal.md").exists());
        assert!(ws.path().join("openspec/changes/add-local-cache/tasks.md").exists());

        // Unapproved cannot apply (fail-closed)
        let err = apply_change(ws.path(), "add-local-cache").unwrap_err();
        assert!(err.to_string().contains("unapproved"));

        // Path traversal rejected
        assert!(create_change(ws.path(), "../escape", "Bad", "Bad", &[]).is_err());

        // Approve -> Apply -> Archive succeeds
        let approved = approve_change(ws.path(), "add-local-cache", "owner").unwrap();
        assert_eq!(approved.state, OpenSpecState::Approved);
        let applied = apply_change(ws.path(), "add-local-cache").unwrap();
        assert_eq!(applied.state, OpenSpecState::Applied);
        let archived = archive_change(ws.path(), "add-local-cache").unwrap();
        assert_eq!(archived.state, OpenSpecState::Archived);
        assert!(ws.path().join("openspec/archive/add-local-cache/proposal.md").exists());
        assert!(!ws.path().join("openspec/changes/add-local-cache").exists());
    }
}
