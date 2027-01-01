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
//! proposals by the owner or an agent token with `memory.propose`, or from
//! the suggestions the owner asked a local model for (`suggest.rs`). Such a
//! suggestion can also be to remove an approved note (`action = 'remove'`).
//! A row of that kind is never `approved` and its text is never used; approval
//! puts it and the note it names in `superseded`.

use super::{insert_item, validate_scope_id, MemoryScope, MemoryStore, NewMemory};
use crate::sandbox::redact_persisted;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Appended to every store read. Takes one parameter: now (unix seconds).
pub(super) const VISIBLE_SQL: &str = "NOT EXISTS (SELECT 1 FROM memory_curation c WHERE c.item_id = m.id \
     AND (c.state <> 'approved' OR c.action <> 'note' OR (c.expires_at IS NOT NULL AND c.expires_at <= ?)))";

/// What approving a row does: `note` uses its text (in place of the note it
/// `supersedes`, if any); `remove` takes that note out of use, and the row's
/// own text, a copy of it, is never used. Any other value is never approved.
const NOTE: &str = "note";
const REMOVE: &str = "remove";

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
/// How `proposed_by` begins on a note a local model suggested. The gateway
/// writes that field itself.
pub const SUGGESTED_BY: &str = "suggested:";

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
            block_reason TEXT,
            -- 1 when the note came from a Local Only chat: it never leaves
            -- that chat and is never sent unless the request is Local Only.
            origin_privacy TEXT NOT NULL DEFAULT 'local_only',
            action TEXT NOT NULL DEFAULT 'note'
        );
        CREATE INDEX IF NOT EXISTS idx_curation_owner ON memory_curation(owner_id, state);
        CREATE INDEX IF NOT EXISTS idx_curation_session ON memory_curation(source_session_id, state);
        -- Strictest effective privacy class each chat has actually been sent
        -- with (request toggle and gateway lock included). Proposals from a
        -- chat are stamped with at least this class.
        CREATE TABLE IF NOT EXISTS memory_chat_privacy (
            session_id TEXT PRIMARY KEY,
            class TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )?;
    // A table made before changes could be suggested: its rows are all notes.
    let has_action: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('memory_curation') WHERE name = 'action'",
        [],
        |r| r.get(0),
    )?;
    if !has_action {
        conn.execute_batch("ALTER TABLE memory_curation ADD COLUMN action TEXT NOT NULL DEFAULT 'note';")?;
    }
    Ok(())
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
    /// Privacy class of the source chat (`api_ok`, `self_hosted`, `fleet`,
    /// `local_only`; unknown chats count as `local_only`). Anything other
    /// than `api_ok` keeps the note in that chat, and it is sent only on
    /// requests at least as strict.
    pub origin_privacy: String,
    /// Agents: `supersedes` must name a note from the same chat.
    pub supersede_own_chat_only: bool,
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
    pub origin_privacy: String,
    /// True when `origin_privacy` is not `api_ok`: the note stays in its chat.
    pub origin_local_only: bool,
    /// Other approved notes with the same title that this one may
    /// contradict (not the note it replaces: that is `supersedes`). Filled
    /// by `list_curated`.
    pub conflicts_with: Vec<String>,
    /// True when approving removes the note `supersedes` names.
    pub removes: bool,
    /// The note `supersedes` names, for a waiting note. Filled by
    /// `list_curated`; `None` when that note is gone.
    pub target: Option<ChangeTarget>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeTarget {
    pub title: String,
    pub content: String,
    pub tier: CurationTier,
    /// Still approved with the text it was approved with. Only then can the
    /// change be approved.
    pub unchanged: bool,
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

/// Characters the owner cannot see on the review card: control characters
/// other than newline and tab, format / zero-width / joiner characters,
/// bidirectional overrides and isolates, invisible fillers, variation
/// selectors, and the whole plane-14 special-purpose block U+E0000-E0FFF
/// (tag characters, variation selectors supplement). A note with any of
/// these could show the owner one text and send the model another.
pub fn hidden_char(text: &str) -> Option<char> {
    text.chars().find(|&c| {
        let u = c as u32;
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(
                u,
                0x00AD
                    | 0x034F
                    | 0x061C
                    | 0x115F..=0x1160
                    | 0x17B4..=0x17B5
                    | 0x180B..=0x180F
                    | 0x200B..=0x200F
                    | 0x2028..=0x202E
                    | 0x2060..=0x206F
                    | 0x3164
                    | 0xFE00..=0xFE0F
                    | 0xFEFF
                    | 0xFFA0
                    | 0xFFF0..=0xFFFB
                    | 0x1BCA0..=0x1BCA3
                    | 0x1D173..=0x1D17A
                    | 0xE0000..=0xE0FFF
            )
    })
}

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
     c.expires_at, c.decided_by, c.ttl_secs, c.block_reason, c.origin_privacy, c.action";

fn read_note(r: &rusqlite::Row<'_>) -> rusqlite::Result<CuratedNote> {
    let tier: String = r.get(3)?;
    let state: String = r.get(4)?;
    let action: String = r.get(18)?;
    // Unknown state or action in storage: treat as blocked (never shown to a
    // model).
    let state = match action.as_str() {
        NOTE | REMOVE => CurationState::parse(&state).unwrap_or(CurationState::Blocked),
        _ => CurationState::Blocked,
    };
    Ok(CuratedNote {
        id: r.get(0)?,
        title: r.get(1)?,
        content: r.get(2)?,
        tier: CurationTier::parse(&tier),
        state,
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
        origin_privacy: r.get(17)?,
        origin_local_only: r.get::<_, String>(17)? != crate::privacy::API_OK,
        conflicts_with: Vec::new(),
        removes: action == REMOVE,
        target: None,
    })
}

/// The note `id` of `owner_id` as a change to it sees it. The stored digest is
/// that of the text when it was proposed; no path of TOOL edits that text, so
/// a difference means it is not the note the change was made for.
fn change_target(conn: &Connection, id: &str, owner_id: &str, now: i64) -> rusqlite::Result<Option<ChangeTarget>> {
    conn.query_row(
        "SELECT m.title, m.content, c.tier, c.state, c.digest, c.action, c.expires_at FROM memory_curation c \
         JOIN memory_items m ON m.id = c.item_id WHERE c.item_id = ?1 AND c.owner_id = ?2",
        params![id, owner_id],
        |r| {
            let content: String = r.get(1)?;
            let unchanged = r.get::<_, String>(3)? == "approved"
                && r.get::<_, String>(5)? == NOTE
                && !r.get::<_, Option<i64>>(6)?.is_some_and(|at| at <= now)
                && sha256_hex(&content) == r.get::<_, String>(4)?;
            Ok(ChangeTarget {
                title: r.get(0)?,
                content,
                tier: CurationTier::parse(&r.get::<_, String>(2)?),
                unchanged,
            })
        },
    )
    .optional()
}

fn get_note(conn: &Connection, id: &str) -> rusqlite::Result<Option<CuratedNote>> {
    conn.query_row(
        &format!("SELECT {NOTE_COLS} FROM memory_curation c JOIN memory_items m ON m.id = c.item_id WHERE c.item_id = ?1"),
        params![id],
        read_note,
    )
    .optional()
}

/// Why the list takes no further note, when it takes none.
fn full_reason(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM memory_curation", [], |r| r.get(0))?;
    if total as usize >= MAX_CURATED_TOTAL {
        return Ok(Some("The note list is full. Remove rejected and expired notes (Prune), then try again.".into()));
    }
    let pending: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM memory_curation WHERE state IN {PENDING_SQL}"),
        [],
        |r| r.get(0),
    )?;
    Ok((pending as usize >= MAX_PENDING_TOTAL)
        .then(|| format!("{MAX_PENDING_TOTAL} notes are already waiting for review. Approve or reject some first.")))
}

