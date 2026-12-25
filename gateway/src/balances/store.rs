//! The module's one table: a row per provider with the owner's setting, the
//! limits on asking and the last answer. No key, and nothing made from one.

use super::{Amount, Provider, EVERY_SECS};
use crate::db::Database;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    pub amounts: Vec<Amount>,
    /// Unix seconds.
    pub measured_at: i64,
    /// Something the provider said that the amounts do not show.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub enabled: bool,
    /// Goes up whenever a request already under way must not be recorded.
    pub generation: i64,
    pub last_attempt: Option<i64>,
    /// The provider asked not to be asked before this time.
    pub retry_until: Option<i64>,
    /// Why TOOL stopped asking. `None`: it has not.
    pub stopped: Option<String>,
    /// OpenRouter only: this key may not read the account's credits.
    pub account_denied: bool,
    pub answer: Option<Answer>,
    /// Why the last attempt gave no new answer.
    pub problem: Option<String>,
}

impl Row {
    /// An answer is old after 15 minutes, or once a later attempt failed.
    pub fn is_old(&self, now: i64) -> bool {
        self.answer.as_ref().is_some_and(|a| self.problem.is_some() || self.stopped.is_some() || a.measured_at > now || now - a.measured_at >= EVERY_SECS)
    }
}

/// Runs `f` with the table made.
fn with_table<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    db.with_conn(|c| {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS provider_balances (
                provider TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL DEFAULT 0,
                generation INTEGER NOT NULL DEFAULT 0,
                last_attempt INTEGER,
                retry_until INTEGER,
                stopped TEXT,
                account_denied INTEGER NOT NULL DEFAULT 0,
                answer_json TEXT,
                problem TEXT
            );",
        )?;
        f(c)
    })
}

pub fn load(db: &Database, p: Provider) -> Result<Row> {
    with_table(db, |c| {
        let row = c
            .query_row(
                "SELECT enabled, generation, last_attempt, retry_until, stopped, account_denied, answer_json, problem
                 FROM provider_balances WHERE provider = ?1",
                params![p.id()],
                |r| {
                    Ok(Row {
                        enabled: r.get(0)?,
                        generation: r.get(1)?,
                        last_attempt: r.get(2)?,
                        retry_until: r.get(3)?,
                        stopped: r.get(4)?,
                        account_denied: r.get(5)?,
                        answer: r.get::<_, Option<String>>(6)?.and_then(|t| serde_json::from_str(&t).ok()),
                        problem: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row.unwrap_or_default())
    })
}

fn ensure_row(c: &Connection, p: Provider) -> Result<()> {
    c.execute("INSERT OR IGNORE INTO provider_balances (provider) VALUES (?1)", params![p.id()])?;
    Ok(())
}

/// Turning on starts a stopped provider again. The time limits stay. Turning
/// on what is already on changes nothing; `false` says so.
pub fn set_enabled(db: &Database, p: Provider, enabled: bool) -> Result<bool> {
    with_table(db, |c| {
        ensure_row(c, p)?;
        let changed = c.execute(
            "UPDATE provider_balances SET enabled = ?2, generation = generation + 1,
                 stopped = CASE WHEN ?2 THEN NULL ELSE stopped END,
                 problem = CASE WHEN ?2 THEN NULL ELSE problem END,
                 account_denied = CASE WHEN ?2 THEN 0 ELSE account_denied END
             WHERE provider = ?1 AND NOT (enabled AND ?2)",
            params![p.id(), enabled],
        )?;
        Ok(changed > 0)
    })
}

/// This key may not read the account. Only for the key and setting of `generation`.
pub fn deny_account(db: &Database, p: Provider, generation: i64) -> Result<()> {
    with_table(db, |c| {
        c.execute(
            "UPDATE provider_balances SET account_denied = 1 WHERE provider = ?1 AND generation = ?2",
            params![p.id(), generation],
        )?;
        Ok(())
    })
}

/// For a new or removed key: the old answer may be another account's.
pub fn forget_answer(db: &Database, p: Provider) -> Result<()> {
    with_table(db, |c| {
        c.execute(
            "UPDATE provider_balances SET generation = generation + 1, stopped = NULL, problem = NULL,
                 account_denied = 0, answer_json = NULL WHERE provider = ?1",
            params![p.id()],
        )?;
        // The answer is forgotten whether or not this works.
        if let Err(e) = crate::notices::answer_forgotten(c, p) {
            tracing::warn!(provider = p.id(), error = %e, "balances: the old answer was forgotten, but put-away notices were not cleared");
        }
        Ok(())
    })
}

pub fn set_attempt(db: &Database, p: Provider, at: Option<i64>) -> Result<()> {
    with_table(db, |c| {
        ensure_row(c, p)?;
        c.execute("UPDATE provider_balances SET last_attempt = ?2 WHERE provider = ?1", params![p.id(), at])?;
        Ok(())
    })
}

/// What one round of asking changed.
#[derive(Debug, Default)]
pub struct Outcome {
    pub answer: Option<Answer>,
    pub problem: Option<String>,
    pub stopped: Option<String>,
    pub retry_until: Option<i64>,
    pub account_denied: bool,
}

/// Recorded only if nothing changed since `generation` was read. A round
/// without an answer keeps the last one.
pub fn record(db: &Database, p: Provider, generation: i64, o: &Outcome) -> Result<()> {
    let answer = o.answer.as_ref().map(serde_json::to_string).transpose()?;
    with_table(db, |c| {
        let recorded = c.execute(
            "UPDATE provider_balances SET answer_json = COALESCE(?3, answer_json), problem = ?4, stopped = ?5,
                 retry_until = ?6, account_denied = account_denied OR ?7
             WHERE provider = ?1 AND generation = ?2",
            params![p.id(), generation, answer, o.problem, o.stopped, o.retry_until, o.account_denied],
        )?;
        if let (true, Some(a)) = (recorded > 0, &o.answer) {
            // The answer is saved whether or not this works.
            if let Err(e) = crate::notices::answer_recorded(c, p, &a.amounts) {
                tracing::warn!(provider = p.id(), error = %e, "balances: the answer was saved, but put-away notices were not cleared");
            }
        }
        Ok(())
    })
}
