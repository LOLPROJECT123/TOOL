//! One row for each run of an outside agent program (#31): who, which model,
//! the limits, how it ended and counts. No column holds the task, a prompt, a
//! reply, a file name or an error text.
//!
//! The audit log is written before the row: without that entry nothing is run.
#![cfg_attr(not(test), allow(dead_code))] // Nothing starts a run until the routes exist.

use crate::agents::channel::{Cause, End, Limits, Tally};
use crate::db::Database;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::LazyLock;

/// Audit `tool_name` of a run's entries.
pub const AUDIT_TOOL: &str = "agent_run";
const NO_AUDIT: &str = "TOOL could not write the audit log, so nothing was run.";
const NO_ROW: &str = "TOOL could not record the run, so nothing was run.";
const BAD_KEY: &str = "This request key is not in the expected form, so nothing was run.";
/// A request key is 128 random bits written as lowercase hex, so the column
/// holds no other text.
const KEY_LEN: usize = 32;

/// New at every start of the gateway, and on the rows it makes.
static THIS_START: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().to_string());

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_runs (
            id TEXT PRIMARY KEY,
            started_by TEXT NOT NULL,
            adapter TEXT NOT NULL,
            adapter_version TEXT,
            session_id TEXT NOT NULL,
            principal_id TEXT NOT NULL,
            worktree_id TEXT,
            provider TEXT NOT NULL,
            model_id TEXT NOT NULL,
            sandbox_mode TEXT NOT NULL,
            max_seconds INTEGER NOT NULL,
            max_calls INTEGER NOT NULL,
            max_tokens INTEGER NOT NULL,
            max_reply_tokens INTEGER NOT NULL,
            max_usd REAL NOT NULL,
            state TEXT NOT NULL,
            refused_for TEXT,
            created_at TEXT NOT NULL,
            ended_at TEXT,
            model_calls INTEGER NOT NULL DEFAULT 0,
            calls_without_answer INTEGER NOT NULL DEFAULT 0,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            tokens_estimated INTEGER NOT NULL DEFAULT 0,
            bytes_in INTEGER NOT NULL DEFAULT 0,
            bytes_out INTEGER NOT NULL DEFAULT 0,
            cost_usd REAL,
            exit_code INTEGER,
            changed_files INTEGER,
            request_key TEXT
        );",
    )?;
    // A table made before runs had a request key. Its rows have none.
    let has_key = conn
        .prepare("SELECT 1 FROM pragma_table_info('agent_runs') WHERE name = 'request_key'")?
        .exists([])?;
    if !has_key {
        conn.execute_batch("ALTER TABLE agent_runs ADD COLUMN request_key TEXT;")?;
    }
    // Rows without a key do not count as the same.
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS agent_runs_request_key ON agent_runs (request_key);",
    )?;
    Ok(())
}

/// How a run ended. Until then its state is `running`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Finished,
    Stopped,
    TimeLimit,
    Refused(Cause),
    Failed,
    Unreadable,
    /// The program sent more than a run may.
    TooMuch,
    NeverStarted,
    Revoked,
    Expired,
    /// Cut off before an end was recorded. When that was is not known.
    Interrupted,
    /// The run is over, but its program could not be confirmed as ended. No end
    /// time is kept.
    Unconfirmed,
}

impl Ended {
    pub fn as_str(self) -> &'static str {
        match self {
            Ended::Finished => "finished",
            Ended::Stopped => "stopped",
            Ended::TimeLimit => "time_limit",
            Ended::Refused(_) => "refused",
            Ended::Failed => "failed",
            Ended::Unreadable => "unreadable",
            Ended::TooMuch => "too_much",
            Ended::NeverStarted => "never_started",
            Ended::Revoked => "revoked",
            Ended::Expired => "expired",
            Ended::Interrupted => "interrupted",
            Ended::Unconfirmed => "end_unconfirmed",
        }
    }
}

impl From<&End> for Ended {
    fn from(end: &End) -> Self {
        match end {
            End::Finished { ok: true } => Ended::Finished,
            End::Finished { ok: false } | End::Closed => Ended::Failed,
            End::Unreadable => Ended::Unreadable,
            End::TooMuch => Ended::TooMuch,
            End::TimeLimit => Ended::TimeLimit,
            End::Refused(no) => Ended::Refused(no.cause),
            End::Stopped => Ended::Stopped,
        }
    }
}

pub struct NewRun<'a> {
    pub adapter: &'a str,
    /// `None`: not known.
    pub adapter_version: Option<&'a str>,
    pub session_id: &'a str,
    pub principal_id: &'a str,
    pub worktree_id: Option<&'a str>,
    pub provider: &'a str,
    pub model_id: &'a str,
    /// The sandbox the program really runs in.
    pub sandbox_mode: &'a str,
    pub limits: Limits,
    /// The most the run may spend.
    pub max_usd: f64,
}

