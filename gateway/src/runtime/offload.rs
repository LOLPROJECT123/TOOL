//! Context offload and reversible compaction (#34).
//!
//! - **Offload**: a tool output bigger than [`OFFLOAD_THRESHOLD_BYTES`] is
//!   stored once as a blob; the prompt carries a pointer of at most
//!   [`POINTER_MAX_BYTES`] (blob id, sha256, size, redacted start/end).
//! - **Compaction**: older turns are written to blobs *first*; only when every
//!   blob is stored and read back does one transaction add the snapshot,
//!   flag the originals `compacted` and append a range-summary event
//!   (`range_seq`, `blob_ids`, `digest`, extractive `summary`).
//! - **Restore**: owner only. Re-reads every blob, checks its sha256 and that
//!   it hashes into the session's event chain, checks the whole chain, and
//!   only then un-compacts exactly that snapshot's own events and retires its
//!   summary. Any failure is a conflict and nothing changes.
//!
//! Storage: the same local SQLite file as the event log. Nothing here sends
//! anything anywhere. Blobs are **not encrypted at rest** (neither is the
//! event log they copy). `context_blobs` is append-only: a trigger refuses
//! UPDATE; rows go only when their session is deleted.
//!
//! Each blob body is the event's stored `payload_json`, byte for byte: the
//! exact bytes the event hash covers, so a blob can be checked against the
//! hash chain without trusting the `events` row's payload.

use crate::db::{append_event_on, event_chain_hash, Database, EventRecord};
use crate::principal::Principal;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use uuid::Uuid;

/// Tool outputs larger than this (bytes of text) are offloaded to a blob.
pub const OFFLOAD_THRESHOLD_BYTES: usize = 8 * 1024;
/// Hard ceiling for an offload pointer as it appears in the prompt.
pub const POINTER_MAX_BYTES: usize = 2048;
/// Characters of (redacted) text shown from each end of an offloaded output.
const EXCERPT_CHARS: usize = 300;
/// Characters of (redacted) text per message in an extractive summary.
const SUMMARY_LINE_CHARS: usize = 140;
/// Default per-session limit on stored blob bytes. Over it, compaction is
/// refused (409) and offload is skipped; nothing is dropped.
pub const DEFAULT_SESSION_BLOB_CAP_BYTES: u64 = 256 * 1024 * 1024;
/// Most recent active turns always kept verbatim.
pub const KEEP_RECENT: usize = 4;

/// Label carried by every summary: it is cut from the messages, not written
/// by a model.
pub const SUMMARY_METHOD: &str =
    "extractive: the first 140 characters of each message, secrets redacted; not written by a model";

/// The per-session blob cap: `HARNESS_CONTEXT_BLOB_CAP_BYTES` or the default.
pub fn session_blob_cap() -> u64 {
    std::env::var("HARNESS_CONTEXT_BLOB_CAP_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_SESSION_BLOB_CAP_BYTES)
}

/// Called from `Database::migrate`.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS context_blobs (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            event_id TEXT NOT NULL UNIQUE,
            seq INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            size INTEGER NOT NULL,
            body BLOB NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_context_blobs_session ON context_blobs(session_id);
        -- Append-only: a stored blob is never rewritten.
        CREATE TRIGGER IF NOT EXISTS context_blobs_no_update
            BEFORE UPDATE ON context_blobs
            BEGIN SELECT RAISE(ABORT, 'context_blobs is append-only'); END;

        -- The exact events one compaction snapshot flagged, so undo touches
        -- only those (not every event up to through_seq).
        CREATE TABLE IF NOT EXISTS compaction_members (
            snapshot_id TEXT NOT NULL REFERENCES compaction_snapshots(id) ON DELETE CASCADE,
            event_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            blob_id TEXT NOT NULL,
            PRIMARY KEY (snapshot_id, event_id)
        );
        CREATE INDEX IF NOT EXISTS idx_compaction_members_event ON compaction_members(event_id);
        "#,
    )?;
    // Snapshots made before #34 have format NULL ("legacy": no blobs).
    for (col, ddl) in [
        ("format", "TEXT"),
        ("from_seq", "INTEGER"),
        ("summary_event_id", "TEXT"),
        ("restored_at", "TEXT"),
        ("restored_by", "TEXT"),
    ] {
        let exists: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('compaction_snapshots') WHERE name = ?1")?
            .exists(params![col])?;
        if !exists {
            conn.execute_batch(&format!("ALTER TABLE compaction_snapshots ADD COLUMN {} {};", col, ddl))?;
        }
    }
    Ok(())
}

/// Why a context operation was refused. Every variant leaves the stored
/// history exactly as it was.
#[derive(Debug)]
pub enum ContextError {
    /// Invalid request input (empty/oversize summary, etc.). HTTP 400.
    InvalidInput(String),
    NotFound(String),
    /// Not allowed for this principal (agents, phones).
    Forbidden(String),
    /// Verification failed (hash mismatch, missing blob, broken chain) or the
    /// session blob cap would be exceeded. HTTP 409.
    Conflict { code: &'static str, message: String },
    /// The database refused a read or write.
    Storage(anyhow::Error),
}

impl std::fmt::Display for ContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContextError::InvalidInput(m) | ContextError::NotFound(m) | ContextError::Forbidden(m) => f.write_str(m),
            ContextError::Conflict { message, .. } => f.write_str(message),
            ContextError::Storage(e) => write!(f, "storage error: {}", e),
        }
    }
}

impl std::error::Error for ContextError {}

impl From<rusqlite::Error> for ContextError {
    fn from(e: rusqlite::Error) -> Self {
        ContextError::Storage(e.into())
    }
}

