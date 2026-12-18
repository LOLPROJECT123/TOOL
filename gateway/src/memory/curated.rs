//! Curated memory + propose-only dreaming + instinct approval (issue #35).
//!
//! - **Capped provenance notes** (`MAX_CURATED_NOTES = 200`, `MAX_NOTE_BYTES = 1024`).
//! - **Thencée personal vs accepted memory**: distinguishes `MemoryScope::Personal` from
//!   `MemoryScope::Accepted` (team/repo-shared).
//! - **Propose-only dreaming diffs**: `propose_dreaming_diff` creates a `ProposedDreaming`
//!   record and NEVER auto-applies; requires explicit `decide_proposal(..., true)`.
//! - **Instinct approval**: `propose_instinct` starts as `PendingInstinct` and never enters
//!   prompts until explicitly approved.
//! - **Membrick contradiction lint**: `lint_contradictions` flags conflicting active notes
//!   sharing a key or contradicting polarity (`always` vs `never`).
//! - **Leaderboard staleness & quarantine**: `sweep_stale_memories` quarantines notes whose
//!   `ttl_secs` elapsed without re-verification; quarantined notes are excluded from prompts.
//! - **Invariant**: `compile_prompt_memory` ONLY includes `MemoryStatus::Approved` non-stale notes.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

pub const MAX_CURATED_NOTES: usize = 200;
pub const MAX_NOTE_BYTES: usize = 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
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
    pub scope: MemoryScope,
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

#[derive(Clone, Default)]
pub struct CuratedMemoryStore {
    notes: Arc<Mutex<Vec<CuratedMemoryNote>>>,
}

static GLOBAL_CURATED_MEMORY: OnceLock<CuratedMemoryStore> = OnceLock::new();

pub fn global_curated_memory() -> &'static CuratedMemoryStore {
    GLOBAL_CURATED_MEMORY.get_or_init(CuratedMemoryStore::default)
}

fn validate_note_inputs(key: &str, content: &str) -> Result<(String, String)> {
    let k = key.trim().to_string();
    let c = content.trim().to_string();
    if k.is_empty() || k.len() > 128 {
        return Err(anyhow!("Memory key must be 1..128 characters"));
    }
    if c.is_empty() || c.len() > MAX_NOTE_BYTES {
        return Err(anyhow!(
            "Memory content must be 1..{} bytes (got {})",
            MAX_NOTE_BYTES,
            c.len()
        ));
    }
    Ok((k, c))
}

