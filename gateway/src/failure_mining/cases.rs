//! Regression cases. A case is built from the source row by the gateway,
//! redacted and bounded, shown to the owner, and stored only if the owner
//! sends back the digest of what was shown. Nothing is saved on its own or
//! sent anywhere.

use super::chat_turns;
use super::finder::{clip, scan_all, Limits};
use crate::db::Database;
use crate::sandbox::redact_persisted;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Longest text kept in one field of a case.
pub const MAX_FIELD_BYTES: usize = 1024;
/// Saving stops here. No case is removed to make room.
pub const MAX_CASES: i64 = 200;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS failure_cases (
            id TEXT PRIMARY KEY,
            type_id TEXT NOT NULL,
            origin_table TEXT NOT NULL,
            origin_id TEXT NOT NULL,
            origin_at TEXT NOT NULL,
            app_version TEXT,
            session_id TEXT,
            expected TEXT NOT NULL,
            input_json TEXT NOT NULL,
            created_at TEXT NOT NULL,
            UNIQUE (origin_table, origin_id, type_id)
        );",
    )
}

/// What would be saved.
#[derive(Debug, Clone, Serialize)]
pub struct Draft {
    pub type_id: String,
    pub origin_table: String,
    pub origin_id: String,
    pub origin_at: String,
    pub app_version: Option<String>,
    /// The chat the row belongs to, where it belongs to one.
    pub session_id: Option<String>,
    pub expected: String,
    pub input: Value,
}

impl Draft {
    pub fn digest(&self) -> String {
        let text = serde_json::to_string(self).unwrap_or_default();
        Sha256::digest(text.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Case {
    pub id: String,
    #[serde(flatten)]
    pub draft: Draft,
    pub created_at: String,
}

#[derive(Debug)]
pub enum SaveError {
    NotFound,
    /// The source now gives a different text than the one shown.
    Changed,
    Duplicate,
    Full,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for SaveError {
    fn from(e: anyhow::Error) -> Self {
        SaveError::Other(e)
    }
}

/// Redact, then cut: cutting first could leave half a secret that no longer
/// looks like one.
fn safe(text: &str) -> String {
    clip(&redact_persisted(text), MAX_FIELD_BYTES)
}

fn clean(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(safe(s)),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), clean(v))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(clean).collect()),
        other => other.clone(),
    }
}

/// The case for one finding, or `None` if no such finding is in the rows the
/// scan reads.
pub fn draft(db: &Database, table: &str, row_id: &str, type_id: &str) -> Result<Option<Draft>> {
    let (findings, _) = scan_all(db, Limits::default())?;
    let Some(f) = findings.into_iter().find(|f| f.table == table && f.row_id == row_id && f.type_id == type_id) else {
        return Ok(None);
    };
    let Some(kind) = chat_turns::get(f.type_id) else { return Ok(None) };
    Ok(Some(Draft {
        type_id: f.type_id.into(),
        origin_table: f.table.into(),
        origin_id: f.row_id,
        origin_at: f.at,
        app_version: f.app_version,
        session_id: f.session_id,
        expected: kind.expected.into(),
        input: clean(&f.source),
    }))
}

pub fn save(db: &Database, table: &str, row_id: &str, type_id: &str, digest: &str) -> Result<Case, SaveError> {
    let draft = draft(db, table, row_id, type_id)?.ok_or(SaveError::NotFound)?;
    if draft.digest() != digest {
        return Err(SaveError::Changed);
    }
    let case = Case { id: uuid::Uuid::new_v4().to_string(), draft, created_at: Utc::now().to_rfc3339() };
    let d = &case.draft;
    let blocked = db.with_conn(|c| {
        let exists: i64 = c.query_row(
            "SELECT COUNT(*) FROM failure_cases WHERE origin_table = ?1 AND origin_id = ?2 AND type_id = ?3",
            params![d.origin_table, d.origin_id, d.type_id],
            |r| r.get(0),
        )?;
        if exists > 0 {
            return Ok(Some(SaveError::Duplicate));
        }
        let total: i64 = c.query_row("SELECT COUNT(*) FROM failure_cases", [], |r| r.get(0))?;
        if total >= MAX_CASES {
            return Ok(Some(SaveError::Full));
        }
        c.execute(
            "INSERT INTO failure_cases
             (id, type_id, origin_table, origin_id, origin_at, app_version, session_id, expected, input_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                case.id,
                d.type_id,
                d.origin_table,
                d.origin_id,
                d.origin_at,
                d.app_version,
                d.session_id,
                d.expected,
                d.input.to_string(),
                case.created_at
            ],
        )?;
        Ok(None)
    })?;
    match blocked {
        Some(e) => Err(e),
        None => Ok(case),
    }
}

pub fn list(db: &Database) -> Result<Vec<Case>> {
    db.with_conn(|c| {
        Ok(c.prepare(
            "SELECT id, type_id, origin_table, origin_id, origin_at, app_version, expected, input_json, created_at, session_id
             FROM failure_cases ORDER BY created_at DESC LIMIT ?1",
        )?
        .query_map([MAX_CASES], |r| {
            let input: String = r.get(7)?;
            Ok(Case {
                id: r.get(0)?,
                draft: Draft {
                    type_id: r.get(1)?,
                    origin_table: r.get(2)?,
                    origin_id: r.get(3)?,
                    origin_at: r.get(4)?,
                    app_version: r.get(5)?,
                    session_id: r.get(9)?,
                    expected: r.get(6)?,
                    input: serde_json::from_str(&input).unwrap_or(Value::Null),
                },
                created_at: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
    })
}