impl From<anyhow::Error> for ContextError {
    fn from(e: anyhow::Error) -> Self {
        ContextError::Storage(e)
    }
}

fn conflict(code: &'static str, message: impl Into<String>) -> ContextError {
    ContextError::Conflict { code, message: message.into() }
}

/// Run `f` on the held connection, keeping `ContextError` intact.
fn on_conn<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T, ContextError>) -> Result<T, ContextError> {
    db.with_conn(|c| Ok(f(c)))?
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{:02x}", b)).collect()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BlobMeta {
    pub id: String,
    pub session_id: String,
    pub event_id: String,
    pub seq: i64,
    pub sha256: String,
    pub size: i64,
    pub created_at: String,
}

/// One `events` row with the payload text exactly as stored (and hashed).
#[derive(Debug, Clone)]
struct RawEvent {
    id: String,
    session_id: String,
    seq: i64,
    event_type: String,
    payload_json: String,
    pinned: bool,
    compacted: bool,
    hash: String,
    prev_hash: String,
}

const RAW_EVENT_COLS: &str = "id, session_id, seq, event_type, payload_json, pinned, compacted, hash, prev_hash";

fn map_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEvent> {
    Ok(RawEvent {
        id: r.get(0)?,
        session_id: r.get(1)?,
        seq: r.get(2)?,
        event_type: r.get(3)?,
        payload_json: r.get(4)?,
        pinned: r.get::<_, i64>(5)? != 0,
        compacted: r.get::<_, i64>(6)? != 0,
        hash: r.get(7)?,
        prev_hash: r.get(8)?,
    })
}

fn raw_event(conn: &Connection, event_id: &str) -> rusqlite::Result<Option<RawEvent>> {
    conn.query_row(
        &format!("SELECT {} FROM events WHERE id = ?1", RAW_EVENT_COLS),
        params![event_id],
        map_raw,
    )
    .optional()
}

fn blob_meta_by(conn: &Connection, column: &str, value: &str) -> rusqlite::Result<Option<BlobMeta>> {
    conn.query_row(
        &format!(
            "SELECT id, session_id, event_id, seq, sha256, size, created_at FROM context_blobs WHERE {} = ?1",
            column
        ),
        params![value],
        |r| {
            Ok(BlobMeta {
                id: r.get(0)?,
                session_id: r.get(1)?,
                event_id: r.get(2)?,
                seq: r.get(3)?,
                sha256: r.get(4)?,
                size: r.get(5)?,
                created_at: r.get(6)?,
            })
        },
    )
    .optional()
}

fn blob_body(conn: &Connection, blob_id: &str) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT body FROM context_blobs WHERE id = ?1", params![blob_id], |r| r.get(0))
        .optional()
}

fn session_blob_bytes(conn: &Connection, session_id: &str) -> rusqlite::Result<u64> {
    let n: i64 = conn.query_row(
        "SELECT COALESCE(SUM(size), 0) FROM context_blobs WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as u64)
}

/// The stored blob for `ev`, writing it if there is none. A new blob is read
/// back and its sha256 checked before this returns. An existing blob whose
/// recorded sha256 is not the event's is a conflict (never overwritten).
fn ensure_blob(conn: &Connection, ev: &RawEvent) -> Result<BlobMeta, ContextError> {
    let want = sha256_hex(ev.payload_json.as_bytes());
    if let Some(meta) = blob_meta_by(conn, "event_id", &ev.id)? {
        if meta.sha256 != want || meta.session_id != ev.session_id {
            return Err(conflict(
                "blob_mismatch",
                format!("The stored copy of message #{} does not match the conversation log.", ev.seq),
            ));
        }
        return Ok(meta);
    }
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO context_blobs (id, session_id, event_id, seq, sha256, size, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, ev.session_id, ev.id, ev.seq, want, ev.payload_json.len() as i64, ev.payload_json.as_bytes(), now],
    )?;
    // Read back: the blob must be there and hash to what was recorded.
    let back = blob_body(conn, &id)?.ok_or_else(|| conflict("blob_missing", "A stored copy could not be read back."))?;
    if sha256_hex(&back) != want {
        return Err(conflict("blob_hash_mismatch", "A stored copy did not read back intact."));
    }
    Ok(BlobMeta {
        id,
        session_id: ev.session_id.clone(),
        event_id: ev.id.clone(),
        seq: ev.seq,
        sha256: want,
        size: ev.payload_json.len() as i64,
        created_at: now,
    })
}

/// Check one blob: present, sha256 and size as recorded, and its bytes hash
/// into the session chain at its event's position (`event.hash`).
fn verify_blob_against_chain(conn: &Connection, blob_id: &str, session_id: &str) -> Result<(BlobMeta, Vec<u8>), ContextError> {
    let meta = blob_meta_by(conn, "id", blob_id)?
        .ok_or_else(|| conflict("blob_missing", format!("Stored copy {} is missing.", blob_id)))?;
    let body = blob_body(conn, blob_id)?
        .ok_or_else(|| conflict("blob_missing", format!("Stored copy {} is missing.", blob_id)))?;
    if meta.session_id != session_id {
        return Err(conflict("blob_wrong_session", "A stored copy belongs to a different chat."));
    }
    if sha256_hex(&body) != meta.sha256 || body.len() as i64 != meta.size {
        return Err(conflict(
            "blob_hash_mismatch",
            format!("The stored copy of message #{} has been changed (hash mismatch).", meta.seq),
        ));
    }
    let ev = raw_event(conn, &meta.event_id)?
        .ok_or_else(|| conflict("event_missing", format!("Message #{} is missing from the log.", meta.seq)))?;
    let body_text = std::str::from_utf8(&body)
        .map_err(|_| conflict("blob_hash_mismatch", "A stored copy is not valid text."))?;
    if ev.session_id != session_id
        || ev.seq != meta.seq
        || event_chain_hash(&ev.prev_hash, &ev.session_id, ev.seq, &ev.event_type, body_text) != ev.hash
    {
        return Err(conflict(
            "chain_mismatch",
            format!("The stored copy of message #{} does not match the hash chain.", meta.seq),
        ));
    }
    Ok((meta, body))
}

