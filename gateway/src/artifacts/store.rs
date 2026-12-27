//! Documents and their versions in the database. Old versions are never
//! changed or dropped: past a bound, saving is refused. The caller says who
//! is saving; the time is taken here.

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

use crate::db::{begin_step, Database};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const MAX_DOCUMENTS: i64 = 500;
pub const MAX_VERSIONS: i64 = 100;
pub const MAX_TITLE: usize = 200;
pub const MAX_NOTE: usize = 200;
pub const MAX_TEXT: usize = 100_000;
/// Text and notes of all versions of all documents together, in bytes.
pub const MAX_TOTAL_BYTES: i64 = 200_000_000;

pub const LOOKS_SECRET: &str = "Not saved: the text holds something that looks like a key or password. Take it out, then save again.";

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Doc,
    Deck,
    Note,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewDocument {
    pub kind: Kind,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewVersion {
    /// The version this one was made from; it has to be the newest.
    pub base_version: i64,
    pub content: String,
    #[serde(default)]
    pub note: String,
    /// Left out, the title stays.
    pub title: Option<String>,
}

#[derive(Serialize)]
pub struct Document {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub version: i64,
    pub created_at: String,
    pub created_by: String,
    pub updated_at: String,
    pub updated_by: String,
}

/// A version without its text.
#[derive(Serialize)]
pub struct VersionInfo {
    pub version: i64,
    pub note: String,
    pub made_at: String,
    pub made_by: String,
}

#[derive(Serialize)]
pub struct Version {
    #[serde(flatten)]
    pub info: VersionInfo,
    pub content: String,
}

pub enum Refusal {
    Bad(String),
    NotFound,
    /// The document is there, that version of it is not.
    NoVersion,
    /// The base version is not the newest.
    Stale,
    /// The same, for a delete.
    StaleDelete,
    /// What was sent is larger than a request may be.
    TooLarge,
    Failed(String),
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        Refusal::Failed(e.to_string())
    }
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS artifacts (
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            title TEXT NOT NULL,
            version INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            created_by TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            updated_by TEXT NOT NULL,
            bytes INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS artifact_versions (
            artifact_id TEXT NOT NULL,
            version INTEGER NOT NULL,
            content TEXT NOT NULL,
            note TEXT NOT NULL,
            made_at TEXT NOT NULL,
            made_by TEXT NOT NULL,
            PRIMARY KEY (artifact_id, version)
        );",
    )
}

/// `work` in one step: all of it, or on a refusal nothing.
fn in_step<T>(db: &Database, work: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    db.with_conn(|conn| {
        let step = begin_step(conn)?;
        let done = work(&step);
        if done.is_ok() {
            step.commit()?;
        }
        Ok(done)
    })
    .map_err(|e| Refusal::Failed(e.to_string()))?
}

/// `work` on one view of the database, without the write lock: a writer is not
/// waited for. The transaction is only ever given up, never committed.
fn in_view<T>(db: &Database, work: impl FnOnce(&Connection) -> Result<T, Refusal>) -> Result<T, Refusal> {
    db.with_conn(|conn| {
        let view = conn.unchecked_transaction()?;
        Ok(work(&view))
    })
    .map_err(|e| Refusal::Failed(e.to_string()))?
}

/// The bounds, and nothing that looks like a key, before anything is stored.
fn check(title: Option<&str>, content: &str, note: &str) -> Result<(), Refusal> {
    let long = |what: &str, text: &str, most: usize| match text.chars().count() > most {
        true => Err(Refusal::Bad(format!("The {what} can be at most {most} characters."))),
        false => Ok(()),
    };
    if let Some(title) = title {
        if title.trim().is_empty() {
            return Err(Refusal::Bad("A title is needed.".into()));
        }
        long("title", title, MAX_TITLE)?;
    }
    long("text", content, MAX_TEXT)?;
    long("note", note, MAX_NOTE)?;
    let marked = |text: &str| crate::sandbox::redact_persisted(text) != text;
    if title.is_some_and(marked) || marked(content) || marked(note) {
        return Err(Refusal::Bad(LOOKS_SECRET.into()));
    }
    Ok(())
}

/// Refuses `more` bytes that would not fit, from the sizes kept in the rows:
/// no text is read to count.
fn room_for(conn: &Connection, more: i64) -> Result<(), Refusal> {
    let held: i64 = conn.query_row("SELECT COALESCE(SUM(bytes), 0) FROM artifacts", [], |r| r.get(0))?;
    if held + more > MAX_TOTAL_BYTES {
        return Err(Refusal::Bad("Not saved: TOOL keeps at most 200 MB of documents. Delete one you no longer need first.".into()));
    }
    Ok(())
}

const COLUMNS: &str = "id, kind, title, version, created_at, created_by, updated_at, updated_by";

fn document(row: &rusqlite::Row<'_>) -> rusqlite::Result<Document> {
    Ok(Document {
        id: row.get(0)?,
        kind: row.get(1)?,
        title: row.get(2)?,
        version: row.get(3)?,
        created_at: row.get(4)?,
        created_by: row.get(5)?,
        updated_at: row.get(6)?,
        updated_by: row.get(7)?,
    })
}

