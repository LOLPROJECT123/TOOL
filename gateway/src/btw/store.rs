//! The side-question table. The newest `SHOWN` of a chat are listed; older
//! ones stay stored. Storage is bounded per chat and per entry: past either
//! limit a question is still answered, it just isn't saved.

use crate::db::Database;
use rusqlite::{params, Connection};
use serde_json::Value;

pub const SHOWN: i64 = 20;
pub const MAX_PER_CHAT: i64 = 500;
pub const MAX_ENTRY_BYTES: usize = 128 * 1024;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS btw_questions (
            session_id TEXT NOT NULL REFERENCES sessions(id),
            record_json TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_btw_session ON btw_questions(session_id);
        "#,
    )
}

/// `Ok(Some(why))` when a limit kept the entry from being saved.
pub fn save(db: &Database, session_id: &str, record: &Value) -> anyhow::Result<Option<&'static str>> {
    let json = record.to_string();
    if json.len() > MAX_ENTRY_BYTES {
        return Ok(Some("Not saved: this answer and its recorded data are too large to keep."));
    }
    db.with_conn(|c| {
        // One statement, so the count and the insert can't be separated.
        let added = c.execute(
            "INSERT INTO btw_questions (session_id, record_json)
             SELECT ?1, ?2 WHERE (SELECT COUNT(*) FROM btw_questions WHERE session_id = ?1) < ?3",
            params![session_id, json, MAX_PER_CHAT],
        )?;
        Ok((added == 0).then_some("Not saved: this chat already holds the most side questions it can keep."))
    })
}

/// The newest `SHOWN`, newest first.
pub fn list(db: &Database, session_id: &str) -> anyhow::Result<Vec<Value>> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT record_json FROM btw_questions WHERE session_id = ?1 ORDER BY rowid DESC LIMIT ?2")?;
        let rows = st
            .query_map(params![session_id, SHOWN], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.iter().filter_map(|s| serde_json::from_str(s).ok()).collect())
    })
}
