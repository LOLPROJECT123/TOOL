//! The saved reviews: the running one and its stop signal, the result, the
//! list of a change, and how many are kept.

use super::*;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;

/// Reviews kept, besides those that still bind an open change.
pub(super) const KEEP_REVIEWS: i64 = 200;
const LIST_LIMIT: i64 = 20;
/// How long a stop call waits before it answers "stopping".
const STOP_WAIT: Duration = Duration::from_secs(5);

/// The status column, or what a row written before it existed says.
const STATUS: &str = "COALESCE(status, CASE WHEN approved = 1 THEN 'approved' ELSE 'not_approved' END)";

struct Live {
    stop: watch::Sender<bool>,
    ended: watch::Sender<bool>,
}

/// The reviews running in this process.
static RUNNING: LazyLock<Mutex<HashMap<String, Arc<Live>>>> = LazyLock::new(Default::default);

fn running() -> MutexGuard<'static, HashMap<String, Arc<Live>>> {
    RUNNING.lock().unwrap_or_else(|held| held.into_inner())
}

/// A review that has its "running" row. Dropped without `finish` or
/// `discard`, the row says it was interrupted.
pub(super) struct Started {
    pub review_id: String,
    pub created_at: i64,
    pub stop: watch::Receiver<bool>,
    live: Arc<Live>,
    db: Database,
    done: bool,
}

impl Drop for Started {
    fn drop(&mut self) {
        if !self.done {
            let _ = mark_interrupted(&self.db, &self.review_id);
        }
        running().remove(&self.review_id);
        self.live.ended.send_replace(true);
    }
}

fn mark_interrupted(db: &Database, review_id: &str) -> anyhow::Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE council_sessions SET status = 'interrupted' WHERE review_id = ?1 AND status = 'running'",
            params![review_id],
        )?;
        Ok(())
    })
}

/// Save the "running" row. It binds its change from this moment.
pub(super) fn start(db: &Database, sha256: &str, change_id: Option<&str>, ttl_secs: i64) -> Result<Started, String> {
    let review_id = Uuid::new_v4().to_string();
    let (stop, stop_seen) = watch::channel(false);
    let live = Arc::new(Live { stop, ended: watch::Sender::new(false) });
    // Known as running before there is a row, so it can be stopped at once.
    running().insert(review_id.clone(), live.clone());
    let created_at = Utc::now().timestamp();
    let row = CouncilDecision {
        review_id: review_id.clone(),
        status: "running".into(),
        submission_sha256: sha256.to_string(),
        openspec_change_id: change_id.map(str::to_string),
        approved: false,
        stopped: None,
        independent_models: false,
        independence: "unknown".into(),
        fresh_context_per_lens: true,
        total_tokens: None,
        total_cost_usd: None,
        cost_label: "not known yet".into(),
        created_at,
        expires_at: created_at + ttl_secs,
        consumed_at: None,
        consumed_by: None,
        blocking_reasons: Vec::new(),
        notes: vec![advice_note(change_id.is_some()).to_string()],
        votes: Vec::new(),
    };
    let started = Started { review_id, created_at, stop: stop_seen, live, db: db.clone(), done: false };
    let json = serde_json::to_string(&row).map_err(failed)?;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO council_sessions (review_id, submission_sha256, approved, total_tokens, total_cost_usd,
                independent_models, decision_json, created_at, expires_at, change_id, status)
             VALUES (?1, ?2, 0, NULL, 0, 0, ?3, ?4, ?5, ?6, 'running')",
            params![row.review_id, row.submission_sha256, json, row.created_at, row.expires_at, row.openspec_change_id],
        )?;
        Ok(())
    })
    .map_err(failed)?;
    Ok(started)
}

fn failed(e: impl std::fmt::Display) -> String {
    tracing::error!("council_gate: saving a review failed: {}", e);
    "Failed to persist council decision.".to_string()
}

impl Started {
    /// Nothing was sent, so there is no review.
    pub(super) fn discard(mut self) {
        let gone = self.db.with_conn(|c| {
            c.execute(
                "DELETE FROM council_sessions WHERE review_id = ?1 AND status IN ('running', 'interrupted')",
                params![self.review_id],
            )?;
            Ok(())
        });
        self.done = gone.is_ok();
    }

    /// Save the result, and drop what no longer needs keeping.
    pub(super) fn finish(mut self, d: &CouncilDecision) -> Result<(), String> {
        let json = serde_json::to_string(d).map_err(failed)?;
        self.db
            .with_conn(|conn| {
                let tx = crate::db::begin_step(conn)?;
                // Only the review's own task comes here. Its row says
                // "interrupted" if another gateway on this data folder
                // started meanwhile; the result is still saved.
                let changed = tx.execute(
                    "UPDATE council_sessions SET approved = ?1, total_tokens = ?2, total_cost_usd = ?3,
                        independent_models = ?4, decision_json = ?5, expires_at = ?6, status = ?7
                     WHERE review_id = ?8 AND status IN ('running', 'interrupted')",
                    params![
                        d.approved as i64,
                        d.total_tokens.map(|t| t as i64),
                        // Not read back: `decision_json` says when it is not known.
                        d.total_cost_usd.unwrap_or(0.0),
                        d.independent_models as i64,
                        json,
                        d.expires_at,
                        d.status,
                        d.review_id,
                    ],
                )?;
                anyhow::ensure!(changed == 1, "the row of review {} is gone", d.review_id);
                for vote in &d.votes {
                    let blockers = serde_json::to_string(&vote.critical_blockers).unwrap_or_else(|_| "[]".into());
                    tx.execute(
                        "INSERT INTO council_votes (review_id, lens, provider, model_id, score, tokens_used, cost_usd,
                            critical_blockers_json, rationale, model_answered)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            d.review_id,
                            vote.lens.as_str(),
                            vote.provider,
                            vote.model_id,
                            vote.score.map(i64::from),
                            vote.tokens_used.map(|t| t as i64),
                            vote.cost_usd,
                            blockers,
                            vote.rationale,
                            vote.model_answered,
                        ],
                    )?;
                }
                prune(&tx, KEEP_REVIEWS)?;
                tx.commit()?;
                Ok(())
            })
            .map_err(failed)?;
        self.done = true;
        Ok(())
    }
}

