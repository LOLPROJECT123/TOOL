//! The table `model_downloads`: one row per download, kept after success as
//! the record of where a file came from. Search words and results are not
//! stored.

use crate::db::Database;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::HashSet;

pub const DOWNLOADING: &str = "downloading";
pub const CHECKING: &str = "checking";
pub const PAUSED: &str = "paused";
pub const CANCELLED: &str = "cancelled";
pub const FAILED: &str = "failed";
pub const DONE: &str = "done";
pub const RESTARTED: &str = "TOOL was restarted.";

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS model_downloads (
            id TEXT PRIMARY KEY,
            repo TEXT NOT NULL,
            revision TEXT NOT NULL,
            file TEXT NOT NULL,
            size INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            license TEXT NOT NULL,
            license_accepted_at TEXT NOT NULL,
            state TEXT NOT NULL,
            bytes_done INTEGER NOT NULL DEFAULT 0,
            final_path TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub id: String,
    pub repo: String,
    pub revision: String,
    pub file: String,
    pub size: i64,
    pub sha256: String,
    /// As the publisher states it.
    pub license: String,
    pub license_accepted_at: String,
    pub state: String,
    pub bytes_done: i64,
    pub final_path: String,
    pub reason: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Row {
    pub fn running(&self) -> bool {
        self.state == DOWNLOADING || self.state == CHECKING
    }
}

const COLUMNS: &str = "id, repo, revision, file, size, sha256, license, license_accepted_at, state, bytes_done, \
                       final_path, reason, created_at, updated_at";

fn read(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        repo: r.get(1)?,
        revision: r.get(2)?,
        file: r.get(3)?,
        size: r.get(4)?,
        sha256: r.get(5)?,
        license: r.get(6)?,
        license_accepted_at: r.get(7)?,
        state: r.get(8)?,
        bytes_done: r.get(9)?,
        final_path: r.get(10)?,
        reason: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

pub fn now() -> String {
    Utc::now().to_rfc3339()
}

pub fn insert(db: &Database, row: &Row) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            &format!("INSERT INTO model_downloads ({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)"),
            params![
                row.id,
                row.repo,
                row.revision,
                row.file,
                row.size,
                row.sha256,
                row.license,
                row.license_accepted_at,
                row.state,
                row.bytes_done,
                row.final_path,
                row.reason,
                row.created_at,
                row.updated_at
            ],
        )?;
        Ok(())
    })
}

pub fn get(db: &Database, id: &str) -> Result<Option<Row>> {
    db.with_conn(|c| {
        Ok(c.query_row(&format!("SELECT {COLUMNS} FROM model_downloads WHERE id = ?1"), [id], read).optional()?)
    })
}

/// Newest first.
pub fn list(db: &Database) -> Result<Vec<Row>> {
    db.with_conn(|c| {
        let mut q = c.prepare(&format!("SELECT {COLUMNS} FROM model_downloads ORDER BY created_at DESC"))?;
        let rows = q.query_map([], read)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// An unfinished download that would end at `final_path`.
pub fn unfinished_at(db: &Database, final_path: &str) -> Result<Option<Row>> {
    // On Linux two spellings are two files.
    let same = if cfg!(any(windows, target_os = "macos")) { "lower(final_path) = lower(?1)" } else { "final_path = ?1" };
    db.with_conn(|c| {
        Ok(c.query_row(
            &format!("SELECT {COLUMNS} FROM model_downloads WHERE {same} AND state <> ?2"),
            [final_path, DONE],
            read,
        )
        .optional()?)
    })
}

pub fn set_state(db: &Database, id: &str, state: &str, reason: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE model_downloads SET state = ?2, reason = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, state, reason, now()],
        )?;
        Ok(())
    })
}

pub fn set_bytes(db: &Database, id: &str, bytes: u64) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE model_downloads SET bytes_done = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, bytes as i64, now()],
        )?;
        Ok(())
    })
}

pub fn remove(db: &Database, id: &str) -> Result<()> {
    db.with_conn(|c| {
        c.execute("DELETE FROM model_downloads WHERE id = ?1", [id])?;
        Ok(())
    })
}

/// A row that says it is running when nothing is, is paused. Nothing starts
/// again by itself. `alive`: this TOOL or another one is at it.
pub fn pause_orphans(db: &Database, alive: impl Fn(&Row) -> bool) -> Result<()> {
    for row in list(db)?.into_iter().filter(|r| r.running() && !alive(r)) {
        db.with_conn(|c| {
            // Only if it still says it is running.
            c.execute(
                "UPDATE model_downloads SET state = ?2, reason = ?3, updated_at = ?4 WHERE id = ?1 AND state IN (?5, ?6)",
                params![row.id, PAUSED, RESTARTED, now(), DOWNLOADING, CHECKING],
            )?;
            Ok(())
        })?;
    }
    Ok(())
}

/// A finished row still saying its SHA-256 is being recorded, when nothing
/// records it: TOOL was stopped in between.
pub fn end_preparing(db: &Database, recording: &HashSet<String>, preparing: &str, reason: &str) -> Result<()> {
    for row in list(db)?.into_iter().filter(|r| r.state == DONE && r.reason == preparing && !recording.contains(&r.id)) {
        set_state(db, &row.id, DONE, reason)?;
    }
    Ok(())
}
