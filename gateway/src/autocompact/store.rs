//! The owner's settings for automatic compaction: one row for every chat
//! (`session_id` empty) and at most one per chat. The table is made here, on
//! first use.

use rusqlite::{params, Connection, OptionalExtension, Result};
use serde::{Deserialize, Serialize};

const GLOBAL: &str = "";

/// What one row says; `None` is "as above" (for the global row, the default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub enabled: Option<bool>,
    pub limit_tokens: Option<i64>,
}

/// What applies to one chat.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Effective {
    pub enabled: bool,
    pub limit_tokens: Option<i64>,
    pub paused: bool,
}

fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS autocompact_settings (
            session_id TEXT PRIMARY KEY,
            enabled INTEGER,
            limit_tokens INTEGER,
            paused INTEGER NOT NULL DEFAULT 0
        );",
    )
}

fn row(conn: &Connection, sid: &str) -> Result<(Setting, bool)> {
    ensure(conn)?;
    Ok(conn
        .query_row(
            "SELECT enabled, limit_tokens, paused FROM autocompact_settings WHERE session_id = ?1",
            params![sid],
            |r| Ok((Setting { enabled: r.get(0)?, limit_tokens: r.get(1)? }, r.get(2)?)),
        )
        .optional()?
        .unwrap_or_default())
}

pub fn global(conn: &Connection) -> Result<Setting> {
    Ok(row(conn, GLOBAL)?.0)
}

pub fn chat(conn: &Connection, sid: &str) -> Result<Setting> {
    Ok(row(conn, sid)?.0)
}

/// The chat's own choice wins for on or off; of two limits the lower one.
pub fn effective(conn: &Connection, sid: &str) -> Result<Effective> {
    let all = global(conn)?;
    let (own, paused) = row(conn, sid)?;
    Ok(Effective {
        enabled: own.enabled.or(all.enabled).unwrap_or(true),
        limit_tokens: [all.limit_tokens, own.limit_tokens].into_iter().flatten().min(),
        paused,
    })
}

fn put(conn: &Connection, sid: &str, s: Setting) -> Result<()> {
    ensure(conn)?;
    conn.execute(
        "INSERT INTO autocompact_settings (session_id, enabled, limit_tokens) VALUES (?1, ?2, ?3)
         ON CONFLICT(session_id) DO UPDATE SET enabled = ?2, limit_tokens = ?3",
        params![sid, s.enabled, s.limit_tokens],
    )?;
    Ok(())
}

pub fn put_global(conn: &Connection, s: Setting) -> Result<()> {
    put(conn, GLOBAL, s)
}

/// Turning a chat on also ends a pause.
pub fn put_chat(conn: &Connection, sid: &str, s: Setting) -> Result<()> {
    put(conn, sid, s)?;
    if s.enabled == Some(true) {
        conn.execute("UPDATE autocompact_settings SET paused = 0 WHERE session_id = ?1", params![sid])?;
    }
    Ok(())
}

/// After the owner puts messages back, they are not tucked away again until
/// the owner turns automatic compaction on.
pub fn pause(conn: &Connection, sid: &str) -> Result<()> {
    ensure(conn)?;
    conn.execute(
        "INSERT INTO autocompact_settings (session_id, paused) VALUES (?1, 1)
         ON CONFLICT(session_id) DO UPDATE SET paused = 1",
        params![sid],
    )?;
    Ok(())
}