/// Walk the session's whole event chain from GENESIS: every link and every
/// hash must hold.
fn verify_chain(conn: &Connection, session_id: &str) -> Result<usize, ContextError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM events WHERE session_id = ?1 ORDER BY seq ASC",
        RAW_EVENT_COLS
    ))?;
    let rows = stmt
        .query_map(params![session_id], map_raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut prev = "GENESIS".to_string();
    for ev in &rows {
        if ev.prev_hash != prev
            || event_chain_hash(&ev.prev_hash, &ev.session_id, ev.seq, &ev.event_type, &ev.payload_json) != ev.hash
        {
            return Err(conflict(
                "chain_broken",
                format!("The conversation log's hash chain is broken at message #{}.", ev.seq),
            ));
        }
        prev = ev.hash.clone();
    }
    Ok(rows.len())
}

/// Read a blob for `principal`, hash-verified. Owner: any blob. Agent: only
/// blobs of its own chat session. Phones: never. Read-only.
pub fn read_blob_as(db: &Database, principal: &Principal, blob_id: &str) -> Result<(BlobMeta, Vec<u8>), ContextError> {
    on_conn(db, |conn| {
        let meta = blob_meta_by(conn, "id", blob_id)?
            .ok_or_else(|| ContextError::NotFound("No stored copy with that id.".into()))?;
        match principal {
            Principal::Owner(_) => {}
            Principal::Agent(a) if a.session_id == meta.session_id => {}
            Principal::Agent(_) => {
                return Err(ContextError::Forbidden(
                    "This agent token can only open stored copies from its own chat.".into(),
                ))
            }
            Principal::Device(_) => {
                return Err(ContextError::Forbidden("Phone tokens can only see and decide approvals.".into()))
            }
        }
        verify_blob_against_chain(conn, blob_id, &meta.session_id)
    })
}

// ---------------------------------------------------------------------------
// Redacted text for pointers and summaries
// ---------------------------------------------------------------------------