/// What is known when a run has ended. `None`: not known.
pub struct Outcome {
    pub ended: Ended,
    pub tally: Tally,
    pub cost_usd: Option<f64>,
    pub exit_code: Option<i32>,
    pub changed_files: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub state: String,
    pub refused_for: Option<String>,
    pub ended_at: Option<String>,
    pub tally: Tally,
    pub cost_usd: Option<f64>,
    pub exit_code: Option<i32>,
    pub changed_files: Option<u32>,
    /// These four: `None` when the row does not say.
    pub provider: Option<String>,
    pub model_id: Option<String>,
    pub created_at: Option<String>,
    /// The id of the run's copy of the project.
    pub worktree_id: Option<String>,
}

/// A run that has its row. Dropped without [`Started::finish`], as by a task
/// that panics, the row says it was interrupted.
pub struct Started {
    db: Database,
    actor: String,
    id: String,
    done: bool,
}

impl Started {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Keep the counts so far.
    pub fn count(&self, tally: &Tally) -> Result<()> {
        count(&self.db, &self.id, tally)
    }

    /// End the run. `false`: it had already ended, and nothing is changed.
    pub fn finish(mut self, outcome: &Outcome) -> Result<bool> {
        let ended = end(&self.db, &self.actor, &self.id, outcome)?;
        self.done = true;
        Ok(ended)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Err(e) = interrupt(&self.db, &self.actor, "id = ?2", &self.id) {
            tracing::warn!(cause = %e, "An outside agent's run was cut off and could not be marked so.");
        }
    }
}

fn audit(
    db: &Database,
    session_id: &str,
    actor: &str,
    what: &str,
    sandbox_mode: &str,
    outcome: &str,
    reason: &str,
) -> Result<()> {
    db.record_audit(session_id, actor, AUDIT_TOOL, what, sandbox_mode, None, None, outcome, reason)?;
    Ok(())
}

/// Record a run that is about to start. `Err`: start nothing.
pub fn start(db: &Database, actor: &str, new: &NewRun<'_>) -> Result<Started, String> {
    start_keyed(db, actor, new, None)
}

/// [`start`] for a request that carries a key: no two rows have the same one.
pub fn start_keyed(
    db: &Database,
    actor: &str,
    new: &NewRun<'_>,
    key: Option<&str>,
) -> Result<Started, String> {
    let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    if key.is_some_and(|key| key.len() != KEY_LEN || !key.bytes().all(hex)) {
        return Err(BAD_KEY.into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let record = |outcome: &str, reason: &str| {
        audit(db, new.session_id, actor, new.adapter, new.sandbox_mode, outcome, reason)
    };
    if let Err(e) = record("intent", &format!("About to start run {id}.")) {
        tracing::error!(cause = %e, "An outside agent was not started: the audit log could not record it first.");
        return Err(NO_AUDIT.into());
    }
    let written = db.with_conn(|c| {
        c.execute(
            "INSERT INTO agent_runs (id, started_by, adapter, adapter_version, session_id,
                 principal_id, worktree_id, provider, model_id, sandbox_mode, max_seconds, max_calls,
                 max_tokens, max_reply_tokens, max_usd, state, created_at, request_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 'running', ?16,
                 ?17)",
            params![
                id,
                THIS_START.as_str(),
                new.adapter,
                new.adapter_version,
                new.session_id,
                new.principal_id,
                new.worktree_id,
                new.provider,
                new.model_id,
                new.sandbox_mode,
                new.limits.time().as_secs() as i64,
                new.limits.calls(),
                new.limits.tokens() as i64,
                new.limits.reply_tokens(),
                new.max_usd,
                Utc::now().to_rfc3339(),
                key,
            ],
        )?;
        Ok(())
    });
    if let Err(e) = written {
        tracing::error!(cause = %e, "An outside agent was not started: its run could not be recorded.");
        if let Err(e) = record("not_started", &format!("Run {id} could not be recorded.")) {
            tracing::warn!(cause = %e, "The audit log could not record that nothing was started.");
        }
        return Err(NO_ROW.into());
    }
    Ok(Started { db: db.clone(), actor: actor.to_string(), id, done: false })
}

/// The id of the run that was recorded for this request key.
pub fn by_key(db: &Database, key: &str) -> Result<Option<String>> {
    db.with_conn(|c| {
        let sql = "SELECT id FROM agent_runs WHERE request_key = ?1";
        Ok(c.query_row(sql, params![key], |r| r.get(0)).optional()?)
    })
}

/// The count found after an end that was recorded as not confirmed. The state,
/// the exit code and the end time, which is not known, stay as recorded.
pub fn count_changed_late(db: &Database, id: &str, changed: u32) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE agent_runs SET changed_files = ?2 WHERE id = ?1 AND state = ?3",
            params![id, changed, Ended::Unconfirmed.as_str()],
        )?;
        Ok(())
    })
}

/// The counts of a run with no end recorded. One marked interrupted by another
/// gateway on the same data may still run.
fn count(db: &Database, id: &str, tally: &Tally) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE agent_runs SET model_calls = ?2, calls_without_answer = ?3, input_tokens = ?4,
                 output_tokens = ?5, tokens_estimated = ?6, bytes_in = ?7, bytes_out = ?8
             WHERE id = ?1 AND state IN ('running', 'interrupted')",
            params![
                id,
                tally.calls,
                tally.calls_without_answer,
                tally.input_tokens as i64,
                tally.output_tokens as i64,
                tally.estimated,
                tally.bytes_in as i64,
                tally.bytes_out as i64,
            ],
        )?;
        Ok(())
    })
}

