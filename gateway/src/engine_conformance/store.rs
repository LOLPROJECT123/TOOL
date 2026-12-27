//! What the checks found, kept until the owner deletes it.

use super::checks::Outcome;
use crate::db::Database;
use crate::engine_host::ask::Server;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How many rows the page is given, newest first.
const SHOWN: i64 = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckResult {
    pub check: String,
    pub outcome: Outcome,
    /// TOOL's own words.
    pub note: String,
    /// Tries made: 0 to 2. A try of the pictures check is up to two requests.
    pub tries: u8,
    /// The two tries ended differently.
    pub differed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Done,
    Cancelled,
    /// The server stopped, or TOOL did, before the last check.
    EndedEarly,
}

impl State {
    fn text(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Done => "done",
            State::Cancelled => "cancelled",
            State::EndedEarly => "ended_early",
        }
    }

    fn from(text: &str) -> State {
        match text {
            "running" => State::Running,
            "done" => State::Done,
            "cancelled" => State::Cancelled,
            _ => State::EndedEarly,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub id: String,
    pub sha256: String,
    pub model_name: String,
    pub program: String,
    pub version: Option<String>,
    pub settings: Value,
    pub results: Vec<CheckResult>,
    pub state: State,
    pub started_at: String,
}

pub(crate) fn migrate(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS engine_checks (
            id TEXT PRIMARY KEY,
            model_sha256 TEXT NOT NULL,
            model_name TEXT NOT NULL,
            program TEXT NOT NULL,
            version TEXT,
            settings TEXT NOT NULL,
            results TEXT NOT NULL,
            state TEXT NOT NULL,
            started_at TEXT NOT NULL,
            finished_at TEXT
        );",
    )?;
    Ok(())
}

/// What the server was started with, as far as it can change what it does.
pub fn settings_of(server: &Server) -> Value {
    let mut settings = serde_json::to_value(&server.settings).unwrap_or(Value::Null);
    if let Some(fields) = settings.as_object_mut() {
        // Named by their own columns, or no setting of the engine.
        for name in ["program", "model_id", "sha256"] {
            fields.remove(name);
        }
        fields.insert("cache_ram_used_mib".into(), server.cache_ram_mib.into());
    }
    settings
}

pub fn begin(db: &Database, id: &str, server: &Server) -> anyhow::Result<()> {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO engine_checks
             (id, model_sha256, model_name, program, version, settings, results, state, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]', 'running', ?7)",
            params![
                id,
                server.sha256,
                server.model_name,
                server.program,
                server.version,
                settings_of(server).to_string(),
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    })
}

pub fn save(db: &Database, id: &str, results: &[CheckResult], state: State) -> anyhow::Result<()> {
    let results = serde_json::to_string(results)?;
    let finished = (state != State::Running).then(|| Utc::now().to_rfc3339());
    db.with_conn(|c| {
        c.execute(
            "UPDATE engine_checks SET results = ?2, state = ?3, finished_at = ?4 WHERE id = ?1",
            params![id, results, state.text(), finished],
        )?;
        Ok(())
    })
}

pub fn list(db: &Database) -> anyhow::Result<Vec<Row>> {
    db.with_conn(|c| {
        let mut statement = c.prepare(
            "SELECT id, model_sha256, model_name, program, version, settings, results, state, started_at
             FROM engine_checks ORDER BY started_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = statement
            .query_map(params![SHOWN], |r| {
                Ok(Row {
                    id: r.get(0)?,
                    sha256: r.get(1)?,
                    model_name: r.get(2)?,
                    program: r.get(3)?,
                    version: r.get(4)?,
                    settings: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or(Value::Null),
                    results: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
                    state: State::from(&r.get::<_, String>(7)?),
                    started_at: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

/// How many runs are stored.
pub fn count(db: &Database) -> anyhow::Result<u64> {
    db.with_conn(|c| {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM engine_checks", [], |r| r.get(0))?;
        Ok(n.max(0) as u64)
    })
}

/// `false`: there was no such row.
pub fn delete(db: &Database, id: &str) -> anyhow::Result<bool> {
    db.with_conn(|c| Ok(c.execute("DELETE FROM engine_checks WHERE id = ?1", params![id])? > 0))
}