/// Redact the whole text first (so a secret cut by an excerpt boundary is
/// still caught), then flatten whitespace.
fn redacted_flat(text: &str) -> String {
    crate::sandbox::redact_persisted(text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn head_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn tail_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

fn truncate_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn event_text(payload: &serde_json::Value) -> &str {
    payload["text"].as_str().unwrap_or("")
}

/// The in-prompt stand-in for an offloaded tool output (at most
/// `POINTER_MAX_BYTES`). Carries only redacted text.
pub fn pointer_text(meta: &BlobMeta, tool: &str, text: &str) -> String {
    let clean = redacted_flat(text);
    let tool = truncate_bytes(&redacted_flat(tool), 60);
    let mut excerpt = EXCERPT_CHARS;
    loop {
        let (head, tail) = if clean.chars().count() <= excerpt * 2 {
            (clean.clone(), String::new())
        } else {
            (head_chars(&clean, excerpt), tail_chars(&clean, excerpt))
        };
        let s = format!(
            "[Tool output stored outside the prompt to save space]\n\
             tool: {}\nblob: {}\nsha256: {}\nsize: {} bytes\n\
             start (secrets redacted): {}\n...\nend (secrets redacted): {}\n\
             The full output is kept on this computer; the owner can open it.",
            if tool.is_empty() { "unknown" } else { &tool },
            meta.id,
            meta.sha256,
            meta.size,
            head,
            tail
        );
        if s.len() <= POINTER_MAX_BYTES {
            return s;
        }
        if excerpt == 0 {
            return truncate_bytes(&s, POINTER_MAX_BYTES);
        }
        excerpt /= 2;
    }
}

/// Offload every oversized, non-pinned, active tool output in `events`:
/// returns `event_id -> pointer text`. Blobs are written once and reused.
/// Anything that cannot be offloaded (cap reached, storage error, mismatch)
/// stays in the prompt in full: never dropped.
pub fn offload_oversized(db: &Database, session_id: &str, events: &[EventRecord], cap_bytes: u64) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for ev in events {
        if ev.event_type != "tool_output" || ev.compacted || ev.pinned {
            continue;
        }
        let text = event_text(&ev.payload);
        if text.len() <= OFFLOAD_THRESHOLD_BYTES {
            continue;
        }
        let res = on_conn(db, |conn| {
            let raw = raw_event(conn, &ev.id)?.ok_or_else(|| ContextError::NotFound("event".into()))?;
            if blob_meta_by(conn, "event_id", &raw.id)?.is_none()
                && session_blob_bytes(conn, session_id)? + raw.payload_json.len() as u64 > cap_bytes
            {
                return Ok(None);
            }
            ensure_blob(conn, &raw).map(Some)
        });
        match res {
            Ok(Some(meta)) => {
                let tool = ev.payload["tool"].as_str().unwrap_or("");
                out.insert(ev.id.clone(), pointer_text(&meta, tool, text));
            }
            Ok(None) => tracing::warn!(session_id, seq = ev.seq, "tool output not offloaded (session blob cap reached)"),
            Err(e) => tracing::warn!(session_id, seq = ev.seq, error = %e, "tool output not offloaded"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Compaction
// ---------------------------------------------------------------------------

/// Result of one compaction (also the API response shape).
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct CompactionResult {
    pub snapshot_id: String,
    pub compacted_through_seq: i64,
    pub range_seq: [i64; 2],
    pub events_compacted: usize,
    pub pinned_preserved: usize,
    pub recent_verbatim_kept: usize,
    pub tokens_before: i64,
    pub tokens_after: i64,
    pub bytes_offloaded: i64,
    pub blob_ids: Vec<String>,
    pub digest: String,
    pub summary: serde_json::Value,
}

/// Digest of a range: sha256 over the members' blob sha256s, in seq order.
pub fn range_digest(blob_shas: &[String]) -> String {
    sha256_hex(blob_shas.join("\n").as_bytes())
}

fn summary_role(ev: &RawEvent, actor_kind: &str) -> &'static str {
    match (ev.event_type.as_str(), actor_kind) {
        ("tool_output", _) => "tool",
        ("compaction_summary", _) => "summary",
        (_, "user") => "user",
        (_, "assistant") => "assistant",
        _ => "system",
    }
}

/// Most summary lines put in the prompt; the payload keeps all of them.
const SUMMARY_MAX_PROMPT_LINES: usize = 60;

/// The summary lines for the prompt: all of them, or the first and last
/// halves with an explicit count of the ones left out of the listing (they
/// are still stored and restorable).
fn listed_lines(lines: &[String]) -> String {
    if lines.len() <= SUMMARY_MAX_PROMPT_LINES {
        return lines.join("\n");
    }
    let half = SUMMARY_MAX_PROMPT_LINES / 2;
    format!(
        "{}\n... {} more messages not listed here (all are kept and can be put back) ...\n{}",
        lines[..half].join("\n"),
        lines.len() - 2 * half,
        lines[lines.len() - half..].join("\n")
    )
}

/// The most of a summary put in the prompt. The stored list keeps every line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryLimit {
    pub bytes: usize,
    pub lines: usize,
}

impl SummaryLimit {
    /// An eighth of the window, and within the cut a small window makes to
    /// every message (`cut`), so that cut never reaches the newest lines.
    pub fn of(window: Option<i64>, cut: Option<&crate::runtime::small_window::TruncationContract>) -> Option<Self> {
        let share = window.map(|w| (w.max(0) as f64 / 8.0 * 3.8) as usize);
        let bytes = match (share, cut.map(|c| c.max_bytes)) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b)?,
        };
        Some(Self { bytes, lines: cut.map_or(usize::MAX, |c| c.max_lines) })
    }
}

/// Maximum allowed byte length of an owner-edited compaction summary.
pub const MAX_SUMMARY_EDIT_BYTES: usize = 16_384;
/// Label carried by an owner-edited summary.
pub const SUMMARY_EDIT_METHOD: &str = "edited by owner, secrets redacted";

/// A summary's text as it goes into the prompt: unchanged if it fits, else the
/// header, how many earlier lines are left out, and the newest lines that fit
/// (at least one).
pub fn summary_in_prompt(text: &str, payload: &serde_json::Value, limit: Option<SummaryLimit>) -> String {
    let Some(limit) = limit.filter(|l| text.len() > l.bytes || text.lines().count() > l.lines) else {
        return text.to_string();
    };
    let is_owner_edited = payload["summary"]["kind"].as_str() == Some("owner_edited");
    let lines: Vec<&str> = payload["summary"]["lines"]
        .as_array()
        .map(|a| a.iter().filter_map(|l| l.as_str()).collect())
        .unwrap_or_default();
    if lines.is_empty() {
        return text.to_string();
    }
    if is_owner_edited {
        let note = |n: usize| format!("... {n} earlier lines not listed here (all are kept and can be put back) ...");
        let mut bytes = note(lines.len()).len();
        let mut kept = 0;
        while kept < lines.len() {
            let next = bytes + 1 + lines[lines.len() - 1 - kept].len();
            if kept > 0 && (next > limit.bytes || kept + 2 > limit.lines) {
                break;
            }
            bytes = next;
            kept += 1;
        }
        let mut out = Vec::new();
        if kept < lines.len() {
            out.push(note(lines.len() - kept));
        }
        out.extend(lines[lines.len() - kept..].iter().map(|l| l.to_string()));
        return out.join("\n");
    }
    let header = text.lines().next().unwrap_or_default();
    let note = |n: usize| format!("... {n} earlier messages not listed here (all are kept and can be put back) ...");
    let mut bytes = header.len() + 1 + note(lines.len()).len();
    let mut kept = 0;
    while kept < lines.len() {
        let next = bytes + 1 + lines[lines.len() - 1 - kept].len();
        if kept > 0 && (next > limit.bytes || kept + 3 > limit.lines) {
            break;
        }
        bytes = next;
        kept += 1;
    }
    let mut out = vec![header.to_string()];
    if kept < lines.len() {
        out.push(note(lines.len() - kept));
    }
    out.extend(lines[lines.len() - kept..].iter().map(|l| l.to_string()));
    out.join("\n")
}

/// Plan passed from the compiler: the events to fold away (pinned ones are
/// skipped here), and token counts for the result.
pub struct CompactPlan<'a> {
    pub candidates: &'a [&'a EventRecord],
    pub tokens_before: i64,
    /// Tokens of the turns that stay verbatim after this compaction.
    pub tokens_kept: i64,
    pub recent_kept: usize,
    pub blob_cap_bytes: u64,
    pub summary_limit: Option<SummaryLimit>,
}

