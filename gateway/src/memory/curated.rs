//! Curated memory + propose-only dreaming + instinct approval (issue #35).
//!
//! - **Persisted in SQLite (`Database`)** with `crate::sandbox::redact_persisted` redaction
//!   (survives daemon restarts; no volatile-only in-memory state).
//! - **Capped provenance notes** (`MAX_CURATED_NOTES = 200`, `MAX_NOTE_BYTES = 1024`) with
//!   explicit `prune_inactive` to reclaim capacity from rejected/quarantined entries.
//! - **Thencée Personal vs Accepted scope with ACL**: `Personal` notes are bound to `owner_id`
//!   and only included for matching owners; `Accepted` notes are shared across the workspace.
//! - **No self-approve**: `decide_proposal` rejects approval when `decided_by == proposed_by`
//!   or when `decided_by` is an automated agent/dreamer identity.
//! - **No re-decide resurrect**: `decide_proposal` only transitions `ProposedDreaming` or
//!   `PendingInstinct`; already-decided (`Approved`, `Rejected`, `Quarantined`) notes fail closed.
//! - **Membrick contradiction lint** + **Leaderboard staleness quarantine**.
//! - **Prompt invariant**: `compile_prompt_memory` ONLY emits `Approved`, non-stale, ACL-permitted
//!   notes and is wired directly into `send_message` and `send_message_stream`.

use crate::db::Database;
use crate::providers::ChatMessage;
use crate::sandbox::redact_persisted;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