/// The real end replaces `interrupted`; no other end is ever changed.
fn end(db: &Database, actor: &str, id: &str, outcome: &Outcome) -> Result<bool> {
    let Outcome { ended, tally, cost_usd, exit_code, changed_files } = *outcome;
    let refused_for = match ended {
        Ended::Refused(cause) => Some(cause.as_str()),
        _ => None,
    };
    count(db, id, &tally)?;
    let row: Option<(String, String, String)> = db.with_conn(|c| {
        let sql = "UPDATE agent_runs SET state = ?2, ended_at = ?3, cost_usd = ?4, exit_code = ?5,
                       changed_files = ?6, refused_for = ?7
                   WHERE id = ?1 AND state IN ('running', 'interrupted')
                   RETURNING session_id, adapter, sandbox_mode";
        let at = (ended != Ended::Unconfirmed).then(|| Utc::now().to_rfc3339());
        let row = c.query_row(
            sql,
            params![id, ended.as_str(), at, cost_usd, exit_code, changed_files, refused_for],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        );
        Ok(row.optional()?)
    })?;
    let Some((session_id, adapter, sandbox_mode)) = row else {
        return Ok(false);
    };
    let reason = match ended {
        Ended::Unconfirmed => format!("Run {id} is over; its program may still run."),
        _ => format!("Run {id} ended."),
    };
    if let Err(e) = audit(db, &session_id, actor, &adapter, &sandbox_mode, ended.as_str(), &reason)
    {
        tracing::warn!(cause = %e, "The audit log could not record how an outside agent's run ended.");
    }
    Ok(true)
}

/// Mark the `running` rows that `which` picks, with one audit entry each. No end
/// time is set: it is not known.
fn interrupt(db: &Database, actor: &str, which: &str, value: &str) -> Result<usize> {
    let sql = format!(
        "UPDATE agent_runs SET state = ?1 WHERE state = 'running' AND {which}
         RETURNING id, session_id, adapter, sandbox_mode"
    );
    let state = Ended::Interrupted.as_str();
    let rows = db.with_conn(|c| {
        let mut marked = c.prepare(&sql)?;
        let rows = marked.query_map(params![state, value], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        Ok(rows.collect::<Result<Vec<(String, String, String, String)>, _>>()?)
    })?;
    for (id, session_id, adapter, sandbox_mode) in &rows {
        let reason = format!("Run {id} was cut off.");
        if let Err(e) = audit(db, session_id, actor, adapter, sandbox_mode, state, &reason) {
            tracing::warn!(cause = %e, "The audit log could not record that a run was cut off.");
        }
    }
    Ok(rows.len())
}

/// For the start of the gateway, once it holds the port: mark the runs that an
/// earlier start left `running`. Nothing is resumed.
pub fn mark_interrupted_at_start(db: &Database) -> Result<usize> {
    interrupt(db, "gateway", "started_by <> ?2", &THIS_START)
}

const SELECT_RUN: &str = "SELECT state, refused_for, ended_at, model_calls, calls_without_answer,
        input_tokens, output_tokens, tokens_estimated, bytes_in, bytes_out,
        cost_usd, exit_code, changed_files, id, NULLIF(provider, ''), NULLIF(model_id, ''),
        NULLIF(created_at, ''), NULLIF(worktree_id, '')
    FROM agent_runs";

fn read_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    let whole = |at: usize| r.get::<_, i64>(at).map(|n| n as u64);
    Ok(Run {
        state: r.get(0)?,
        refused_for: r.get(1)?,
        ended_at: r.get(2)?,
        tally: Tally {
            calls: r.get(3)?,
            calls_without_answer: r.get(4)?,
            input_tokens: whole(5)?,
            output_tokens: whole(6)?,
            estimated: r.get(7)?,
            bytes_in: whole(8)?,
            bytes_out: whole(9)?,
        },
        cost_usd: r.get(10)?,
        exit_code: r.get(11)?,
        changed_files: r.get(12)?,
        provider: r.get(14)?,
        model_id: r.get(15)?,
        created_at: r.get(16)?,
        worktree_id: r.get(17)?,
    })
}

pub fn get(db: &Database, id: &str) -> Result<Option<Run>> {
    db.with_conn(|c| {
        let sql = format!("{SELECT_RUN} WHERE id = ?1");
        Ok(c.query_row(&sql, params![id], read_run).optional()?)
    })
}

/// The newest `most` runs with their ids, newest first.
pub fn list(db: &Database, most: usize) -> Result<Vec<(String, Run)>> {
    db.with_conn(|c| {
        let sql = format!("{SELECT_RUN} ORDER BY created_at DESC, rowid DESC LIMIT ?1");
        let mut found = c.prepare(&sql)?;
        let rows = found.query_map(params![most as i64], |r| Ok((r.get(13)?, read_run(r)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

#[cfg(test)]
mod tests;