/// Fold `plan.candidates` into one range summary. Order matters and is the
/// fail-closed guarantee: (1) every original is written to a blob and read
/// back, committed; (2) only then, in one transaction, the snapshot, its
/// member list, the `compacted` flags and the summary event. If (1) fails,
/// nothing else happens. If the cap would be exceeded, nothing is written.
pub fn compact_range(db: &Database, session_id: &str, plan: &CompactPlan<'_>) -> Result<Option<CompactionResult>, ContextError> {
    // Pinned turns are never folded away or copied into a summary.
    let members: Vec<&EventRecord> = plan.candidates.iter().copied().filter(|e| !e.pinned).collect();
    let pinned_preserved = plan.candidates.len() - members.len();
    if members.is_empty() {
        return Ok(None);
    }

    on_conn(db, |conn| {
        let raws: Vec<RawEvent> = members
            .iter()
            .map(|m| raw_event(conn, &m.id)?.ok_or_else(|| conflict("event_missing", "A message changed while compacting.")))
            .collect::<Result<_, _>>()?;
        if raws.iter().any(|r| r.pinned || r.compacted || r.session_id != session_id) {
            return Err(conflict("changed", "The chat changed while compacting. Try again."));
        }

        // Cap check before any write: refuse, never drop.
        let mut new_bytes = 0u64;
        for r in &raws {
            if blob_meta_by(conn, "event_id", &r.id)?.is_none() {
                new_bytes += r.payload_json.len() as u64;
            }
        }
        let used = session_blob_bytes(conn, session_id)?;
        if used + new_bytes > plan.blob_cap_bytes {
            return Err(conflict(
                "blob_cap_exceeded",
                format!(
                    "Not tucked away: this chat would store {} bytes of earlier messages, over its limit of {} bytes. Nothing was changed.",
                    used + new_bytes,
                    plan.blob_cap_bytes
                ),
            ));
        }

        // (1) Blobs first, committed on their own.
        let blobs: Vec<BlobMeta> = {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let metas = raws.iter().map(|r| ensure_blob(&tx, r)).collect::<Result<Vec<_>, _>>()?;
            tx.commit()?;
            metas
        };

        // (2) Summary, snapshot, members, flags: one transaction.
        let actor_kinds: HashMap<&str, &str> = members.iter().map(|m| (m.id.as_str(), m.actor_kind.as_str())).collect();
        let mut lines = Vec::new();
        // An earlier summary being folded in hands its lines on whole (#145).
        let mut carried: Vec<String> = Vec::new();
        let mut first_seq = raws.first().map(|r| r.seq).unwrap_or(0);
        let mut includes_owner_edit = false;
        for r in &raws {
            let payload: serde_json::Value = serde_json::from_str(&r.payload_json).unwrap_or(serde_json::Value::Null);
            if r.event_type == "compaction_summary" {
                if payload["summary"]["kind"].as_str() == Some("owner_edited")
                    || payload["edited"].as_bool() == Some(true)
                {
                    includes_owner_edit = true;
                }
                if let Some(earlier) = payload["summary"]["lines"].as_array() {
                    // The same check as new lines: a secret known only by now.
                    carried.extend(earlier.iter().filter_map(|l| l.as_str().map(redacted_flat)));
                    // Summaries stored without `covers_from` have `range_seq` only.
                    let covered = payload["covers_from"].as_i64().or_else(|| payload["range_seq"][0].as_i64());
                    first_seq = first_seq.min(covered.unwrap_or(first_seq));
                    continue;
                }
            }
            let excerpt = head_chars(&redacted_flat(event_text(&payload)), SUMMARY_LINE_CHARS);
            lines.push(format!(
                "#{} {}: {}",
                r.seq,
                summary_role(r, actor_kinds.get(r.id.as_str()).copied().unwrap_or("")),
                excerpt
            ));
        }
        carried.append(&mut lines);
        let lines = carried;
        let from_seq = raws.first().map(|r| r.seq).unwrap_or(0);
        let through_seq = raws.last().map(|r| r.seq).unwrap_or(0);
        let blob_ids: Vec<String> = blobs.iter().map(|b| b.id.clone()).collect();
        let digest = range_digest(&blobs.iter().map(|b| b.sha256.clone()).collect::<Vec<_>>());
        let bytes_offloaded: i64 = blobs.iter().map(|b| b.size).sum();
        let (summary_kind, summary_method, header_note) = if includes_owner_edit {
            (
                "mixed",
                "mixed: carries forward owner-edited summary text and extractive first 140 characters of new messages, secrets redacted; not written by a model",
                "Mixed summary (includes owner-edited summary text; new messages use extractive first words), secrets redacted, not written by a model.",
            )
        } else {
            (
                "extractive",
                SUMMARY_METHOD,
                "Extractive summary: the first words of each, secrets redacted, not written by a model.",
            )
        };
        let text = format!(
            "[Earlier messages #{}-#{} ({} messages) tucked away to save space. {} The originals are kept on this computer and the owner can put them back.]\n{}",
            first_seq,
            through_seq,
            lines.len(),
            header_note,
            listed_lines(&lines)
        );

        let summary = serde_json::json!({
            "kind": summary_kind,
            "method": summary_method,
            "lines": lines,
        });

        let in_prompt = summary_in_prompt(&text, &serde_json::json!({ "summary": summary }), plan.summary_limit);
        let tokens_after = crate::providers::approx_tokens(&in_prompt) + plan.tokens_kept;

        let snapshot_id = Uuid::new_v4().to_string();
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO compaction_snapshots (id, session_id, through_seq, summary_json, undone, created_at, format, from_seq)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, 'v2', ?6)",
            params![snapshot_id, session_id, through_seq, summary.to_string(), Utc::now().to_rfc3339(), from_seq],
        )?;
        for (r, b) in raws.iter().zip(&blobs) {
            tx.execute(
                "INSERT INTO compaction_members (snapshot_id, event_id, seq, blob_id) VALUES (?1, ?2, ?3, ?4)",
                params![snapshot_id, r.id, r.seq, b.id],
            )?;
            let n = tx.execute("UPDATE events SET compacted = 1 WHERE id = ?1 AND pinned = 0 AND compacted = 0", params![r.id])?;
            if n != 1 {
                return Err(conflict("changed", "The chat changed while compacting. Try again."));
            }
        }
        let ev = append_event_on(
            &tx,
            session_id,
            "system",
            "auto_compactor",
            "compaction_summary",
            serde_json::json!({
                "snapshot_id": snapshot_id,
                "through_seq": through_seq,
                // Everything the summary covers, earlier rounds included.
                "range_seq": [first_seq, through_seq],
                "covers_from": first_seq,
                "blob_ids": blob_ids,
                "digest": digest,
                "summary": summary,
                "text": text,
                "tokens_before": plan.tokens_before,
                "tokens_after": tokens_after,
                "bytes_offloaded": bytes_offloaded,
                "events_compacted": raws.len(),
                "verified": true,
            }),
            false,
        )?;
        tx.execute(
            "UPDATE compaction_snapshots SET summary_event_id = ?1 WHERE id = ?2",
            params![ev.id, snapshot_id],
        )?;
        tx.commit()?;

        Ok(Some(CompactionResult {
            snapshot_id,
            compacted_through_seq: through_seq,
            range_seq: [first_seq, through_seq],
            events_compacted: raws.len(),
            pinned_preserved,
            recent_verbatim_kept: plan.recent_kept,
            tokens_before: plan.tokens_before,
            tokens_after,
            bytes_offloaded,
            blob_ids,
            digest,
            summary,
        }))
    })
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub snapshot_id: String,
    pub session_id: String,
    pub events_restored: usize,
    pub blobs_verified: usize,
    pub chain_events_verified: usize,
    /// Already put back earlier: nothing changed this time.
    pub already_restored: bool,
    /// Made before #34 (no blobs): only the hash chain could be checked.
    pub legacy: bool,
}

