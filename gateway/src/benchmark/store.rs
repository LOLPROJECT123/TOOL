//! Runs and trials in SQLite. A trial is written as soon as it finishes.
//! Rows hold no prompt, expected answer, endpoint URL or key; a reply is
//! kept as its SHA-256 and a redacted excerpt of at most 2 KB. The owner can
//! read those excerpts after a run ends, and a stored error reason may name a
//! local host and port.

use crate::db::Database;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

pub const MAX_EXCERPT_BYTES: usize = 2 * 1024;
/// Format of a stored trial. A row written in a later format is not read.
pub const TRIAL_FORMAT: u32 = 1;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS eval_runs (
            id TEXT PRIMARY KEY,
            status TEXT NOT NULL,
            message TEXT,
            created_at TEXT NOT NULL,
            finished_at TEXT,
            total_trials INTEGER NOT NULL,
            tokens_used INTEGER NOT NULL DEFAULT 0,
            provenance_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS eval_trials (
            run_id TEXT NOT NULL,
            arm TEXT NOT NULL,
            task_id TEXT NOT NULL,
            trial INTEGER NOT NULL,
            record_json TEXT NOT NULL,
            PRIMARY KEY (run_id, arm, task_id, trial)
        );
        "#,
    )
}

/// One trial as stored.
#[derive(Debug, Clone, Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct Trial {
    pub format: u32,
    pub category: String,
    /// SHA-256 of the prompt asked, so a later task text is not shown for it.
    pub prompt_sha256: String,
    pub arm: String,
    pub task_id: String,
    pub trial: u32,
    /// passed | failed | not_graded | error | declined | stopped
    pub outcome: String,
    pub reason: String,
    pub malformed: bool,
    pub calls: u32,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    pub cache_write_tokens: i64,
    /// Prompt tokens of the calls that reported cache use (the hit rate's base).
    pub cache_input_tokens: i64,
    /// False when any call's token counts are an upper bound.
    pub usage_reported: bool,
    /// False when any call did not report cache use.
    pub cache_reported: bool,
    /// Reported prompt tokens of the first call, if reported.
    pub first_input_tokens: Option<i64>,
    pub cost_usd: f64,
    pub cost_source: String,
    pub ms: f64,
    pub reply_sha256: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunRow {
    pub id: String,
    pub status: String,
    pub message: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub total_trials: i64,
    pub tokens_used: i64,
    pub provenance: Value,
}

pub fn insert_run(db: &Database, id: &str, total_trials: i64, provenance: &Value) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO eval_runs (id, status, created_at, total_trials, provenance_json) VALUES (?1, 'running', ?2, ?3, ?4)",
            params![id, Utc::now().to_rfc3339(), total_trials, provenance.to_string()],
        )?;
        Ok(())
    })
}

pub fn insert_trial(db: &Database, run_id: &str, t: &Trial, tokens_used: i64) -> Result<()> {
    let record = serde_json::to_string(t)?;
    db.with_conn(|c| {
        c.execute(
            "INSERT OR REPLACE INTO eval_trials (run_id, arm, task_id, trial, record_json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run_id, t.arm, t.task_id, t.trial, record],
        )?;
        c.execute("UPDATE eval_runs SET tokens_used = ?2 WHERE id = ?1", params![run_id, tokens_used])?;
        Ok(())
    })
}

pub fn finish_run(db: &Database, id: &str, status: &str, message: Option<&str>, tokens_used: i64, served: &[String]) -> Result<()> {
    db.with_conn(|c| {
        let raw: String = c.query_row("SELECT provenance_json FROM eval_runs WHERE id = ?1", params![id], |r| r.get(0))?;
        let mut provenance: Value = serde_json::from_str(&raw)?;
        let now = Utc::now().to_rfc3339();
        // Only ids that differ from what was asked for: the gateway cannot
        // tell a server that repeats the id from one that says nothing.
        provenance["served_model_ids"] = json!(served);
        provenance["ended_at"] = json!(now);
        c.execute(
            "UPDATE eval_runs SET status = ?2, message = ?3, finished_at = ?4, tokens_used = ?5, provenance_json = ?6 WHERE id = ?1",
            params![id, status, message, now, tokens_used, provenance.to_string()],
        )?;
        Ok(())
    })
}

const RUN_COLS: &str = "id, status, message, created_at, finished_at, total_trials, tokens_used, provenance_json";

fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    let provenance: String = r.get(7)?;
    Ok(RunRow {
        id: r.get(0)?,
        status: r.get(1)?,
        message: r.get(2)?,
        created_at: r.get(3)?,
        finished_at: r.get(4)?,
        total_trials: r.get(5)?,
        tokens_used: r.get(6)?,
        provenance: serde_json::from_str(&provenance).unwrap_or(Value::Null),
    })
}

pub fn get_run(db: &Database, id: &str) -> Result<Option<RunRow>> {
    db.with_conn(|c| {
        Ok(c.query_row(&format!("SELECT {RUN_COLS} FROM eval_runs WHERE id = ?1"), params![id], run_row).optional()?)
    })
}

pub fn list_runs(db: &Database) -> Result<Vec<RunRow>> {
    db.with_conn(|c| {
        Ok(c.prepare(&format!("SELECT {RUN_COLS} FROM eval_runs ORDER BY created_at DESC LIMIT 20"))?
            .query_map([], run_row)?
            .collect::<rusqlite::Result<_>>()?)
    })
}

/// Up to `limit` runs, newest first, leaving out the run with id `going`
/// (empty when none is running).
pub fn runs_other_than(db: &Database, going: &str, limit: usize) -> Result<Vec<RunRow>> {
    db.with_conn(|c| {
        Ok(c.prepare(&format!("SELECT {RUN_COLS} FROM eval_runs WHERE id != ?1 ORDER BY created_at DESC, id LIMIT ?2"))?
            .query_map(params![going, limit as i64], run_row)?
            .collect::<rusqlite::Result<_>>()?)
    })
}

/// The readable trials of a run, and how many rows could not be read.
pub fn trials(db: &Database, run_id: &str) -> Result<(Vec<Trial>, usize)> {
    db.with_conn(|c| {
        let rows: Vec<String> = c
            .prepare("SELECT record_json FROM eval_trials WHERE run_id = ?1 ORDER BY task_id, arm, trial")?
            .query_map(params![run_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let read: Vec<Trial> = rows
            .iter()
            .filter_map(|s| serde_json::from_str::<Trial>(s).ok())
            .filter(|t| t.format <= TRIAL_FORMAT && !t.task_id.is_empty() && !t.outcome.is_empty())
            .filter(|t| super::stats::ARMS.contains(&t.arm.as_str()))
            .collect();
        let unreadable = rows.len() - read.len();
        Ok((read, unreadable))
    })
}

/// Up to `limit` runs whose stored record holds `text`, newest first,
/// leaving out the first `skip`. A rough filter: the caller reads the record
/// to see where the text stands.
pub fn runs_naming(db: &Database, text: &str, skip: usize, limit: usize) -> Result<Vec<RunRow>> {
    db.with_conn(|c| {
        Ok(c.prepare(&format!(
            "SELECT {RUN_COLS} FROM eval_runs WHERE instr(provenance_json, ?1) > 0 \
             ORDER BY created_at DESC, id LIMIT ?2 OFFSET ?3"
        ))?
        .query_map(params![text, limit as i64, skip as i64], run_row)?
        .collect::<rusqlite::Result<_>>()?)
    })
}

pub fn trial_count(db: &Database, run_id: &str) -> Result<i64> {
    db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM eval_trials WHERE run_id = ?1", params![run_id], |r| r.get(0))?))
}

/// What a run has spent or holds reserved, from the spending ledger: the same
/// sum the spend gate compares with a cap. Reservations of calls that were in
/// flight when the gateway stopped stay counted.
pub fn spent_usd(db: &Database, spend_run_id: &str) -> Result<f64> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT COALESCE(SUM(CASE WHEN status = 'settled' THEN COALESCE(actual_usd, reserved_usd) ELSE reserved_usd END), 0.0)
             FROM spend_ledger WHERE run_id = ?1 AND paid = 1",
            params![spend_run_id],
            |r| r.get(0),
        )?)
    })
}

/// Rows saved by the old benchmark. Their scores were not measured, so only
/// what identifies them is returned. The rows are never changed.
pub fn legacy_runs(db: &Database) -> Result<Vec<Value>> {
    db.with_conn(|c| {
        let rows: Vec<(String, String, String, String)> = c
            .prepare("SELECT id, suite, payload_json, created_at FROM benchmark_runs ORDER BY created_at DESC LIMIT 20")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .map(|(id, suite, payload, created_at)| {
                let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
                let text = |k: &str| p[k].as_str().map(|s| s.chars().take(200).collect::<String>());
                json!({ "id": id, "measured": false, "suite": suite, "created_at": created_at,
                        "provider": text("provider"), "model_id": text("model_id") })
            })
            .collect())
    })
}