impl MemoryStore {
    /// The text of each note of `owner_id` that this chat has or that holds
    /// for all chats, whatever its state.
    pub fn curated_texts(&self, owner_id: &str, session_id: &str) -> Result<Vec<String>, CurationError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT m.content FROM memory_curation c JOIN memory_items m ON m.id = c.item_id \
             WHERE c.owner_id = ?1 AND (c.tier = 'accepted' OR c.source_session_id = ?2)",
        )?;
        let texts = stmt
            .query_map(params![owner_id, session_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(texts)
    }

    /// How many suggested notes from this chat wait for the owner.
    pub fn suggested_waiting(&self, session_id: &str) -> Result<usize, CurationError> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM memory_curation WHERE source_session_id = ?1 AND state IN {PENDING_SQL} \
                 AND proposed_by LIKE '{SUGGESTED_BY}%'"
            ),
            params![session_id],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Why no further note can be stored, when none can.
    pub fn list_full(&self) -> Result<Option<String>, CurationError> {
        Ok(full_reason(&self.conn.lock().unwrap())?)
    }

    /// Notes of `owner_id` that a suggestion should leave alone, each with
    /// whether a change of it is waiting. `false`: its removal was rejected.
    pub fn change_targets(&self, owner_id: &str) -> Result<Vec<(String, bool)>, CurationError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT supersedes, state <> 'rejected' FROM memory_curation WHERE owner_id = ?1 AND supersedes IS NOT NULL \
             AND (state IN {PENDING_SQL} OR (state = 'rejected' AND action = '{REMOVE}'))"
        ))?;
        let rows = stmt.query_map(params![owner_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Store a proposal and its curation row in one transaction. Returns the
    /// note id and its initial state.
    pub fn propose(&self, p: Proposal, now: i64) -> Result<(String, CurationState), CurationError> {
        self.store_proposal(p, NOTE, now)
    }

    /// Store a suggestion to remove the approved note `p.supersedes` names.
    /// `p.title` and `p.content` are a copy of that note, for the owner to see.
    pub fn propose_removal(&self, p: Proposal, now: i64) -> Result<(String, CurationState), CurationError> {
        if p.supersedes.is_none() {
            return Err(CurationError::Invalid("A removal must name a note.".into()));
        }
        self.store_proposal(p, REMOVE, now)
    }

    fn store_proposal(&self, p: Proposal, action: &str, now: i64) -> Result<(String, CurationState), CurationError> {
        let title = p.title.replace("\r\n", "\n").trim().to_string();
        let content = p.content.replace("\r\n", "\n").trim().to_string();
        let rationale = p.rationale.replace("\r\n", "\n").trim().to_string();
        // Before anything else (including the instruction check): the owner
        // must be able to see every character they approve.
        for (what, text) in [("title", &title), ("note", &content), ("reason", &rationale)] {
            if let Some(c) = hidden_char(text) {
                return Err(CurationError::Invalid(format!(
                    "The {what} contains an invisible or control character (U+{:04X}). Remove it and try again.",
                    c as u32
                )));
            }
        }
        if crate::privacy::normalize(&p.origin_privacy) != crate::privacy::API_OK && p.tier == CurationTier::Accepted {
            return Err(CurationError::Invalid(
                "This note was written under a stricter privacy setting than API Allowed (a Local Only, Fleet or Self-hosted chat, or while Local Only was on), so it can only be used in its own chat.".into(),
            ));
        }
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

        if let Some(why) = full_reason(&tx)? {
            return Err(CurationError::Full(why));
        }
        if let Some(cap) = p.max_pending_for_session {
            let n: i64 = tx.query_row(
                // Suggestions have a limit of their own and do not use this one.
                &format!(
                    "SELECT COUNT(*) FROM memory_curation WHERE source_session_id = ?1 AND state IN {PENDING_SQL} \
                     AND proposed_by NOT LIKE '{SUGGESTED_BY}%'"
                ),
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
            let target: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT state, owner_id, source_session_id FROM memory_curation WHERE item_id = ?1",
                    params![s],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match target {
                Some((_, _, source)) if p.supersede_own_chat_only && source != p.source_session_id => {
                    return Err(CurationError::Invalid(
                        "Agents can only replace notes from their own chat.".into(),
                    ))
                }
                Some((state, owner, _)) if state == "approved" && owner == p.owner_id => {}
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
             rationale, digest, supersedes, created_at, ttl_secs, block_reason, origin_privacy, action) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
                reason,
                crate::privacy::normalize(&p.origin_privacy),
                action
            ],
        )?;
        tx.commit()?;
        Ok((id, state))
    }

    /// Approve or reject a waiting note, once. Approval sets `verified_at`
    /// and `expires_at`, and marks the note it supersedes, in the same
    /// transaction. Blocked notes can only be rejected. A note replaces
    /// another only if it reaches the same places and lasts at least as long.
    ///
    /// `scope` (owner's choice at approval): `Personal` keeps the note in its
    /// source chat, `Accepted` widens it to all chats. A note from a Local
    /// Only chat cannot be widened. `None` keeps the proposed tier.
    pub fn decide(
        &self,
        id: &str,
        approve: bool,
        scope: Option<CurationTier>,
        decided_by: &str,
        now: i64,
    ) -> Result<CurationState, CurationError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, String, String, String)> = tx
            .query_row(
                "SELECT tier, origin_privacy, source_session_id, owner_id, action FROM memory_curation WHERE item_id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((tier, origin_privacy, source_session_id, owner_id, action)) = row else {
            return Err(CurationError::NotFound);
        };
        if approve && action != NOTE && action != REMOVE {
            return Err(CurationError::Conflict("This suggestion is of a kind that is not known here. It can only be rejected.".into()));
        }
        // A removal has no reach of its own to choose.
        let removes = action == REMOVE;
        let new_tier = match (approve, scope) {
            (true, Some(t)) if !removes => Some(t),
            _ => None,
        };
        if new_tier == Some(CurationTier::Accepted) && origin_privacy != crate::privacy::API_OK {
            return Err(CurationError::Conflict(
                "This note was written under a stricter privacy setting than API Allowed (a Local Only, Fleet or Self-hosted chat, or while Local Only was on), so it can only be used in its own chat.".into(),
            ));
        }
        // Owner notes written outside any chat use the owner id as their
        // source; there is no chat to narrow them to.
        if new_tier == Some(CurationTier::Personal) && source_session_id == owner_id {
            return Err(CurationError::Invalid("This note was not written in a chat, so it can only be used in all chats.".into()));
        }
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
        if let Some(t) = new_tier.filter(|t| t.as_str() != tier) {
            let scope = match t {
                CurationTier::Accepted => MemoryScope::Global,
                CurationTier::Personal => MemoryScope::Session(source_session_id.clone()),
            };
            tx.execute("UPDATE memory_curation SET tier = ?1 WHERE item_id = ?2", params![t.as_str(), id])?;
            tx.execute(
                "UPDATE memory_items SET scope_kind = ?1, scope_id = ?2 WHERE id = ?3",
                params![scope.kind(), scope.id(), id],
            )?;
        }
        if approve {
            let supersedes: Option<String> = tx.query_row(
                "SELECT supersedes FROM memory_curation WHERE item_id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            if removes && supersedes.is_none() {
                return Err(CurationError::Conflict("This removal names no note. Reject it.".into()));
            }
            if let Some(old) = supersedes {
                if !change_target(&tx, &old, &owner_id, now)?.is_some_and(|t| t.unchanged) {
                    return Err(CurationError::Conflict(
                        "The note this would change has changed or is no longer in use, so nothing was changed. Reject this suggestion."
                            .into(),
                    ));
                }
                if removes {
                    // Both are kept, out of use, until the owner deletes them.
                    tx.execute(
                        "UPDATE memory_curation SET state = 'superseded' WHERE item_id IN (?1, ?2)",
                        params![old, id],
                    )?;
                    tx.commit()?;
                    return Ok(CurationState::Approved);
                }
                // A replacement must reach at least everywhere the old note
                // did: a chat-only (or stricter-privacy) note cannot retire a
                // note that other chats or wider requests still rely on.
                let old_row: Option<(String, String, String, Option<i64>)> = tx
                    .query_row(
                        "SELECT tier, source_session_id, origin_privacy, expires_at FROM memory_curation \
                         WHERE item_id = ?1 AND state = 'approved'",
                        params![old],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                if let Some((old_tier, old_source, old_origin, old_expires)) = old_row {
                    let new_final = new_tier.unwrap_or(CurationTier::parse(&tier));
                    let tier_ok = match (CurationTier::parse(&old_tier), new_final) {
                        (CurationTier::Accepted, CurationTier::Personal) => false,
                        (CurationTier::Personal, CurationTier::Personal) => old_source == source_session_id,
                        _ => true,
                    };
                    let privacy_ok = crate::privacy::stricter(&origin_privacy, &old_origin)
                        == crate::privacy::normalize(&old_origin);
                    if !(tier_ok && privacy_ok) {
                        return Err(CurationError::Conflict(
                            "This note would replace one that is used in more places (other chats, or less strict privacy settings). Approve it for all chats, or reject it and keep the old note."
                                .into(),
                        ));
                    }
                    // No expiry is the longest there is.
                    let new_expires: Option<i64> = tx.query_row(
                        "SELECT expires_at FROM memory_curation WHERE item_id = ?1",
                        params![id],
                        |r| r.get(0),
                    )?;
                    let lasts = match (new_expires, old_expires) {
                        (None, _) => true,
                        (Some(_), None) => false,
                        (Some(new), Some(old)) => new >= old,
                    };
                    if !lasts {
                        return Err(CurationError::Conflict(
                            "This note would expire before the one it would replace, so nothing was changed. Reject it to keep the old note, or add it again as a new note that replaces nothing."
                                .into(),
                        ));
                    }
                }
                tx.execute(
                    "UPDATE memory_curation SET state = 'superseded' WHERE item_id = ?1 AND state = 'approved'",
                    params![old],
                )?;
            }
        }
        tx.commit()?;
        Ok(if approve { CurationState::Approved } else { CurationState::Rejected })
    }

    /// Record that chat `session_id` was sent with effective privacy class
    /// `class`. Only ever tightens the stored class.
    pub fn record_chat_privacy(&self, session_id: &str, class: &str, now: i64) -> Result<(), CurationError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: Option<String> = tx
            .query_row("SELECT class FROM memory_chat_privacy WHERE session_id = ?1", params![session_id], |r| r.get(0))
            .optional()?;
        let new = match &old {
            Some(o) => crate::privacy::stricter(o, class),
            None => crate::privacy::normalize(class),
        };
        if old.as_deref() != Some(new) {
            tx.execute(
                "INSERT INTO memory_chat_privacy (session_id, class, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(session_id) DO UPDATE SET class = excluded.class, updated_at = excluded.updated_at",
                params![session_id, new, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The strictest class chat `session_id` has been sent with, if any.
    pub fn chat_privacy_floor(&self, session_id: &str) -> Result<Option<String>, CurationError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT class FROM memory_chat_privacy WHERE session_id = ?1", params![session_id], |r| r.get(0))
            .optional()?)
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
                n.conflicts_with.retain(|c| c != s);
                n.target = change_target(&conn, s, owner_id, Utc::now().timestamp())?;
            }
        }
        Ok(notes)
    }

    /// Notes that may go into a prompt for `owner_id` in chat `session_id`:
    /// approved, unexpired, and either accepted (all chats) or personal to
    /// this chat. A note is used only when the request's effective privacy
    /// class (`request_privacy`) is at least as strict as the class of the
    /// chat it came from, so a note from a Local Only chat never goes to a
    /// third-party provider. Newest approval first.
    pub fn approved_for_prompt(
        &self,
        owner_id: &str,
        session_id: &str,
        request_privacy: &str,
        now: i64,
        limit: usize,
    ) -> Result<Vec<CuratedNote>, CurationError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {NOTE_COLS} FROM memory_curation c JOIN memory_items m ON m.id = c.item_id \
             WHERE c.state = 'approved' AND c.action = 'note' AND (c.expires_at IS NULL OR c.expires_at > ?1) \
             AND c.owner_id = ?2 AND (c.tier = 'accepted' OR c.source_session_id = ?3) \
             ORDER BY c.verified_at DESC, m.rid DESC LIMIT 500"
        ))?;
        let rows = stmt.query_map(params![now, owner_id, session_id], read_note)?;
        let request = crate::privacy::normalize(request_privacy);
        let mut out = Vec::new();
        for n in rows {
            let n = n?;
            if crate::privacy::stricter(request, &n.origin_privacy) == request {
                out.push(n);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }
}