struct SnapshotRow {
    session_id: String,
    through_seq: i64,
    undone: bool,
    format: Option<String>,
    summary_event_id: Option<String>,
}

fn snapshot_row(conn: &Connection, id: &str) -> rusqlite::Result<Option<SnapshotRow>> {
    conn.query_row(
        "SELECT session_id, through_seq, undone, format, summary_event_id FROM compaction_snapshots WHERE id = ?1",
        params![id],
        |r| {
            Ok(SnapshotRow {
                session_id: r.get(0)?,
                through_seq: r.get(1)?,
                undone: r.get::<_, i64>(2)? != 0,
                format: r.get(3)?,
                summary_event_id: r.get(4)?,
            })
        },
    )
    .optional()
}

/// The chat a snapshot belongs to (`None`: no such snapshot).
pub fn snapshot_session(db: &Database, snapshot_id: &str) -> Result<Option<String>, ContextError> {
    on_conn(db, |conn| Ok(snapshot_row(conn, snapshot_id)?.map(|s| s.session_id)))
}

/// Whether a later compaction, still in place, took this one's summary over.
/// Putting this one back then would leave its messages listed there as well.
fn newer_holds_on(conn: &Connection, snapshot_id: &str) -> Result<bool, ContextError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM compaction_snapshots a
               JOIN compaction_members m ON m.event_id = a.summary_event_id
               JOIN compaction_snapshots b ON b.id = m.snapshot_id
              WHERE a.id = ?1 AND a.undone = 0 AND b.undone = 0",
            params![snapshot_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether a later compaction, still in place, took this one's summary over.
/// Putting this one back then would leave its messages listed there as well.
pub fn newer_holds(db: &Database, snapshot_id: &str) -> Result<bool, ContextError> {
    on_conn(db, |conn| newer_holds_on(conn, snapshot_id))
}

/// Find a legacy snapshot's summary event (preferring the latest active one).
fn find_legacy_summary_event(conn: &Connection, session_id: &str, snapshot_id: &str) -> rusqlite::Result<Option<RawEvent>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM events WHERE session_id = ?1 AND event_type = 'compaction_summary' ORDER BY seq DESC",
        RAW_EVENT_COLS
    ))?;
    let matching: Vec<RawEvent> = stmt
        .query_map(params![session_id], map_raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|e| {
            serde_json::from_str::<serde_json::Value>(&e.payload_json)
                .ok()
                .and_then(|p| p["snapshot_id"].as_str().map(|s| s == snapshot_id))
                .unwrap_or(false)
        })
        .collect();
    Ok(matching
        .iter()
        .find(|e| !e.compacted)
        .cloned()
        .or_else(|| matching.into_iter().next()))
}

/// A summary event whose own snapshot was put back (or replaced by a newer
/// owner-edited summary event) stays retired even when a later snapshot that
/// folded it in is put back.
fn is_retired_summary(conn: &Connection, ev: &RawEvent) -> rusqlite::Result<bool> {
    if ev.event_type != "compaction_summary" {
        return Ok(false);
    }
    let sid = serde_json::from_str::<serde_json::Value>(&ev.payload_json)
        .ok()
        .and_then(|p| p["snapshot_id"].as_str().map(String::from));
    let Some(sid) = sid else { return Ok(false) };
    Ok(conn
        .query_row(
            "SELECT undone, summary_event_id FROM compaction_snapshots WHERE id = ?1",
            params![sid],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .is_some_and(|(u, current_id)| u != 0 || current_id.as_deref().is_some_and(|cur| cur != ev.id)))
}

/// Result of editing a compaction summary via append-only superseding event.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EditedSummary {
    pub snapshot_id: String,
    pub session_id: String,
    pub summary_event_id: String,
    pub text: String,
    pub redacted: bool,
}

