//! Persistence for local model file integrity records (issue #18).
//!
//! One row per model file path the gateway has seen. The logic that decides
//! statuses lives in `crate::model_integrity`; this module only stores rows.

use super::Database;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS model_files (
            path TEXT PRIMARY KEY,
            file_name TEXT NOT NULL,
            size INTEGER NOT NULL,
            mtime_unix INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            gguf_version INTEGER,
            status TEXT NOT NULL,
            expected_sha256 TEXT,
            first_seen TEXT NOT NULL,
            last_checked TEXT NOT NULL,
            detail TEXT NOT NULL
        );
        "#,
    )?;
    Ok(())
}

/// What the gateway knows about one model file.
///
/// `sha256`, `size` and `mtime_unix` are the trusted baseline: what the file
/// looked like when first seen, or when the owner last accepted it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelFileRecord {
    pub path: String,
    pub file_name: String,
    pub size: i64,
    pub mtime_unix: i64,
    pub sha256: String,
    pub gguf_version: Option<i64>,
    /// unverified | verified | changed | mismatch | not_gguf
    pub status: String,
    pub expected_sha256: Option<String>,
    pub first_seen: String,
    pub last_checked: String,
    /// Plain-language explanation of the status.
    pub detail: String,
}

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<ModelFileRecord> {
    Ok(ModelFileRecord {
        path: r.get(0)?,
        file_name: r.get(1)?,
        size: r.get(2)?,
        mtime_unix: r.get(3)?,
        sha256: r.get(4)?,
        gguf_version: r.get(5)?,
        status: r.get(6)?,
        expected_sha256: r.get(7)?,
        first_seen: r.get(8)?,
        last_checked: r.get(9)?,
        detail: r.get(10)?,
    })
}

const COLS: &str = "path, file_name, size, mtime_unix, sha256, gguf_version, status, expected_sha256, first_seen, last_checked, detail";

fn select(conn: &Connection, path: &str) -> rusqlite::Result<Option<ModelFileRecord>> {
    conn.query_row(
        &format!("SELECT {} FROM model_files WHERE path = ?1", COLS),
        params![path],
        row_to_record,
    )
    .optional()
}

fn upsert(conn: &Connection, rec: &ModelFileRecord) -> rusqlite::Result<usize> {
    conn.execute(
        &format!(
            "INSERT INTO model_files ({}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(path) DO UPDATE SET file_name = excluded.file_name, size = excluded.size,
               mtime_unix = excluded.mtime_unix, sha256 = excluded.sha256, gguf_version = excluded.gguf_version,
               status = excluded.status, expected_sha256 = excluded.expected_sha256,
               last_checked = excluded.last_checked, detail = excluded.detail",
            COLS
        ),
        params![
            rec.path,
            rec.file_name,
            rec.size,
            rec.mtime_unix,
            rec.sha256,
            rec.gguf_version,
            rec.status,
            rec.expected_sha256,
            rec.first_seen,
            rec.last_checked,
            rec.detail
        ],
    )
}

impl Database {
    pub fn get_model_file(&self, path: &str) -> Result<Option<ModelFileRecord>> {
        Ok(select(&self.conn.lock().unwrap(), path)?)
    }

    pub fn upsert_model_file(&self, rec: &ModelFileRecord) -> Result<()> {
        upsert(&self.conn.lock().unwrap(), rec)?;
        Ok(())
    }

    /// Read the record of `path` and write what `change` makes of it, in one
    /// transaction. `change` must not use the database.
    pub fn change_model_file(
        &self,
        path: &str,
        change: impl FnOnce(Option<ModelFileRecord>) -> ModelFileRecord,
    ) -> Result<ModelFileRecord> {
        let conn = self.conn.lock().unwrap();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
        let rec = change(select(&tx, path)?);
        upsert(&tx, &rec)?;
        tx.commit()?;
        Ok(rec)
    }

    pub fn list_model_files(&self) -> Result<Vec<ModelFileRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!("SELECT {} FROM model_files ORDER BY file_name", COLS))?;
        let rows = stmt
            .query_map([], row_to_record)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