fn find(conn: &Connection, id: &str) -> Result<Document, Refusal> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM artifacts WHERE id = ?1"), [id], document)
        .optional()?
        .ok_or(Refusal::NotFound)
}

fn add_version(conn: &Connection, id: &str, version: i64, content: &str, note: &str, at: &str, by: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO artifact_versions (artifact_id, version, content, note, made_at, made_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, version, content, note, at, by],
    )?;
    Ok(())
}

pub fn create(db: &Database, new: NewDocument, by: &str) -> Result<Document, Refusal> {
    check(Some(&new.title), &new.content, &new.note)?;
    let kind = match new.kind {
        Kind::Doc => "doc",
        Kind::Deck => "deck",
        Kind::Note => "note",
    };
    in_step(db, |conn| {
        let held: i64 = conn.query_row("SELECT COUNT(*) FROM artifacts", [], |r| r.get(0))?;
        if held >= MAX_DOCUMENTS {
            return Err(Refusal::Bad(format!("Not saved: TOOL keeps at most {MAX_DOCUMENTS} documents. Delete one you no longer need first.")));
        }
        let bytes = (new.content.len() + new.note.len()) as i64;
        room_for(conn, bytes)?;
        let (id, at) = (uuid::Uuid::new_v4().to_string(), chrono::Utc::now().to_rfc3339());
        conn.execute(
            &format!("INSERT INTO artifacts ({COLUMNS}, bytes) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?4, ?5, ?6)"),
            params![id, kind, new.title.trim(), at, by, bytes],
        )?;
        add_version(conn, &id, 1, &new.content, &new.note, &at, by)?;
        find(conn, &id)
    })
}

pub fn save(db: &Database, id: &str, new: NewVersion, by: &str) -> Result<Document, Refusal> {
    check(new.title.as_deref(), &new.content, &new.note)?;
    in_step(db, |conn| {
        let current = find(conn, id)?;
        if new.base_version != current.version {
            return Err(Refusal::Stale);
        }
        if current.version >= MAX_VERSIONS {
            return Err(Refusal::Bad(format!("Not saved: this document has {MAX_VERSIONS} versions, the most TOOL keeps. Make a new document to go on.")));
        }
        let bytes = (new.content.len() + new.note.len()) as i64;
        room_for(conn, bytes)?;
        let (version, at) = (current.version + 1, chrono::Utc::now().to_rfc3339());
        let title = new.title.as_deref().map_or(current.title.as_str(), str::trim);
        add_version(conn, id, version, &new.content, &new.note, &at, by)?;
        conn.execute(
            "UPDATE artifacts SET title = ?2, version = ?3, updated_at = ?4, updated_by = ?5, bytes = bytes + ?6 WHERE id = ?1",
            params![id, title, version, at, by, bytes],
        )?;
        find(conn, id)
    })
}

/// Every document, without its text; the last saved first.
pub fn list(db: &Database) -> Result<Vec<Document>, Refusal> {
    // One statement: it needs no transaction of its own.
    let rows = db.with_conn(|conn| {
        let mut all = conn.prepare(&format!("SELECT {COLUMNS} FROM artifacts ORDER BY updated_at DESC, id"))?;
        let rows = all.query_map([], document)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    });
    rows.map_err(|e| Refusal::Failed(e.to_string()))
}

fn info(row: &rusqlite::Row<'_>) -> rusqlite::Result<VersionInfo> {
    Ok(VersionInfo { version: row.get(0)?, note: row.get(1)?, made_at: row.get(2)?, made_by: row.get(3)? })
}

/// A document, its newest text, and its versions without their text.
pub fn read(db: &Database, id: &str) -> Result<(Document, String, Vec<VersionInfo>), Refusal> {
    in_view(db, |conn| {
        let found = find(conn, id)?;
        let newest = conn.query_row(
            "SELECT content FROM artifact_versions WHERE artifact_id = ?1 AND version = ?2",
            params![id, found.version],
            |r| r.get(0),
        )?;
        let mut all = conn.prepare("SELECT version, note, made_at, made_by FROM artifact_versions WHERE artifact_id = ?1 ORDER BY version")?;
        let versions = all.query_map([id], info)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((found, newest, versions))
    })
}

/// One version with its text.
pub fn read_version(db: &Database, id: &str, version: i64) -> Result<Version, Refusal> {
    in_view(db, |conn| {
        find(conn, id)?;
        conn.query_row(
            "SELECT version, note, made_at, made_by, content FROM artifact_versions WHERE artifact_id = ?1 AND version = ?2",
            params![id, version],
            |r| Ok(Version { info: info(r)?, content: r.get(4)? }),
        )
        .optional()?
        .ok_or(Refusal::NoVersion)
    })
}

/// `base_version` is the version the owner decided on; a newer one is kept.
pub fn delete(db: &Database, id: &str, base_version: i64) -> Result<(), Refusal> {
    in_step(db, |conn| {
        if find(conn, id)?.version != base_version {
            return Err(Refusal::StaleDelete);
        }
        conn.execute("DELETE FROM artifact_versions WHERE artifact_id = ?1", [id])?;
        conn.execute("DELETE FROM artifacts WHERE id = ?1", [id])?;
        Ok(())
    })
}