pub const MAX_CURATED_NOTES: usize = 200;
pub const MAX_NOTE_BYTES: usize = 1024;
const DB_SETTING_KEY: &str = "curated_memory_notes_v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CuratedScope {
    Personal,
    Accepted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    ProposedDreaming,
    PendingInstinct,
    Approved,
    Quarantined,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryProvenance {
    pub source_session_id: String,
    pub proposed_by: String,
    pub owner_id: String,
    pub rationale: String,
    pub created_at_unix: i64,
    pub last_verified_unix: i64,
    pub ttl_secs: i64,
    pub decided_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuratedMemoryNote {
    pub id: String,
    pub key: String,
    pub content: String,
    pub scope: CuratedScope,
    pub status: MemoryStatus,
    pub provenance: MemoryProvenance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContradictionLintWarning {
    pub key: String,
    pub note_a_id: String,
    pub note_b_id: String,
    pub reason: String,
}

fn load_notes(db: &Database) -> Vec<CuratedMemoryNote> {
    db.get_setting(DB_SETTING_KEY)
        .ok()
        .flatten()
        .and_then(|(v, _)| serde_json::from_value::<Vec<CuratedMemoryNote>>(v).ok())
        .unwrap_or_default()
}

fn save_notes(db: &Database, notes: &[CuratedMemoryNote]) -> Result<()> {
    let val = serde_json::to_value(notes)?;
    db.set_setting(DB_SETTING_KEY, &val, true)?;
    Ok(())
}

fn validate_note_inputs(key: &str, content: &str) -> Result<(String, String)> {
    let k = key.trim().to_string();
    let redacted = redact_persisted(content.trim());
    if k.is_empty() || k.len() > 128 {
        return Err(anyhow!("Memory key must be 1..128 characters"));
    }
    if redacted.is_empty() || redacted.len() > MAX_NOTE_BYTES {
        return Err(anyhow!(
            "Memory content must be 1..{} bytes (got {})",
            MAX_NOTE_BYTES,
            redacted.len()
        ));
    }
    Ok((k, redacted))
}

#[allow(clippy::too_many_arguments)]
fn insert_proposal(
    db: &Database,
    key: &str,
    content: &str,
    scope: CuratedScope,
    status: MemoryStatus,
    source_session_id: &str,
    proposed_by: &str,
    owner_id: &str,
    rationale: &str,
    ttl_secs: i64,
    now_unix: i64,
) -> Result<CuratedMemoryNote> {
    let (k, c) = validate_note_inputs(key, content)?;
    let mut notes = load_notes(db);
    if notes.len() >= MAX_CURATED_NOTES {
        return Err(anyhow!(
            "Curated memory cap ({}) reached; prune rejected/quarantined notes first",
            MAX_CURATED_NOTES
        ));
    }
    let note = CuratedMemoryNote {
        id: Uuid::new_v4().to_string(),
        key: k,
        content: c,
        scope,
        status,
        provenance: MemoryProvenance {
            source_session_id: source_session_id.to_string(),
            proposed_by: proposed_by.trim().to_string(),
            owner_id: owner_id.trim().to_string(),
            rationale: redact_persisted(rationale.trim()),
            created_at_unix: now_unix,
            last_verified_unix: now_unix,
            ttl_secs: ttl_secs.clamp(60, 86_400 * 365),
            decided_by: None,
        },
    };
    notes.push(note.clone());
    save_notes(db, &notes)?;
    Ok(note)
}

#[allow(clippy::too_many_arguments)]
pub fn propose_dreaming_diff(
    db: &Database,
    key: &str,
    proposed_content: &str,
    scope: CuratedScope,
    source_session_id: &str,
    proposed_by: &str,
    owner_id: &str,
    rationale: &str,
    ttl_secs: i64,
    now_unix: i64,
) -> Result<CuratedMemoryNote> {
    insert_proposal(
        db,
        key,
        proposed_content,
        scope,
        MemoryStatus::ProposedDreaming,
        source_session_id,
        proposed_by,
        owner_id,
        rationale,
        ttl_secs,
        now_unix,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn propose_instinct(
    db: &Database,
    key: &str,
    content: &str,
    scope: CuratedScope,
    source_session_id: &str,
    proposed_by: &str,
    owner_id: &str,
    rationale: &str,
    ttl_secs: i64,
    now_unix: i64,
) -> Result<CuratedMemoryNote> {
    insert_proposal(
        db,
        key,
        content,
        scope,
        MemoryStatus::PendingInstinct,
        source_session_id,
        proposed_by,
        owner_id,
        rationale,
        ttl_secs,
        now_unix,
    )
}

/// Explicitly approve or reject a pending proposal.
/// Enforces:
/// - **No self-approve**: proposer or automated agent/dreamer cannot approve.
/// - **No re-decide resurrect**: only `ProposedDreaming` / `PendingInstinct` may be decided.
pub fn decide_proposal(
    db: &Database,
    note_id: &str,
    decided_by: &str,
    approve: bool,
    now_unix: i64,
) -> Result<CuratedMemoryNote> {
    let decider = decided_by.trim();
    if decider.is_empty() {
        return Err(anyhow!("decided_by must not be empty"));
    }
    let mut notes = load_notes(db);
    let note = notes
        .iter_mut()
        .find(|n| n.id == note_id)
        .ok_or_else(|| anyhow!("Curated memory note '{}' not found", note_id))?;

    // No re-decide resurrect
    if !matches!(
        note.status,
        MemoryStatus::ProposedDreaming | MemoryStatus::PendingInstinct
    ) {
        return Err(anyhow!(
            "Curated memory note '{}' is already finalized ({:?}); cannot re-decide or resurrect.",
            note_id,
            note.status
        ));
    }

    // No self-approve
    let decider_lc = decider.to_ascii_lowercase();
    if approve
        && (decider.eq_ignore_ascii_case(&note.provenance.proposed_by)
            || decider_lc.starts_with("agent")
            || decider_lc.starts_with("dream"))
    {
        return Err(anyhow!(
            "Self-approval denied: '{}' cannot approve a proposal authored by '{}'.",
            decider,
            note.provenance.proposed_by
        ));
    }

    note.status = if approve {
        MemoryStatus::Approved
    } else {
        MemoryStatus::Rejected
    };
    note.provenance.decided_by = Some(decider.to_string());
    note.provenance.last_verified_unix = now_unix;
    let updated = note.clone();
    save_notes(db, &notes)?;
    Ok(updated)
}

/// Leaderboard staleness sweep: moves expired Approved notes to Quarantined and persists.
pub fn sweep_stale_memories(db: &Database, now_unix: i64) -> Result<Vec<String>> {
    let mut notes = load_notes(db);
    let mut quarantined = Vec::new();
    for note in notes.iter_mut() {
        if note.status == MemoryStatus::Approved
            && now_unix - note.provenance.last_verified_unix > note.provenance.ttl_secs
        {
            note.status = MemoryStatus::Quarantined;
            quarantined.push(note.id.clone());
        }
    }
    if !quarantined.is_empty() {
        save_notes(db, &notes)?;
    }
    Ok(quarantined)
}

/// Prune `Rejected` and `Quarantined` notes to reclaim capacity under `MAX_CURATED_NOTES`.
pub fn prune_inactive(db: &Database) -> Result<usize> {
    let mut notes = load_notes(db);
    let before = notes.len();
    notes.retain(|n| !matches!(n.status, MemoryStatus::Rejected | MemoryStatus::Quarantined));
    let removed = before.saturating_sub(notes.len());
    if removed > 0 {
        save_notes(db, &notes)?;
    }
    Ok(removed)
}

/// Membrick contradiction lint on Approved notes.
pub fn lint_contradictions(db: &Database) -> Vec<ContradictionLintWarning> {
    let notes = load_notes(db);
    let approved: Vec<&CuratedMemoryNote> = notes
        .iter()
        .filter(|n| n.status == MemoryStatus::Approved)
        .collect();
    let mut by_key: HashMap<&str, Vec<&CuratedMemoryNote>> = HashMap::new();
    for n in &approved {
        by_key.entry(n.key.as_str()).or_default().push(n);
    }
    let mut warnings = Vec::new();
    for (key, group) in by_key {
        for i in 0..group.len() {
            for j in (i + 1)..group.len() {
                let a = group[i];
                let b = group[j];
                if a.content != b.content {
                    let al = a.content.to_ascii_lowercase();
                    let bl = b.content.to_ascii_lowercase();
                    let polarity_clash = (al.contains("always") && bl.contains("never"))
                        || (al.contains("never") && bl.contains("always"));
                    warnings.push(ContradictionLintWarning {
                        key: key.to_string(),
                        note_a_id: a.id.clone(),
                        note_b_id: b.id.clone(),
                        reason: if polarity_clash {
                            "Direct polarity contradiction (always vs never) on same memory key".into()
                        } else {
                            "Multiple divergent approved notes share the same memory key".into()
                        },
                    });
                }
            }
        }
    }
    warnings
}

/// Compile approved, non-stale, ACL-permitted curated memory for prompt injection.
/// Invariant: ProposedDreaming, PendingInstinct, Quarantined, Rejected, and other owners'
/// Personal notes NEVER appear.
pub fn compile_prompt_memory(
    db: &Database,
    caller_owner_id: Option<&str>,
    include_accepted: bool,
    now_unix: i64,
) -> String {
    let notes = load_notes(db);
    let lines: Vec<String> = notes
        .iter()
        .filter(|n| {
            if n.status != MemoryStatus::Approved
                || now_unix - n.provenance.last_verified_unix > n.provenance.ttl_secs
            {
                return false;
            }
            match n.scope {
                CuratedScope::Accepted => include_accepted,
                CuratedScope::Personal => caller_owner_id
                    .map(|owner| owner == n.provenance.owner_id)
                    .unwrap_or(false),
            }
        })
        .map(|n| format!("- [{:?}:{}] {}", n.scope, n.key, n.content))
        .collect();
    lines.join("\n")
}

/// Inject approved curated memory into compiled chat messages when non-empty.
pub fn inject_approved_memory_into_messages(
    db: &Database,
    messages: &mut Vec<ChatMessage>,
    caller_owner_id: Option<&str>,
    now_unix: i64,
) {
    let block = compile_prompt_memory(db, caller_owner_id, true, now_unix);
    if !block.is_empty() {
        messages.insert(
            0,
            ChatMessage {
                role: "system".into(),
                content: format!("[Approved Curated Memory]\n{}", block),
            },
        );
    }
}

pub fn list_all(db: &Database) -> Vec<CuratedMemoryNote> {
    load_notes(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn persisted_curated_memory_enforces_no_self_approve_no_resurrect_acl_and_prune() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let t0 = 1_700_000_000;

        let dream = propose_dreaming_diff(
            &db,
            "deploy_rule",
            "SECRET_UNAPPROVED_DREAM",
            CuratedScope::Accepted,
            "s1",
            "dreamer-bot",
            "alice",
            "dreamed summary",
            3600,
            t0,
        )
        .unwrap();
        let instinct = propose_instinct(
            &db,
            "style_rule",
            "Prefer explicit error types",
            CuratedScope::Personal,
            "s1",
            "agent-1",
            "alice",
            "observed habit",
            3600,
            t0,
        )
        .unwrap();

        // Self-approval / agent approval denied
        assert!(decide_proposal(&db, &dream.id, "dreamer-bot", true, t0 + 1).is_err());
        assert!(decide_proposal(&db, &instinct.id, "agent-2", true, t0 + 1).is_err());

        // Human rejects dream; attempting to resurrect/re-decide fails closed
        decide_proposal(&db, &dream.id, "alice", false, t0 + 2).unwrap();
        assert!(decide_proposal(&db, &dream.id, "alice", true, t0 + 3).is_err());

        // Human approves instinct
        decide_proposal(&db, &instinct.id, "alice", true, t0 + 4).unwrap();

        // ACL: alice sees her Personal note; bob does NOT
        assert!(compile_prompt_memory(&db, Some("alice"), true, t0 + 10)
            .contains("Prefer explicit error types"));
        assert!(!compile_prompt_memory(&db, Some("bob"), true, t0 + 10)
            .contains("Prefer explicit error types"));
        assert!(!compile_prompt_memory(&db, Some("alice"), true, t0 + 10)
            .contains("SECRET_UNAPPROVED_DREAM"));

        // Stale sweep quarantines expired note; prune removes rejected + quarantined
        let q = sweep_stale_memories(&db, t0 + 4000).unwrap();
        assert_eq!(q, vec![instinct.id]);
        assert_eq!(prune_inactive(&db).unwrap(), 2);
        assert!(list_all(&db).is_empty());
    }
}