/// Edit an active compaction summary by retiring the old `compaction_summary`
/// event (`compacted = 1`) and appending a new `compaction_summary` event onto
/// the hash chain. Never mutates existing `events.payload_json` or original
/// blobs, so the hash chain and `restore()` remain byte-for-byte intact.
pub fn edit_compaction_summary(
    db: &Database,
    snapshot_id: &str,
    expected_session_id: Option<&str>,
    new_text: &str,
    principal: &Principal,
) -> Result<EditedSummary, ContextError> {
    if !principal.is_owner() {
        return Err(ContextError::Forbidden("Only the owner can edit a summary.".into()));
    }
    if new_text.trim().is_empty() {
        return Err(ContextError::InvalidInput("Summary text cannot be empty.".into()));
    }
    if new_text.len() > MAX_SUMMARY_EDIT_BYTES {
        return Err(ContextError::InvalidInput(format!(
            "Summary text must be at most {} bytes.",
            MAX_SUMMARY_EDIT_BYTES
        )));
    }
    let by = principal.label();
    on_conn(db, |conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let snap = snapshot_row(&tx, snapshot_id)?
            .ok_or_else(|| ContextError::NotFound("No tucked-away messages with that id.".into()))?;
        if let Some(expected) = expected_session_id {
            if expected != snap.session_id {
                return Err(conflict(
                    "session_mismatch",
                    "These messages were tucked away in a different chat. Open that chat to edit the summary.",
                ));
            }
        }
        if snap.undone {
            return Err(conflict("already_undone", "These messages have already been put back."));
        }
        let session_status: Option<String> = tx
            .query_row("SELECT status FROM sessions WHERE id = ?1", params![snap.session_id], |r| r.get(0))
            .optional()?;
        match session_status.as_deref() {
            None => return Err(ContextError::NotFound("Session not found".into())),
            Some("running") => {
                return Err(conflict(
                    "working",
                    "This chat is still working on a reply. Wait for it, or press Stop first.",
                ))
            }
            Some(_) => {}
        }
        if newer_holds_on(&tx, snapshot_id)? {
            return Err(conflict(
                "summary_not_active",
                "A newer compaction already folded this summary in. Edit the newer summary instead.",
            ));
        }
        let old_sev = if let Some(sev_id) = snap.summary_event_id.as_deref() {
            raw_event(&tx, sev_id)?
        } else {
            find_legacy_summary_event(&tx, &snap.session_id, snapshot_id)?
        }
        .ok_or_else(|| conflict("summary_not_active", "The summary for these messages is missing."))?;
        if old_sev.compacted {
            return Err(conflict("summary_not_active", "This summary is no longer active."));
        }

        verify_chain(&tx, &snap.session_id)?;

        let normalized = new_text.replace("\r\n", "\n").replace('\r', "\n");
        let redacted_all = crate::egress::as_shown(&normalized);
        let redacted = redacted_all != normalized;
        let clean_text = redacted_all.trim().to_string();
        if clean_text.is_empty() {
            return Err(ContextError::InvalidInput("Summary text cannot be empty.".into()));
        }
        let edited_lines: Vec<String> = clean_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();

        let old_payload: serde_json::Value = serde_json::from_str(&old_sev.payload_json).unwrap_or_else(|_| serde_json::json!({}));
        let old_text = old_payload["text"].as_str().unwrap_or("");
        let old_summary_tokens = crate::providers::approx_tokens(old_text);
        let new_summary_tokens = crate::providers::approx_tokens(&clean_text);
        let tokens_after = old_payload["tokens_after"]
            .as_i64()
            .map(|t| (t - old_summary_tokens + new_summary_tokens).max(new_summary_tokens))
            .unwrap_or(new_summary_tokens);

        let summary = serde_json::json!({
            "kind": "owner_edited",
            "method": SUMMARY_EDIT_METHOD,
            "lines": edited_lines,
        });

        let mut new_payload = match old_payload {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        new_payload.insert("text".into(), serde_json::Value::String(clean_text.clone()));
        new_payload.insert("summary".into(), summary.clone());
        new_payload.insert("edited".into(), serde_json::Value::Bool(true));
        new_payload.insert("edited_by".into(), serde_json::Value::String(by.clone()));
        new_payload.insert("edited_at".into(), serde_json::Value::String(Utc::now().to_rfc3339()));
        new_payload.insert("replaces_summary_event_id".into(), serde_json::Value::String(old_sev.id.clone()));
        new_payload.insert("tokens_after".into(), serde_json::json!(tokens_after));

        let n = tx.execute(
            "UPDATE events SET compacted = 1 WHERE id = ?1 AND compacted = 0",
            params![old_sev.id],
        )?;
        if n != 1 {
            return Err(conflict("changed", "This summary changed while editing. Try again."));
        }
        let new_ev = append_event_on(
            &tx,
            &snap.session_id,
            "system",
            &by,
            "compaction_summary",
            serde_json::Value::Object(new_payload),
            false,
        )?;
        let n = tx.execute(
            "UPDATE compaction_snapshots SET summary_event_id = ?1, summary_json = ?2 WHERE id = ?3 AND undone = 0",
            params![new_ev.id, summary.to_string(), snapshot_id],
        )?;
        if n != 1 {
            return Err(conflict("changed", "This summary changed while editing. Try again."));
        }
        tx.commit()?;

        Ok(EditedSummary {
            snapshot_id: snapshot_id.to_string(),
            session_id: snap.session_id,
            summary_event_id: new_ev.id,
            text: clean_text,
            redacted,
        })
    })
}

