//! The stored measurements. A row is written as `running` when a measurement
//! starts. One left so by an earlier gateway reads as `ended_early`, never as a
//! result. Nothing is deleted by TOOL.

use super::report::Figures;
use crate::db::Database;
use crate::engine_host::settings::Saved;
use rusqlite::{params, Connection, OptionalExtension};

/// Rows the list answers with, newest first.
const LIST_LIMIT: i64 = 100;

pub(crate) fn migrate(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS engine_measurements (
            id TEXT PRIMARY KEY,
            instance TEXT NOT NULL,
            created_at TEXT NOT NULL,
            state TEXT NOT NULL,
            note TEXT,
            model_id TEXT NOT NULL,
            model_sha256 TEXT NOT NULL,
            model_name TEXT NOT NULL,
            program TEXT NOT NULL,
            version TEXT,
            settings_a TEXT NOT NULL,
            settings_b TEXT,
            figures_a TEXT,
            figures_b TEXT
        );",
    )?;
    Ok(())
}

pub(super) struct Entry {
    pub id: String,
    pub instance: String,
    pub created_at: String,
    pub state: String,
    pub note: Option<String>,
    /// The recorded file, as `model_id_of` names it.
    pub model_id: String,
    pub model_sha256: String,
    pub model_name: String,
    pub program: String,
    pub version: Option<String>,
    pub settings_a: Saved,
    pub settings_b: Option<Saved>,
    pub figures_a: Option<Figures>,
    pub figures_b: Option<Figures>,
}

pub(super) fn insert(db: &Database, e: &Entry) -> anyhow::Result<()> {
    let a = serde_json::to_string(&e.settings_a)?;
    let b = e.settings_b.as_ref().map(serde_json::to_string).transpose()?;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO engine_measurements
             (id, instance, created_at, state, model_id, model_sha256, model_name, program, version, settings_a, settings_b)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![e.id, e.instance, e.created_at, e.state, e.model_id, e.model_sha256, e.model_name, e.program, e.version, a, b],
        )?;
        Ok(())
    })
}

pub(super) fn finish(
    db: &Database,
    id: &str,
    state: &str,
    note: Option<&str>,
    a: Option<&Figures>,
    b: Option<&Figures>,
) -> anyhow::Result<()> {
    let a = a.map(serde_json::to_string).transpose()?;
    let b = b.map(serde_json::to_string).transpose()?;
    db.with_conn(|c| {
        c.execute(
            "UPDATE engine_measurements SET state = ?2, note = ?3, figures_a = ?4, figures_b = ?5 WHERE id = ?1",
            params![id, state, note, a, b],
        )?;
        Ok(())
    })
}

pub(super) fn list(db: &Database) -> anyhow::Result<Vec<Entry>> {
    db.with_conn(|c| {
        let mut q = c.prepare(
            "SELECT id, instance, created_at, state, note, model_id, model_sha256, model_name, program, version,
                    settings_a, settings_b, figures_a, figures_b
             FROM engine_measurements ORDER BY created_at DESC, id LIMIT ?1",
        )?;
        let rows = q.query_map([LIST_LIMIT], |r| {
            let text = |i: usize| r.get::<_, Option<String>>(i);
            // A row changed outside TOOL has no figures and no settings.
            let settings = |t: Option<String>| t.and_then(|t| serde_json::from_str::<Saved>(&t).ok());
            let figures = |t: Option<String>| t.and_then(|t| serde_json::from_str::<Figures>(&t).ok());
            Ok(Entry {
                id: r.get(0)?,
                instance: r.get(1)?,
                created_at: r.get(2)?,
                state: r.get(3)?,
                note: r.get(4)?,
                model_id: r.get(5)?,
                model_sha256: r.get(6)?,
                model_name: r.get(7)?,
                program: r.get(8)?,
                version: r.get(9)?,
                settings_a: settings(text(10)?).unwrap_or_default(),
                settings_b: settings(text(11)?),
                figures_a: figures(text(12)?),
                figures_b: figures(text(13)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

/// `false`: there was none.
pub(super) fn delete(db: &Database, id: &str) -> anyhow::Result<bool> {
    db.with_conn(|c| {
        let found: Option<i64> =
            c.query_row("SELECT 1 FROM engine_measurements WHERE id = ?1", params![id], |r| r.get(0)).optional()?;
        c.execute("DELETE FROM engine_measurements WHERE id = ?1", params![id])?;
        Ok(found.is_some())
    })
}
