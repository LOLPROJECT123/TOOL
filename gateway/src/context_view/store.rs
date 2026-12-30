//! The context-view table. Numbers, fixed labels and model names only.

use super::compose::{Composition, PartSize};
use crate::db::Database;
use crate::providers::prefix::PrefixReport;
use crate::providers::GenerationMetrics;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// A chat keeps at most this many rows. Once full, later requests are not
/// recorded and the screen says so.
pub const MAX_ROWS_PER_SESSION: i64 = 2000;
/// Longest stored provider or model name, in characters.
const NAME_CHARS: usize = 200;
/// How `parts_json` is written. A row with another number is unreadable.
const FORMAT: i64 = 1;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS context_requests (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL REFERENCES sessions(id),
            user_seq INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            provider TEXT NOT NULL,
            model_asked TEXT NOT NULL,
            model_served TEXT,
            context_limit INTEGER NOT NULL,
            limit_stated INTEGER NOT NULL,
            format INTEGER NOT NULL,
            parts_json TEXT NOT NULL,
            total_bytes INTEGER NOT NULL,
            adds_up INTEGER NOT NULL,
            summary_seqs TEXT NOT NULL,
            replied INTEGER NOT NULL,
            input_tokens INTEGER,
            cached_tokens INTEGER,
            cache_write_tokens INTEGER,
            prefix_status TEXT,
            prefix_index INTEGER,
            prefix_reason TEXT,
            prefix_sha256 TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_context_requests_session ON context_requests(session_id, user_seq);
        -- The Context tab reads one chat's audit rows by time.
        CREATE INDEX IF NOT EXISTS idx_audit_session_created ON audit_log(session_id, created_at);",
    )?;
    // Tables made before these columns: their rows are format 1, and the
    // client's window was not noted.
    for (col, ddl) in [
        ("limit_stated", "INTEGER NOT NULL DEFAULT 0"),
        ("format", "INTEGER NOT NULL DEFAULT 1"),
        // Rows without it hold a model name only when it differed.
        ("served_tracked", "INTEGER NOT NULL DEFAULT 0"),
        ("declined", "INTEGER NOT NULL DEFAULT 0"),
        ("decline_category", "TEXT"),
        ("cut_off", "INTEGER NOT NULL DEFAULT 0"),
        ("prefix_sha256", "TEXT"),
    ] {
        let exists: bool =
            conn.prepare("SELECT 1 FROM pragma_table_info('context_requests') WHERE name = ?1")?.exists(params![col])?;
        if !exists {
            conn.execute_batch(&format!("ALTER TABLE context_requests ADD COLUMN {col} {ddl};"))?;
        }
    }
    Ok(())
}

/// What the provider reported. `None` means it did not say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
}

impl Usage {
    pub fn from_metrics(m: &GenerationMetrics, provider: &str) -> Self {
        Self {
            input_tokens: m.usage_reported.then_some(m.input_tokens),
            cached_tokens: m.cache_reported.then_some(m.cached_tokens),
            // Only some providers report cache writes; a 0 elsewhere says nothing.
            cache_write_tokens: (m.cache_reported && (provider == "claude" || m.cache_write_tokens > 0))
                .then_some(m.cache_write_tokens),
        }
    }
}

pub struct NewRequest {
    pub session_id: String,
    pub user_seq: i64,
    pub provider: String,
    pub model_asked: String,
    pub context_limit: i64,
    /// The client named the window; otherwise TOOL assumed one.
    pub limit_stated: bool,
    pub composition: Composition,
    /// `None`: no reply came back.
    pub usage: Option<Usage>,
    /// The model the provider named. `None`: not reported.
    pub model_served: Option<String>,
    pub declined: bool,
    pub decline_category: Option<String>,
    pub cut_off: bool,
    pub prefix: Option<PrefixReport>,
}

/// Names come from the requester: redact and bound them.
pub fn clean_name(s: &str) -> String {
    crate::sandbox::redact_persisted(s).chars().filter(|c| !c.is_control()).take(NAME_CHARS).collect()
}

pub fn insert(db: &Database, r: &NewRequest, max_rows: i64) -> Result<()> {
    let asked = clean_name(&r.model_asked);
    let served = r.model_served.as_deref().map(clean_name);
    let usage = r.usage.clone().unwrap_or_default();
    let parts = serde_json::to_string(&r.composition.parts)?;
    let summaries = serde_json::to_string(&r.composition.summary_seqs)?;
    db.with_conn(|c| {
        if row_count(c, &r.session_id)? >= max_rows {
            return Ok(());
        }
        c.execute(
            "INSERT INTO context_requests (session_id, user_seq, created_at, provider, model_asked, model_served,
                context_limit, parts_json, total_bytes, adds_up, summary_seqs, replied, input_tokens,
                cached_tokens, cache_write_tokens, prefix_status, prefix_index, prefix_reason, limit_stated, format,
                served_tracked, declined, decline_category, cut_off, prefix_sha256)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, 1, ?21, ?22, ?23, ?24)",
            params![
                r.session_id,
                r.user_seq,
                Utc::now().to_rfc3339(),
                clean_name(&r.provider),
                asked,
                served,
                r.context_limit,
                parts,
                r.composition.total_bytes as i64,
                r.composition.adds_up,
                summaries,
                r.usage.is_some() && !r.declined,
                usage.input_tokens,
                usage.cached_tokens,
                usage.cache_write_tokens,
                r.prefix.as_ref().map(|p| p.status.clone()),
                r.prefix.as_ref().and_then(|p| p.divergence_index).map(|i| i as i64),
                r.prefix.as_ref().and_then(|p| p.reason.clone()),
                r.limit_stated,
                FORMAT,
                r.declined,
                r.decline_category,
                r.cut_off,
                r.composition.prefix_sha256,
            ],
        )?;
        Ok(())
    })
}