impl CuratedMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert_proposal(
        &self,
        key: &str,
        content: &str,
        scope: MemoryScope,
        status: MemoryStatus,
        source_session_id: &str,
        rationale: &str,
        ttl_secs: i64,
        now_unix: i64,
    ) -> Result<CuratedMemoryNote> {
        let (k, c) = validate_note_inputs(key, content)?;
        let mut guard = self.notes.lock().unwrap();
        if guard.len() >= MAX_CURATED_NOTES {
            return Err(anyhow!(
                "Curated memory cap ({}) reached; prune or reject old notes first",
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
                rationale: rationale.to_string(),
                created_at_unix: now_unix,
                last_verified_unix: now_unix,
                ttl_secs: ttl_secs.clamp(60, 86_400 * 365),
                decided_by: None,
            },
        };
        guard.push(note.clone());
        Ok(note)
    }

    /// Propose-only dreaming diff: NEVER auto-applies to Approved memory.
    pub fn propose_dreaming_diff(
        &self,
        key: &str,
        proposed_content: &str,
        scope: MemoryScope,
        source_session_id: &str,
        rationale: &str,
        ttl_secs: i64,
        now_unix: i64,
    ) -> Result<CuratedMemoryNote> {
        self.insert_proposal(
            key,
            proposed_content,
            scope,
            MemoryStatus::ProposedDreaming,
            source_session_id,
            rationale,
            ttl_secs,
            now_unix,
        )
    }

    /// Propose a learned instinct: requires explicit approval before prompt inclusion.
    pub fn propose_instinct(
        &self,
        key: &str,
        content: &str,
        scope: MemoryScope,
        source_session_id: &str,
        rationale: &str,
        ttl_secs: i64,
        now_unix: i64,
    ) -> Result<CuratedMemoryNote> {
        self.insert_proposal(
            key,
            content,
            scope,
            MemoryStatus::PendingInstinct,
            source_session_id,
            rationale,
            ttl_secs,
            now_unix,
        )
    }

    /// Explicitly approve or reject a dreaming diff or pending instinct.
    pub fn decide_proposal(
        &self,
        note_id: &str,
        decided_by: &str,
        approve: bool,
        now_unix: i64,
    ) -> Result<CuratedMemoryNote> {
        let mut guard = self.notes.lock().unwrap();
        let note = guard
            .iter_mut()
            .find(|n| n.id == note_id)
            .ok_or_else(|| anyhow!("Curated memory note '{}' not found", note_id))?;
        note.status = if approve {
            MemoryStatus::Approved
        } else {
            MemoryStatus::Rejected
        };
        note.provenance.decided_by = Some(decided_by.to_string());
        note.provenance.last_verified_unix = now_unix;
        Ok(note.clone())
    }

    /// Leaderboard staleness sweep: moves expired Approved notes to Quarantined.
    pub fn sweep_stale_memories(&self, now_unix: i64) -> Vec<String> {
        let mut guard = self.notes.lock().unwrap();
        let mut quarantined = Vec::new();
        for note in guard.iter_mut() {
            if note.status == MemoryStatus::Approved
                && now_unix - note.provenance.last_verified_unix > note.provenance.ttl_secs
            {
                note.status = MemoryStatus::Quarantined;
                quarantined.push(note.id.clone());
            }
        }
        quarantined
    }

    /// Membrick contradiction lint: flags conflicting Approved notes on the same key
    /// or opposing polarity (`always` vs `never`).
    pub fn lint_contradictions(&self) -> Vec<ContradictionLintWarning> {
        let guard = self.notes.lock().unwrap();
        let approved: Vec<&CuratedMemoryNote> = guard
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

    /// Compile approved, non-stale curated memory for prompt injection.
    /// Invariant: ProposedDreaming, PendingInstinct, Quarantined, and Rejected notes NEVER appear.
    pub fn compile_prompt_memory(
        &self,
        scope_filter: Option<MemoryScope>,
        now_unix: i64,
    ) -> String {
        let guard = self.notes.lock().unwrap();
        let lines: Vec<String> = guard
            .iter()
            .filter(|n| {
                n.status == MemoryStatus::Approved
                    && now_unix - n.provenance.last_verified_unix <= n.provenance.ttl_secs
                    && scope_filter.as_ref().map(|s| s == &n.scope).unwrap_or(true)
            })
            .map(|n| format!("- [{:?}:{}] {}", n.scope, n.key, n.content))
            .collect();
        lines.join("\n")
    }

    pub fn list_all(&self) -> Vec<CuratedMemoryNote> {
        self.notes.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unapproved_dreaming_instinct_and_quarantined_notes_never_appear_in_prompt() {
        let store = CuratedMemoryStore::new();
        let t0 = 1_700_000_000;

        let dream = store
            .propose_dreaming_diff(
                "deploy_rule",
                "SECRET_UNAPPROVED_DREAM",
                MemoryScope::Accepted,
                "s1",
                "dreamed summary",
                3600,
                t0,
            )
            .unwrap();
        let instinct = store
            .propose_instinct(
                "style_rule",
                "SECRET_UNAPPROVED_INSTINCT",
                MemoryScope::Personal,
                "s1",
                "observed habit",
                3600,
                t0,
            )
            .unwrap();

        // Neither unapproved note may appear in prompt
        let prompt_before = store.compile_prompt_memory(None, t0 + 10);
        assert!(!prompt_before.contains("SECRET_UNAPPROVED_DREAM"));
        assert!(!prompt_before.contains("SECRET_UNAPPROVED_INSTINCT"));

        // Approve only the instinct; dreaming diff remains excluded
        store.decide_proposal(&instinct.id, "user", true, t0 + 10).unwrap();
        let prompt_after = store.compile_prompt_memory(None, t0 + 20);
        assert!(prompt_after.contains("SECRET_UNAPPROVED_INSTINCT"));
        assert!(!prompt_after.contains("SECRET_UNAPPROVED_DREAM"));

        // Rejecting the dream keeps it excluded
        store.decide_proposal(&dream.id, "user", false, t0 + 20).unwrap();
        assert!(!store
            .compile_prompt_memory(None, t0 + 25)
            .contains("SECRET_UNAPPROVED_DREAM"));

        // After TTL expires, sweep quarantines stale note and excludes it from prompt
        let quarantined = store.sweep_stale_memories(t0 + 4000);
        assert_eq!(quarantined, vec![instinct.id]);
        assert!(!store
            .compile_prompt_memory(None, t0 + 4000)
            .contains("SECRET_UNAPPROVED_INSTINCT"));
    }

    #[test]
    fn membrick_contradiction_lint_and_personal_vs_accepted_scope_work() {
        let store = CuratedMemoryStore::new();
        let t0 = 1_700_000_000;

        let n1 = store
            .propose_instinct(
                "formatting",
                "Always run rustfmt before commit",
                MemoryScope::Accepted,
                "s1",
                "repo rule",
                3600,
                t0,
            )
            .unwrap();
        let n2 = store
            .propose_instinct(
                "formatting",
                "Never run rustfmt automatically",
                MemoryScope::Personal,
                "s2",
                "personal pref",
                3600,
                t0,
            )
            .unwrap();
        store.decide_proposal(&n1.id, "user", true, t0).unwrap();
        store.decide_proposal(&n2.id, "user", true, t0).unwrap();

        let warnings = store.lint_contradictions();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].reason.contains("polarity"));

        // Scope filter separates Personal vs Accepted
        let personal_only = store.compile_prompt_memory(Some(MemoryScope::Personal), t0 + 1);
        assert!(personal_only.contains("Never run rustfmt"));
        assert!(!personal_only.contains("Always run rustfmt"));
    }
}
