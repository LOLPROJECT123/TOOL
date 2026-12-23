//! The queue's two tables. Queue text is chat content: it stays here, and a
//! row that was sent keeps only its client key.

use crate::db::Database;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::Serialize;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_queue (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            client_key TEXT NOT NULL,
            position INTEGER NOT NULL,
            state TEXT NOT NULL,
            mode TEXT NOT NULL,
            text TEXT NOT NULL,
            provider TEXT NOT NULL,
            model_id TEXT NOT NULL,
            endpoint TEXT,
            privacy_class TEXT NOT NULL,
            explanation_level TEXT NOT NULL,
            note TEXT,
            event_id TEXT,
            created_at TEXT NOT NULL,
            UNIQUE (session_id, client_key)
        );
        CREATE TABLE IF NOT EXISTS chat_queue_paused (
            session_id TEXT PRIMARY KEY,
            reason TEXT NOT NULL
        );",
    )
}

/// How the user asked for a message to be sent. `SendNow` behaves like
/// `Interrupt` while a chat turn is a single model call.
pub const MODE_QUEUE: &str = "queue";
pub const MODE_INTERRUPT: &str = "interrupt";
pub const MODE_SEND_NOW: &str = "send_now";

pub const QUEUED: &str = "queued";
pub const SENDING: &str = "sending";
pub const UNSURE: &str = "unsure";

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: String,
    pub state: String,
    pub mode: String,
    pub text: String,
    pub provider: String,
    pub model_id: String,
    #[serde(skip)]
    pub endpoint: Option<String>,
    pub privacy_class: String,
    pub explanation_level: String,
    pub note: Option<String>,
    #[serde(skip)]
    pub event_id: Option<String>,
}

const COLS: &str = "id, state, mode, text, provider, model_id, endpoint, privacy_class, explanation_level, note, event_id";

fn item(r: &Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        state: r.get(1)?,
        mode: r.get(2)?,
        text: r.get(3)?,
        provider: r.get(4)?,
        model_id: r.get(5)?,
        endpoint: r.get(6)?,
        privacy_class: r.get(7)?,
        explanation_level: r.get(8)?,
        note: r.get(9)?,
        event_id: r.get(10)?,
    })
}

/// Messages not yet sent, in the order they will go.
pub fn pending(db: &Database, session_id: &str) -> Result<Vec<Item>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {COLS} FROM chat_queue WHERE session_id = ?1 AND state <> 'sent' ORDER BY position, created_at"
        ))?;
        let rows = stmt.query_map(params![session_id], item)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Has this client key been used in this chat (sent or not)?
pub fn known_key(db: &Database, session_id: &str, client_key: &str) -> Result<bool> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT 1 FROM chat_queue WHERE session_id = ?1 AND client_key = ?2",
            params![session_id, client_key],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
    })
}

pub struct New<'a> {
    pub session_id: &'a str,
    pub client_key: &'a str,
    pub mode: &'a str,
    pub text: &'a str,
    pub provider: &'a str,
    pub model_id: &'a str,
    pub endpoint: Option<&'a str>,
    pub privacy_class: &'a str,
    pub explanation_level: &'a str,
}

/// Add a message at the end. A client key already used adds nothing.
pub fn insert(db: &Database, n: &New) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "INSERT OR IGNORE INTO chat_queue
             (id, session_id, client_key, position, state, mode, text, provider, model_id, endpoint, privacy_class, explanation_level, created_at)
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(position), 0) + 1 FROM chat_queue WHERE session_id = ?2),
                     'queued', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                uuid::Uuid::new_v4().to_string(),
                n.session_id,
                n.client_key,
                n.mode,
                n.text,
                n.provider,
                n.model_id,
                n.endpoint,
                n.privacy_class,
                n.explanation_level,
                chrono::Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    })
}

/// Take one queued message for sending. Only one caller can win.
pub fn claim(db: &Database, id: &str) -> Result<bool> {
    db.with_conn(|c| {
        Ok(c.execute("UPDATE chat_queue SET state = 'sending', note = NULL WHERE id = ?1 AND state = 'queued'", params![id])? == 1)
    })
}