pub fn row_count(conn: &Connection, session_id: &str) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM context_requests WHERE session_id = ?1", params![session_id], |r| r.get(0))
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestRow {
    pub user_seq: i64,
    pub created_at: String,
    pub provider: String,
    pub model_asked: String,
    /// The model the provider named.
    pub model_served: Option<String>,
    /// False for rows from before this was kept: an empty `model_served`
    /// then says nothing.
    pub served_tracked: bool,
    pub declined: bool,
    pub decline_category: Option<String>,
    pub cut_off: bool,
    pub context_limit: i64,
    pub limit_stated: bool,
    /// The stored parts cannot be read by this version.
    pub unreadable: bool,
    pub parts: Vec<PartSize>,
    pub total_bytes: i64,
    pub adds_up: bool,
    pub replied: bool,
    pub input_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub prefix_status: Option<String>,
    pub prefix_index: Option<i64>,
    pub prefix_reason: Option<String>,
    /// Opaque SHA-256 hex digest of the leading static parts.
    pub prefix_sha256: Option<String>,
    /// A first request after an earlier one that was compared: the gateway
    /// restarted (or forgot this chat), so there was nothing to compare with.
    pub after_restart: bool,
}

const COLS: &str = "user_seq, created_at, provider, model_asked, model_served, context_limit, parts_json,
    total_bytes, adds_up, replied, input_tokens, cached_tokens, cache_write_tokens, prefix_status,
    prefix_index, prefix_reason,
    EXISTS(SELECT 1 FROM context_requests e WHERE e.session_id = r.session_id AND e.id < r.id
        AND e.prefix_status IS NOT NULL), limit_stated, format, served_tracked, declined, decline_category, cut_off,
    prefix_sha256";

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RequestRow> {
    let status: Option<String> = r.get(13)?;
    let earlier: bool = r.get(16)?;
    let parts: Option<Vec<PartSize>> = (r.get::<_, i64>(18)? == FORMAT)
        .then(|| serde_json::from_str(&r.get::<_, String>(6).unwrap_or_default()).ok())
        .flatten();
    let unreadable = parts.is_none();
    Ok(RequestRow {
        user_seq: r.get(0)?,
        created_at: r.get(1)?,
        provider: r.get(2)?,
        model_asked: r.get(3)?,
        model_served: r.get(4)?,
        served_tracked: r.get(19)?,
        declined: r.get(20)?,
        decline_category: r.get(21)?,
        cut_off: r.get(22)?,
        context_limit: r.get(5)?,
        parts: parts.unwrap_or_default(),
        limit_stated: r.get(17)?,
        unreadable,
        total_bytes: r.get(7)?,
        adds_up: !unreadable && r.get(8)?,
        replied: r.get(9)?,
        input_tokens: r.get(10)?,
        cached_tokens: r.get(11)?,
        cache_write_tokens: r.get(12)?,
        after_restart: earlier && status.as_deref() == Some(crate::providers::prefix::FIRST),
        prefix_status: status,
        prefix_index: r.get(14)?,
        prefix_reason: r.get(15)?,
        prefix_sha256: r.get(23)?,
    })
}

/// The newest row for one user message.
pub fn row_for_turn(conn: &Connection, session_id: &str, user_seq: i64) -> rusqlite::Result<Option<RequestRow>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM context_requests r WHERE session_id = ?1 AND user_seq = ?2 ORDER BY id DESC LIMIT 1"),
        params![session_id, user_seq],
        map_row,
    )
    .optional()
}

/// The newest row for an earlier user message.
pub fn row_before(conn: &Connection, session_id: &str, user_seq: i64) -> rusqlite::Result<Option<RequestRow>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM context_requests r WHERE session_id = ?1 AND user_seq < ?2 ORDER BY user_seq DESC, id DESC LIMIT 1"),
        params![session_id, user_seq],
        map_row,
    )
    .optional()
}

/// The first request that carried the summary event `seq`, and the one
/// recorded just before it: `(before, after)`.
pub fn around_summary(
    conn: &Connection,
    session_id: &str,
    seq: i64,
) -> rusqlite::Result<(Option<RequestRow>, Option<RequestRow>)> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM context_requests WHERE session_id = ?1
               AND EXISTS (SELECT 1 FROM json_each(summary_seqs) WHERE value = ?2)
             ORDER BY id ASC LIMIT 1",
            params![session_id, seq],
            |r| r.get(0),
        )
        .optional()?;
    let Some(after_id) = found else { return Ok((None, None)) };
    let get = |filter: &str| {
        conn.query_row(
            &format!("SELECT {COLS} FROM context_requests r WHERE session_id = ?1 AND {filter} ORDER BY id DESC LIMIT 1"),
            params![session_id, after_id],
            map_row,
        )
        .optional()
    };
    Ok((get("id < ?2")?, get("id = ?2")?))
}