/// Keep the newest `keep` reviews, every running one, and, for each change
/// still open, the newest review of each of its texts. "Newest" is by the
/// order the rows were made, not by their time: the clock can be set back.
pub(super) fn prune(conn: &Connection, keep: i64) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM council_sessions
         WHERE status IS NOT 'running'
           AND review_id NOT IN (SELECT review_id FROM council_sessions ORDER BY rowid DESC LIMIT ?1)
           AND review_id NOT IN (
               SELECT s.review_id FROM council_sessions s
               JOIN openspec_changes o ON o.change_id = s.change_id AND o.state = 'proposed'
               WHERE s.review_id = (
                   SELECT n.review_id FROM council_sessions n
                   WHERE n.change_id = s.change_id AND n.submission_sha256 = s.submission_sha256
                   ORDER BY n.rowid DESC LIMIT 1))",
        params![keep],
    )?;
    conn.execute("DELETE FROM council_votes WHERE review_id NOT IN (SELECT review_id FROM council_sessions)", [])?;
    Ok(())
}

/// Rows a gateway that ended left "running".
pub(super) fn interrupt_left_running(db: &Database) {
    let marked = db.with_conn(|c| {
        c.execute("UPDATE council_sessions SET status = 'interrupted' WHERE status = 'running'", [])?;
        Ok(())
    });
    if let Err(e) = marked {
        tracing::warn!(error = %e, "Could not mark unfinished council reviews as interrupted");
    }
}

type Saved = (String, Option<i64>, Option<String>, String);

fn saved(r: &rusqlite::Row<'_>) -> rusqlite::Result<Saved> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

/// The columns that change after the decision was written win over it.
fn decision((json, consumed_at, consumed_by, status): Saved) -> anyhow::Result<CouncilDecision> {
    let mut d: CouncilDecision =
        serde_json::from_str(&json).map_err(|e| anyhow::anyhow!("corrupt council decision: {}", e))?;
    d.consumed_at = consumed_at;
    d.consumed_by = consumed_by;
    d.status = status;
    Ok(d)
}

fn unreadable(e: anyhow::Error) -> String {
    tracing::error!("council_gate: load decision failed: {}", e);
    "Failed to load council decision.".to_string()
}

pub(super) fn load(db: &Database, review_id: &str) -> Result<Option<CouncilDecision>, String> {
    db.with_conn(|c| {
        let row = c
            .query_row(
                &format!("SELECT decision_json, consumed_at, consumed_by, {STATUS} FROM council_sessions WHERE review_id = ?1"),
                params![review_id],
                saved,
            )
            .optional()?;
        row.map(decision).transpose()
    })
    .map_err(unreadable)
}

/// The reviews of a change, newest first.
pub(super) fn list(db: &Database, change_id: &str) -> Result<Vec<CouncilDecision>, String> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT decision_json, consumed_at, consumed_by, {STATUS} FROM council_sessions
             WHERE change_id = ?1 ORDER BY rowid DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![change_id, LIST_LIMIT], saved)?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter().map(decision).collect()
    })
    .map_err(unreadable)
}

/// The newest review of this text of this change: its id and status.
pub(super) fn newest(conn: &Connection, change_id: &str, sha256: &str) -> rusqlite::Result<Option<(String, String)>> {
    conn.query_row(
        &format!(
            "SELECT review_id, {STATUS} FROM council_sessions
             WHERE change_id = ?1 AND submission_sha256 = ?2 ORDER BY rowid DESC LIMIT 1"
        ),
        params![change_id, sha256],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Did a review of this text, other than `but`, not approve it?
pub(super) fn refused_besides(conn: &Connection, change_id: &str, sha256: &str, but: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM council_sessions
             WHERE change_id = ?1 AND submission_sha256 = ?2 AND review_id <> ?3 AND {STATUS} = 'not_approved')"
        ),
        params![change_id, sha256, but],
        |r| r.get(0),
    )
}

/// A stop that wakes no waiting call, as one that lands between two calls.
#[cfg(test)]
pub(super) fn stop_unheard(review_id: &str) {
    if let Some(live) = running().get(review_id) {
        live.stop.send_if_modified(|stop| {
            *stop = true;
            false
        });
    }
}

/// Tell a running review to stop. `None`: it is not running here.
/// `Some(false)`: told, and not ended within the wait.
pub(super) async fn stop(review_id: &str) -> Option<bool> {
    let live = running().get(review_id).cloned()?;
    let mut ended = live.ended.subscribe();
    live.stop.send_replace(true);
    let waited = tokio::time::timeout(STOP_WAIT, ended.wait_for(|ended| *ended)).await;
    Some(waited.is_ok())
}
