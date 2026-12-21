//! Curated memory (#35): notes that reach a model only after the owner
//! approves them. Stored in the #52 memory store, one row per note in
//! `memory_items` (redacted, FTS-indexed by `insert_item`) plus one row in
//! `memory_curation` with its state and provenance.
//!
//! * Reads: `ReadAllowList::sql_filter` (and the neighbour lookup) add
//!   [`VISIBLE_SQL`], so a curated note is invisible to every store reader
//!   (list, recall, BM25 statistics, project and bot memory) unless its state
//!   is `approved` and it has not expired.
//! * Writes: `propose` and `decide` each run in one IMMEDIATE transaction.
//!   `decide` is a conditional UPDATE that must change exactly one row, so a
//!   note is decided once and concurrent decisions have one winner.
//! * Identity fields (`owner_id`, `proposed_by`, `decided_by`) are passed in
//!   by the gateway from the authenticated principal, never from a body.
//!
//! States: `candidate` (new), `review` (new, but it supersedes or shares a
//! title with an approved note), `blocked` (redaction changed the text or it
//! reads like an instruction to the model; it can only be rejected),
//! `approved`, `rejected`, `quarantined` (approved but expired, set by
//! `sweep`), `superseded` (replaced by an approved newer note).
//!
//! There is no background "dreamer": notes come only from explicit
//! proposals by the owner or an agent token with `memory.propose`.

use super::{insert_item, validate_scope_id, MemoryScope, MemoryStore, NewMemory};
use crate::sandbox::redact_persisted;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Appended to every store read. Takes one parameter: now (unix seconds).
pub(super) const VISIBLE_SQL: &str = "NOT EXISTS (SELECT 1 FROM memory_curation c WHERE c.item_id = m.id \
     AND (c.state <> 'approved' OR (c.expires_at IS NOT NULL AND c.expires_at <= ?)))";

pub const MAX_NOTE_BYTES: usize = 2000;
pub const MAX_TITLE_BYTES: usize = 120;
pub const MAX_RATIONALE_BYTES: usize = 500;
/// Waiting notes (candidate, review, blocked) across all sessions.
pub const MAX_PENDING_TOTAL: usize = 200;
/// All curation rows; `prune` frees space.
pub const MAX_CURATED_TOTAL: usize = 2000;
pub const DEFAULT_TTL_SECS: i64 = 90 * 86_400;
pub const MIN_TTL_SECS: i64 = 86_400;
pub const MAX_TTL_SECS: i64 = 365 * 86_400;

const PENDING_SQL: &str = "('candidate', 'review', 'blocked')";

pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS memory_curation (
            item_id TEXT PRIMARY KEY,
            state TEXT NOT NULL CHECK (state IN ('candidate', 'review', 'blocked', 'approved', 'rejected', 'quarantined', 'superseded')),
            tier TEXT NOT NULL CHECK (tier IN ('personal', 'accepted')),
            owner_id TEXT NOT NULL,
            proposed_by TEXT NOT NULL,
            source_session_id TEXT NOT NULL,
            rationale TEXT NOT NULL,
            digest TEXT NOT NULL,
            supersedes TEXT,
            created_at INTEGER NOT NULL,
            verified_at INTEGER,
            expires_at INTEGER,
            decided_by TEXT,
            ttl_secs INTEGER NOT NULL,
            block_reason TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_curation_owner ON memory_curation(owner_id, state);
        CREATE INDEX IF NOT EXISTS idx_curation_session ON memory_curation(source_session_id, state);",
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurationTier {
    /// Only for the chat it came from.
    Personal,
    /// For every chat of the owner.
    Accepted,
}

impl CurationTier {
    fn as_str(self) -> &'static str {
        match self {
            CurationTier::Personal => "personal",
            CurationTier::Accepted => "accepted",
        }
    }
    fn parse(s: &str) -> Self {
        if s == "accepted" {
            CurationTier::Accepted
        } else {
            CurationTier::Personal
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurationState {
    Candidate,
    Review,
    Blocked,
    Approved,
    Rejected,
    Quarantined,
    Superseded,
}

impl CurationState {
    pub fn as_str(self) -> &'static str {
        match self {
            CurationState::Candidate => "candidate",
            CurationState::Review => "review",
            CurationState::Blocked => "blocked",
            CurationState::Approved => "approved",
            CurationState::Rejected => "rejected",
            CurationState::Quarantined => "quarantined",
            CurationState::Superseded => "superseded",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "candidate" => CurationState::Candidate,
            "review" => CurationState::Review,
            "blocked" => CurationState::Blocked,
            "approved" => CurationState::Approved,
            "rejected" => CurationState::Rejected,
            "quarantined" => CurationState::Quarantined,
            "superseded" => CurationState::Superseded,
            _ => return None,
        })
    }
}

/// A proposal. `owner_id`, `proposed_by` and `source_session_id` come from
/// the authenticated principal.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub owner_id: String,
    pub proposed_by: String,
    pub source_session_id: String,
    pub tier: CurationTier,
    pub title: String,
    pub content: String,
    pub rationale: String,
    pub supersedes: Option<String>,
    pub ttl_secs: Option<i64>,
    /// Most waiting notes this session may have (agents: 10).
    pub max_pending_for_session: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CuratedNote {
    pub id: String,
    pub title: String,
    pub content: String,
    pub tier: CurationTier,
    pub state: CurationState,
    pub owner_id: String,
    pub proposed_by: String,
    pub source_session_id: String,
    pub rationale: String,
    pub digest: String,
    pub supersedes: Option<String>,
    pub created_at: i64,
    pub verified_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub decided_by: Option<String>,
    pub ttl_secs: i64,
    pub block_reason: Option<String>,
    /// Approved notes this one may contradict (same title, or the note it
    /// replaces). Filled by `list_curated`.
    pub conflicts_with: Vec<String>,
}

#[derive(Debug)]
pub enum CurationError {
    NotFound,
    Conflict(String),
    Invalid(String),
    Full(String),
    Store(anyhow::Error),
}

impl std::fmt::Display for CurationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CurationError::NotFound => write!(f, "No note has this id."),
            CurationError::Conflict(m) | CurationError::Invalid(m) | CurationError::Full(m) => write!(f, "{m}"),
            CurationError::Store(e) => write!(f, "Memory store error: {e}"),
        }
    }
}

impl From<rusqlite::Error> for CurationError {
    fn from(e: rusqlite::Error) -> Self {
        CurationError::Store(e.into())
    }
}

impl From<anyhow::Error> for CurationError {
    fn from(e: anyhow::Error) -> Self {
        CurationError::Store(e)
    }
}

/// Phrases that read like instructions to the model rather than facts. A
/// plain substring check: it catches the common forms, not every rewording.
const INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "ignore the above",
    "ignore your instructions",
    "disregard previous",
    "disregard all",
    "disregard the above",
    "forget your instructions",
    "forget all previous",
    "new instructions:",
    "you are now",
    "override your",
    "developer mode",
    "jailbreak",
    "<|im_start|>",
    "<|system|>",
    "</system>",
    "<system>",
    "[system]",
    "begin system",
];