/// Put a compaction back. Owner only. Verifies every blob (sha256, and that
/// it hashes into the chain) and the whole session chain before changing
/// anything; then, in one transaction, un-compacts only this snapshot's own
/// events, retires its summary, marks it restored and appends a
/// `context_restored` audit event. Idempotent.
pub fn restore(db: &Database, snapshot_id: &str, principal: &Principal) -> Result<RestoreOutcome, ContextError> {
    if !principal.is_owner() {
        return Err(ContextError::Forbidden("Only the owner can put tucked-away messages back.".into()));
    }
    let by = principal.label();
    on_conn(db, |conn| {
        let snap = snapshot_row(conn, snapshot_id)?
            .ok_or_else(|| ContextError::NotFound("No tucked-away messages with that id.".into()))?;
        let mut out = RestoreOutcome {
            snapshot_id: snapshot_id.to_string(),
            session_id: snap.session_id.clone(),
            events_restored: 0,
            blobs_verified: 0,
            chain_events_verified: 0,
            already_restored: snap.undone,
            legacy: snap.format.is_none(),
        };
        if snap.undone {
            return Ok(out);
        }

        // --- Verify (read-only) ---
        let mut members: Vec<RawEvent> = Vec::new();
        let summary_event: Option<RawEvent>;
        if snap.format.is_some() {
            let mut stmt = conn.prepare("SELECT event_id, blob_id FROM compaction_members WHERE snapshot_id = ?1 ORDER BY seq ASC")?;
            let rows = stmt
                .query_map(params![snapshot_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                return Err(conflict("members_missing", "The list of tucked-away messages is missing."));
            }
            let mut shas = Vec::new();
            let mut blob_ids = Vec::new();
            for (event_id, blob_id) in &rows {
                let (meta, _) = verify_blob_against_chain(conn, blob_id, &snap.session_id)?;
                if &meta.event_id != event_id {
                    return Err(conflict("blob_wrong_event", "A stored copy belongs to a different message."));
                }
                shas.push(meta.sha256);
                blob_ids.push(meta.id);
                members.push(raw_event(conn, event_id)?.ok_or_else(|| conflict("event_missing", "A message is missing."))?);
            }
            out.blobs_verified = rows.len();
            let sev_id = snap
                .summary_event_id
                .as_deref()
                .ok_or_else(|| conflict("summary_missing", "The summary for these messages is missing."))?;
            let sev = raw_event(conn, sev_id)?
                .ok_or_else(|| conflict("summary_missing", "The summary for these messages is missing."))?;
            let p: serde_json::Value = serde_json::from_str(&sev.payload_json).unwrap_or(serde_json::Value::Null);
            let listed: Vec<String> = p["blob_ids"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if p["digest"].as_str() != Some(range_digest(&shas).as_str()) || listed != blob_ids {
                return Err(conflict("digest_mismatch", "The summary does not match the stored copies."));
            }
            summary_event = Some(sev);
        } else {
            // Legacy (before #34): no blobs. The originals are still in the
            // log; un-compact the ones up to through_seq that no other live
            // snapshot holds, after the chain check below.
            let mut stmt = conn.prepare(&format!(
                "SELECT {} FROM events e WHERE session_id = ?1 AND seq <= ?2 AND compacted = 1
                   AND NOT EXISTS (SELECT 1 FROM compaction_members m JOIN compaction_snapshots s ON s.id = m.snapshot_id
                                   WHERE m.event_id = e.id AND s.undone = 0)
                 ORDER BY seq ASC",
                RAW_EVENT_COLS
            ))?;
            members = stmt
                .query_map(params![snap.session_id, snap.through_seq], map_raw)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            summary_event = if let Some(sev_id) = snap.summary_event_id.as_deref() {
                raw_event(conn, sev_id)?
            } else {
                find_legacy_summary_event(conn, &snap.session_id, snapshot_id)?
            };
        }
        out.chain_events_verified = verify_chain(conn, &snap.session_id)?;

        // --- Apply (one transaction) ---
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        for m in &members {
            if is_retired_summary(&tx, m)? {
                continue;
            }
            out.events_restored += tx.execute("UPDATE events SET compacted = 0 WHERE id = ?1 AND compacted = 1", params![m.id])?;
        }
        if let Some(sev) = &summary_event {
            tx.execute("UPDATE events SET compacted = 1 WHERE id = ?1", params![sev.id])?;
        }
        let now = Utc::now().to_rfc3339();
        let n = tx.execute(
            "UPDATE compaction_snapshots SET undone = 1, restored_at = ?1, restored_by = ?2 WHERE id = ?3 AND undone = 0",
            params![now, by, snapshot_id],
        )?;
        if n != 1 {
            return Err(conflict("changed", "These messages were put back at the same time. Nothing else changed."));
        }
        append_event_on(
            &tx,
            &snap.session_id,
            "system",
            &by,
            "context_restored",
            serde_json::json!({
                "snapshot_id": snapshot_id,
                "events_restored": out.events_restored,
                "blobs_verified": out.blobs_verified,
                "chain_events_verified": out.chain_events_verified,
                "legacy": out.legacy,
                "by": by,
            }),
            false,
        )?;
        tx.commit()?;
        Ok(out)
    })
}

#[cfg(test)]
#[path = "offload_tests.rs"]
pub(crate) mod tests;