pub fn mark_sent(db: &Database, id: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute("UPDATE chat_queue SET state = 'sent', text = '', note = NULL, endpoint = NULL WHERE id = ?1", params![id])?;
        Ok(())
    })
}

/// Undo a claim when nothing was written: the item keeps how it was asked for.
pub fn unclaim(db: &Database, id: &str, event_id: Option<&str>) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE chat_queue SET state = 'queued', event_id = ?2 WHERE id = ?1 AND state = 'sending'",
            params![id, event_id],
        )?;
        Ok(())
    })
}

/// The line already in the chat is being answered again, so it now belongs to
/// this attempt.
pub fn reusing(db: &Database, id: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute("UPDATE chat_queue SET event_id = NULL WHERE id = ?1", params![id])?;
        Ok(())
    })
}

/// Back in the queue (or unsure), in line where it was, as an ordinary item.
pub fn put_back(db: &Database, id: &str, state: &str, note: Option<&str>, event_id: Option<&str>) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE chat_queue SET state = ?2, mode = 'queue', note = ?3, event_id = ?4 WHERE id = ?1 AND state <> 'sent'",
            params![id, state, note, event_id],
        )?;
        Ok(())
    })
}

/// Change the words of a waiting message. False once it started.
pub fn edit(db: &Database, session_id: &str, id: &str, text: &str) -> Result<bool> {
    db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE chat_queue SET text = ?3, note = NULL, event_id = NULL WHERE session_id = ?1 AND id = ?2 AND state = 'queued'",
            params![session_id, id, text],
        )? == 1)
    })
}

/// Remove one waiting message, or all of them when `id` is None.
pub fn remove(db: &Database, session_id: &str, id: Option<&str>) -> Result<usize> {
    db.with_conn(|c| {
        Ok(c.execute(
            "DELETE FROM chat_queue WHERE session_id = ?1 AND (?2 IS NULL OR id = ?2) AND state IN ('queued', 'unsure')",
            params![session_id, id],
        )?)
    })
}

/// Put the listed waiting messages in this order.
pub fn reorder(db: &Database, session_id: &str, ids: &[String]) -> Result<()> {
    db.with_conn(|c| {
        // All or nothing: a half-done order is neither the old one nor the new one.
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        for (n, id) in ids.iter().enumerate() {
            tx.execute(
                "UPDATE chat_queue SET position = ?3 WHERE session_id = ?1 AND id = ?2 AND state <> 'sent'",
                params![session_id, id, n as i64 + 1],
            )?;
        }
        Ok(tx.commit()?)
    })
}

/// Move a waiting message to the front and mark how it was asked for.
pub fn move_first(db: &Database, session_id: &str, id: &str, mode: &str) -> Result<bool> {
    db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE chat_queue SET mode = ?3,
                position = (SELECT MIN(position) - 1 FROM chat_queue WHERE session_id = ?1)
             WHERE session_id = ?1 AND id = ?2 AND state = 'queued'",
            params![session_id, id, mode],
        )? == 1)
    })
}

/// Nothing waiting may jump a new pause.
pub fn calm(db: &Database, session_id: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute("UPDATE chat_queue SET mode = 'queue' WHERE session_id = ?1 AND state = 'queued'", params![session_id])?;
        Ok(())
    })
}

pub fn id_for_key(db: &Database, session_id: &str, client_key: &str) -> Result<Option<String>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT id FROM chat_queue WHERE session_id = ?1 AND client_key = ?2",
            params![session_id, client_key],
            |r| r.get(0),
        )
        .optional()?)
    })
}

pub fn paused(db: &Database, session_id: &str) -> Result<Option<String>> {
    db.with_conn(|c| {
        Ok(c.query_row("SELECT reason FROM chat_queue_paused WHERE session_id = ?1", params![session_id], |r| r.get(0))
            .optional()?)
    })
}

pub fn set_paused(db: &Database, session_id: &str, reason: Option<&str>) -> Result<()> {
    db.with_conn(|c| {
        match reason {
            Some(r) => c.execute(
                "INSERT INTO chat_queue_paused (session_id, reason) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET reason = ?2",
                params![session_id, r],
            )?,
            None => c.execute("DELETE FROM chat_queue_paused WHERE session_id = ?1", params![session_id])?,
        };
        Ok(())
    })
}