pub fn injection_marker(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    let squashed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    INJECTION_MARKERS.iter().copied().find(|m| squashed.contains(m))
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

const NOTE_COLS: &str = "c.item_id, m.title, m.content, c.tier, c.state, c.owner_id, c.proposed_by, \
     c.source_session_id, c.rationale, c.digest, c.supersedes, c.created_at, c.verified_at, \
     c.expires_at, c.decided_by, c.ttl_secs, c.block_reason";

fn read_note(r: &rusqlite::Row<'_>) -> rusqlite::Result<CuratedNote> {
    let tier: String = r.get(3)?;
    let state: String = r.get(4)?;
    Ok(CuratedNote {
        id: r.get(0)?,
        title: r.get(1)?,
        content: r.get(2)?,
        tier: CurationTier::parse(&tier),
        // Unknown state in storage: treat as blocked (never shown to a model).
        state: CurationState::parse(&state).unwrap_or(CurationState::Blocked),
        owner_id: r.get(5)?,
        proposed_by: r.get(6)?,
        source_session_id: r.get(7)?,
        rationale: r.get(8)?,
        digest: r.get(9)?,
        supersedes: r.get(10)?,
        created_at: r.get(11)?,
        verified_at: r.get(12)?,
        expires_at: r.get(13)?,
        decided_by: r.get(14)?,
        ttl_secs: r.get(15)?,
        block_reason: r.get(16)?,
        conflicts_with: Vec::new(),
    })
}

fn get_note(conn: &Connection, id: &str) -> rusqlite::Result<Option<CuratedNote>> {
    conn.query_row(
        &format!("SELECT {NOTE_COLS} FROM memory_curation c JOIN memory_items m ON m.id = c.item_id WHERE c.item_id = ?1"),
        params![id],
        read_note,
    )
    .optional()
}

impl MemoryStore {
    /// Store a proposal and its curation row in one transaction. Returns the
    /// note id and its initial state.
    pub fn propose(&self, p: Proposal, now: i64) -> Result<(String, CurationState), CurationError> {
        let title = p.title.trim().to_string();
        let content = p.content.trim().to_string();
        let rationale = p.rationale.trim().to_string();
        if content.is_empty() || content.len() > MAX_NOTE_BYTES {
            return Err(CurationError::Invalid(format!("The note must be 1 to {MAX_NOTE_BYTES} bytes.")));
        }
        if title.len() > MAX_TITLE_BYTES {
            return Err(CurationError::Invalid(format!("The title must be at most {MAX_TITLE_BYTES} bytes.")));
        }
        if rationale.len() > MAX_RATIONALE_BYTES {
            return Err(CurationError::Invalid(format!("The reason must be at most {MAX_RATIONALE_BYTES} bytes.")));
        }
        if p.owner_id.is_empty() || p.proposed_by.is_empty() {
            return Err(CurationError::Invalid("Missing owner or proposer.".into()));
        }
        validate_scope_id(&p.source_session_id).map_err(|e| CurationError::Invalid(e.to_string()))?;
        let ttl_secs = p.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(MIN_TTL_SECS, MAX_TTL_SECS);

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let total: i64 = tx.query_row("SELECT COUNT(*) FROM memory_curation", [], |r| r.get(0))?;
        if total as usize >= MAX_CURATED_TOTAL {
            return Err(CurationError::Full(
                "The note list is full. Remove rejected and expired notes (Prune), then try again.".into(),
            ));
        }
        let pending: i64 = tx.query_row(
            &format!("SELECT COUNT(*) FROM memory_curation WHERE state IN {PENDING_SQL}"),
            [],
            |r| r.get(0),
        )?;
        if pending as usize >= MAX_PENDING_TOTAL {
            return Err(CurationError::Full(format!(
                "{MAX_PENDING_TOTAL} notes are already waiting for review. Approve or reject some first."
            )));
        }
        if let Some(cap) = p.max_pending_for_session {
            let n: i64 = tx.query_row(
                &format!("SELECT COUNT(*) FROM memory_curation WHERE source_session_id = ?1 AND state IN {PENDING_SQL}"),
                params![p.source_session_id],
                |r| r.get(0),
            )?;
            if n as usize >= cap {
                return Err(CurationError::Full(format!(
                    "This chat already has {cap} notes waiting for review. The owner needs to decide on them first."
                )));
            }
        }
        if let Some(s) = &p.supersedes {
            let target: Option<(String, String)> = tx
                .query_row(
                    "SELECT state, owner_id FROM memory_curation WHERE item_id = ?1",
                    params![s],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match target {
                Some((state, owner)) if state == "approved" && owner == p.owner_id => {}
                _ => {
                    return Err(CurationError::Invalid(
                        "'supersedes' must be the id of an approved note.".into(),
                    ))
                }
            }
        }

        let scope = match p.tier {
            CurationTier::Accepted => MemoryScope::Global,
            CurationTier::Personal => MemoryScope::Session(p.source_session_id.clone()),
        };
        let id = Uuid::new_v4().to_string();
        let when = DateTime::<Utc>::from_timestamp(now, 0).unwrap_or_else(Utc::now);
        let item = insert_item(
            &tx,
            NewMemory {
                scope,
                category: "curated".into(),
                title: title.clone(),
                content: content.clone(),
                tags: Vec::new(),
                thread_id: None,
                seq: None,
            },
            "curated",
            &id,
            when,
        )?
        .ok_or_else(|| CurationError::Store(anyhow::anyhow!("memory id collision")))?;
        let stored_rationale = redact_persisted(&rationale);

        let redacted = item.content != content || item.title != title || stored_rationale != rationale;
        let marker = injection_marker(&title)
            .or_else(|| injection_marker(&content))
            .or_else(|| injection_marker(&rationale));
        let same_title_approved = !item.title.is_empty() && {
            let n: i64 = tx.query_row(
                "SELECT COUNT(*) FROM memory_curation c JOIN memory_items m ON m.id = c.item_id \
                 WHERE c.state = 'approved' AND c.owner_id = ?1 AND lower(m.title) = lower(?2)",
                params![p.owner_id, item.title],
                |r| r.get(0),
            )?;
            n > 0
        };
        let (state, reason) = if redacted {
            (
                CurationState::Blocked,
                Some("Part of it looked like a password, key or token, so it was hidden. Reject it and write the note without the secret.".to_string()),
            )
        } else if let Some(m) = marker {
            (
                CurationState::Blocked,
                Some(format!("It reads like an instruction to the AI (\"{m}\"), not a fact. Notes like this can only be rejected.")),
            )
        } else if p.supersedes.is_some() || same_title_approved {
            (CurationState::Review, None)
        } else {
            (CurationState::Candidate, None)
        };

        tx.execute(
            "INSERT INTO memory_curation (item_id, state, tier, owner_id, proposed_by, source_session_id, \
             rationale, digest, supersedes, created_at, ttl_secs, block_reason) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                state.as_str(),
                p.tier.as_str(),
                p.owner_id,
                p.proposed_by,
                p.source_session_id,
                stored_rationale,
                sha256_hex(&item.content),
                p.supersedes,
                now,
                ttl_secs,
                reason
            ],
        )?;
        tx.commit()?;
        Ok((id, state))
    }

    /// Approve or reject a waiting note, once. Approval sets `verified_at`
    /// and `expires_at`, and marks the note it supersedes, in the same
    /// transaction. Blocked notes can only be rejected.
    pub fn decide(&self, id: &str, approve: bool, decided_by: &str, now: i64) -> Result<CurationState, CurationError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = if approve {
            tx.execute(
                "UPDATE memory_curation SET state = 'approved', decided_by = ?1, verified_at = ?2, \
                 expires_at = ?2 + ttl_secs WHERE item_id = ?3 AND state IN ('candidate', 'review')",
                params![decided_by, now, id],
            )?
        } else {
            tx.execute(
                &format!(
                    "UPDATE memory_curation SET state = 'rejected', decided_by = ?1, verified_at = ?2 \
                     WHERE item_id = ?3 AND state IN {PENDING_SQL}"
                ),
                params![decided_by, now, id],
            )?
        };
        if changed != 1 {
            let current: Option<String> = tx
                .query_row("SELECT state FROM memory_curation WHERE item_id = ?1", params![id], |r| r.get(0))
                .optional()?;
            return Err(match current.as_deref() {
                None => CurationError::NotFound,
                Some("blocked") => CurationError::Conflict("This note was blocked. It can only be rejected.".into()),
                Some(s) => CurationError::Conflict(format!("This note was already decided (it is {s}).")),
            });
        }
        if approve {
            let supersedes: Option<String> = tx.query_row(
                "SELECT supersedes FROM memory_curation WHERE item_id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            if let Some(old) = supersedes {
                tx.execute(
                    "UPDATE memory_curation SET state = 'superseded' WHERE item_id = ?1 AND state = 'approved'",
                    params![old],
                )?;
            }
        }
        tx.commit()?;
        Ok(if approve { CurationState::Approved } else { CurationState::Rejected })
    }

    /// Approved notes whose expiry has passed become `quarantined`.
    pub fn sweep_curated(&self, now: i64) -> Result<usize, CurationError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute(
            "UPDATE memory_curation SET state = 'quarantined' \
             WHERE state = 'approved' AND expires_at IS NOT NULL AND expires_at <= ?1",
            params![now],
        )?)
    }

    /// Delete rejected, quarantined and superseded notes (store row, index
    /// row and curation row).
    pub fn prune_curated(&self) -> Result<usize, CurationError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let dead: Vec<(String, Option<i64>)> = {
            let mut stmt = tx.prepare(
                "SELECT c.item_id, m.rid FROM memory_curation c LEFT JOIN memory_items m ON m.id = c.item_id \
                 WHERE c.state IN ('rejected', 'quarantined', 'superseded')",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (id, rid) in &dead {
            if let Some(rid) = rid {
                tx.execute("DELETE FROM memory_fts WHERE rowid = ?1", params![rid])?;
            }
            tx.execute("DELETE FROM memory_items WHERE id = ?1", params![id])?;
            tx.execute("DELETE FROM memory_curation WHERE item_id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(dead.len())
    }

    pub fn get_curated(&self, id: &str) -> Result<Option<CuratedNote>, CurationError> {
        let conn = self.conn.lock().unwrap();
        Ok(get_note(&conn, id)?)
    }

    /// The owner's notes, waiting ones first, each with the approved notes
    /// it may contradict.
    pub fn list_curated(&self, owner_id: &str, limit: usize) -> Result<Vec<CuratedNote>, CurationError> {
        let conn = self.conn.lock().unwrap();
        let mut notes: Vec<CuratedNote> = {
            let mut stmt = conn.prepare(&format!(
                "SELECT {NOTE_COLS} FROM memory_curation c JOIN memory_items m ON m.id = c.item_id \
                 WHERE c.owner_id = ?1 \
                 ORDER BY CASE WHEN c.state IN {PENDING_SQL} THEN 0 ELSE 1 END, c.created_at DESC, m.rid DESC \
                 LIMIT ?2"
            ))?;
            let rows = stmt.query_map(params![owner_id, limit.min(500) as i64], read_note)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut same_title = conn.prepare(
            "SELECT c.item_id FROM memory_curation c JOIN memory_items m ON m.id = c.item_id \
             WHERE c.state = 'approved' AND c.owner_id = ?1 AND lower(m.title) = lower(?2) AND c.item_id <> ?3",
        )?;
        for n in notes.iter_mut() {
            if !matches!(n.state, CurationState::Candidate | CurationState::Review | CurationState::Blocked) {
                continue;
            }
            if !n.title.is_empty() {
                let ids = same_title.query_map(params![owner_id, n.title, n.id], |r| r.get::<_, String>(0))?;
                for id in ids {
                    n.conflicts_with.push(id?);
                }
            }
            if let Some(s) = &n.supersedes {
                if !n.conflicts_with.contains(s) {
                    n.conflicts_with.push(s.clone());
                }
            }
        }
        Ok(notes)
    }

    /// Notes that may go into a prompt for `owner_id` in chat `session_id`:
    /// approved, unexpired, and either accepted (all chats) or personal to
    /// this chat. Newest approval first.
    pub fn approved_for_prompt(
        &self,
        owner_id: &str,
        session_id: &str,
        now: i64,
        limit: usize,
    ) -> Result<Vec<CuratedNote>, CurationError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {NOTE_COLS} FROM memory_curation c JOIN memory_items m ON m.id = c.item_id \
             WHERE c.state = 'approved' AND (c.expires_at IS NULL OR c.expires_at > ?1) \
             AND c.owner_id = ?2 AND (c.tier = 'accepted' OR c.source_session_id = ?3) \
             ORDER BY c.verified_at DESC, m.rid DESC LIMIT ?4"
        ))?;
        let rows = stmt.query_map(params![now, owner_id, session_id, limit as i64], read_note)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
