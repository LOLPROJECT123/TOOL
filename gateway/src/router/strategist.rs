//! Small-strategist loop (issue #44): executes one real, spend-gated,
//! privacy-enforced strategist step, records server-measured metrics and
//! honest scores in SQLite, and applies a deterministic decision head under
//! fail-closed, monotonic session budgets.

#[cfg(test)]
mod tests;

use crate::api::code_verify::{self, Verdict};
use crate::api::AppState;
use crate::db::UsageRecord;
use crate::principal::OwnerOnly;
use crate::providers::{
    destination, generate_completion, is_local_engine, is_third_party_api, replay::ReplayHistory,
    validate_endpoint, ChatMessage, Declined, GenerationRequest, GenerationResponse,
};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

pub const SERVER_MAX_TRIALS: usize = 12;
pub const SERVER_MAX_TOTAL_TOKENS: usize = 150_000;
pub const SERVER_MAX_TOTAL_COST_USD: f64 = 1.00;
pub const SERVER_MAX_STAGNATION: usize = 5;

const MIN_TOTAL_TOKENS: usize = 256;
const MAX_SESSION_ID_CHARS: usize = 128;
const MAX_PROMPT_CHARS: usize = 32_000;
const MAX_MODEL_ID_LEN: usize = 200;
const MAX_ENDPOINT_CHARS: usize = 300;
const MAX_LEDGER_LIMIT: i64 = 500;
const EPS_USD: f64 = 1e-12;
const FEATURE: &str = "The strategist loop";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/router/strategist/step", post(step_handler))
        .route("/router/strategist/ledger", get(ledger_handler))
}

fn ensure_column(conn: &Connection, table: &str, col: &str, ddl_suffix: &str) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .any(|name| name == col);
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {col} {ddl_suffix}"),
            [],
        )?;
    }
    Ok(())
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS strategist_sessions (
            session_id TEXT PRIMARY KEY,
            max_trials INTEGER NOT NULL,
            max_total_tokens INTEGER NOT NULL,
            max_total_cost_usd REAL NOT NULL,
            stagnation_limit INTEGER NOT NULL,
            privacy_class TEXT NOT NULL DEFAULT 'api_ok',
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS strategist_trials (
            trial_id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            strategist_model TEXT NOT NULL,
            provider TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'done',
            reserved_cost_usd REAL NOT NULL DEFAULT 0.0,
            score REAL NOT NULL,
            score_source TEXT NOT NULL,
            tokens_used INTEGER NOT NULL,
            cost_usd REAL NOT NULL,
            wall_ms INTEGER NOT NULL,
            decision TEXT NOT NULL,
            reason TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_strategist_trials_session
            ON strategist_trials(session_id, created_at);
        "#,
    )?;
    ensure_column(
        conn,
        "strategist_sessions",
        "privacy_class",
        "TEXT NOT NULL DEFAULT 'api_ok'",
    )?;
    ensure_column(
        conn,
        "strategist_trials",
        "status",
        "TEXT NOT NULL DEFAULT 'done'",
    )?;
    ensure_column(
        conn,
        "strategist_trials",
        "reserved_cost_usd",
        "REAL NOT NULL DEFAULT 0.0",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StrategistHardBudget {
    pub max_trials: usize,
    pub max_total_tokens: usize,
    pub max_total_cost_usd: f64,
    pub stagnation_limit: usize,
}

impl Default for StrategistHardBudget {
    fn default() -> Self {
        Self {
            max_trials: SERVER_MAX_TRIALS,
            max_total_tokens: SERVER_MAX_TOTAL_TOKENS,
            max_total_cost_usd: SERVER_MAX_TOTAL_COST_USD,
            stagnation_limit: 3,
        }
    }
}

impl StrategistHardBudget {
    /// Fail-closed validation: callers may never pass zero, negative, non-finite,
    /// or above-ceiling values. Nothing is silently expanded to server ceilings.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_trials == 0 || self.max_trials > SERVER_MAX_TRIALS {
            return Err(format!(
                "max_trials must be between 1 and {}.",
                SERVER_MAX_TRIALS
            ));
        }
        if self.max_total_tokens < MIN_TOTAL_TOKENS
            || self.max_total_tokens > SERVER_MAX_TOTAL_TOKENS
        {
            return Err(format!(
                "max_total_tokens must be between {} and {}.",
                MIN_TOTAL_TOKENS, SERVER_MAX_TOTAL_TOKENS
            ));
        }
        if !self.max_total_cost_usd.is_finite()
            || self.max_total_cost_usd <= 0.0
            || self.max_total_cost_usd > SERVER_MAX_TOTAL_COST_USD
        {
            return Err(format!(
                "max_total_cost_usd must be finite, > 0, and <= {:.2}.",
                SERVER_MAX_TOTAL_COST_USD
            ));
        }
        if self.stagnation_limit == 0 || self.stagnation_limit > SERVER_MAX_STAGNATION {
            return Err(format!(
                "stagnation_limit must be between 1 and {}.",
                SERVER_MAX_STAGNATION
            ));
        }
        Ok(())
    }

    fn exceeds(&self, locked: &Self) -> bool {
        self.max_trials > locked.max_trials
            || self.max_total_tokens > locked.max_total_tokens
            || self.max_total_cost_usd > locked.max_total_cost_usd + EPS_USD
            || self.stagnation_limit > locked.stagnation_limit
    }

    fn is_tighter_than(&self, locked: &Self) -> bool {
        self.max_trials < locked.max_trials
            || self.max_total_tokens < locked.max_total_tokens
            || self.max_total_cost_usd + EPS_USD < locked.max_total_cost_usd
            || self.stagnation_limit < locked.stagnation_limit
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StrategistAction {
    ContinueLocal,
    CompactAndRetry,
    EscalateFrontier,
    HaltConverged,
    HaltBudgetExceeded,
}

impl StrategistAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            StrategistAction::ContinueLocal => "continue_local",
            StrategistAction::CompactAndRetry => "compact_and_retry",
            StrategistAction::EscalateFrontier => "escalate_frontier",
            StrategistAction::HaltConverged => "halt_converged",
            StrategistAction::HaltBudgetExceeded => "halt_budget_exceeded",
        }
    }

    fn from_db(s: &str) -> StrategistAction {
        match s {
            "continue_local" => StrategistAction::ContinueLocal,
            "compact_and_retry" => StrategistAction::CompactAndRetry,
            "escalate_frontier" => StrategistAction::EscalateFrontier,
            "halt_converged" => StrategistAction::HaltConverged,
            "halt_budget_exceeded" => StrategistAction::HaltBudgetExceeded,
            _ => StrategistAction::HaltBudgetExceeded,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrialEntry {
    pub trial_id: String,
    pub session_id: String,
    pub strategist_model: String,
    pub provider: String,
    pub status: String,
    pub score: f64,
    pub score_source: String,
    pub tokens_used: usize,
    pub cost_usd: f64,
    pub wall_ms: u64,
    pub decision: StrategistAction,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategistStepRequest {
    pub session_id: String,
    pub prompt: String,
    pub target_score: f64,
    #[serde(default)]
    pub test_code: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub privacy_class: Option<String>,
    #[serde(default)]
    pub budget: Option<StrategistHardBudget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategistStepOutput {
    pub entry: Option<TrialEntry>,
    pub decision: StrategistAction,
    pub reason: String,
    pub model_called: bool,
    pub cumulative_trials: usize,
    pub cumulative_tokens: usize,
    pub cumulative_cost_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerQuery {
    session_id: Option<String>,
}

struct TrialReservationGuard {
    db: crate::db::Database,
    trial_id: String,
    finalized: bool,
    reserved_tokens: usize,
    reserved_cost_usd: f64,
    sent_before_return: bool,
    settled: Option<(usize, f64)>,
}

impl TrialReservationGuard {
    fn new(db: crate::db::Database, trial_id: String, reserved_tokens: usize) -> Self {
        Self {
            db,
            trial_id,
            finalized: false,
            reserved_tokens,
            reserved_cost_usd: 0.0,
            sent_before_return: false,
            settled: None,
        }
    }

    fn set_reserved_cost_usd(&mut self, cost_usd: f64) {
        self.reserved_cost_usd = cost_usd.max(0.0);
    }

    fn mark_sent_conservative(&mut self) {
        self.sent_before_return = true;
    }

    fn set_sent(&mut self, sent: bool) {
        self.sent_before_return = sent;
    }

    fn set_settled(&mut self, tokens_used: usize, cost_usd: f64) {
        self.settled = Some((tokens_used, cost_usd.max(0.0)));
    }

    fn delete_unsent(mut self) {
        self.finalized = true;
        let _ = self.db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM strategist_trials WHERE trial_id = ?1 AND status = 'in_flight'",
                params![self.trial_id],
            )?;
            Ok(())
        });
    }

    fn update_terminal(
        mut self,
        status: &str,
        score: f64,
        score_source: &str,
        tokens_used: usize,
        cost_usd: f64,
        wall_ms: u64,
        decision: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.finalized = true;
        self.db
            .with_conn(|conn| {
                let tx = crate::db::begin_step(conn)?;
                tx.execute(
                    "UPDATE strategist_trials
                     SET status = ?1,
                         score = ?2,
                         score_source = ?3,
                         tokens_used = ?4,
                         cost_usd = ?5,
                         wall_ms = ?6,
                         decision = ?7,
                         reason = ?8
                     WHERE trial_id = ?9",
                    params![
                        status,
                        score,
                        score_source,
                        tokens_used as i64,
                        cost_usd,
                        wall_ms as i64,
                        decision,
                        reason,
                        self.trial_id,
                    ],
                )?;
                tx.commit()?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }
}

impl Drop for TrialReservationGuard {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        if !self.sent_before_return {
            let _ = self.db.with_conn(|conn| {
                conn.execute(
                    "DELETE FROM strategist_trials WHERE trial_id = ?1 AND status = 'in_flight'",
                    params![self.trial_id],
                )?;
                Ok(())
            });
        } else {
            let (settled_tokens, settled_cost) = match self.settled {
                Some((t, c)) => (Some(t), Some(c)),
                None => (None, None),
            };
            let tokens = settled_tokens.unwrap_or(self.reserved_tokens);
            let cost = settled_cost.unwrap_or(0.0).max(self.reserved_cost_usd);
            let _ = self.db.with_conn(|conn| {
                conn.execute(
                    "UPDATE strategist_trials
                     SET status = 'failed',
                         score = 0.0,
                         score_source = 'cancelled_mid_flight',
                         tokens_used = ?1,
                         cost_usd = ?2,
                         decision = 'halt_budget_exceeded',
                         reason = 'cancelled_mid_flight'
                     WHERE trial_id = ?3 AND status = 'in_flight'",
                    params![tokens as i64, cost, self.trial_id],
                )?;
                Ok(())
            });
        }
    }
}

fn err_resp(status: StatusCode, msg: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({ "error": msg.into(), "sent": false }))).into_response()
}

fn validate_session_id(session_id: &str) -> Result<(), String> {
    if session_id.is_empty()
        || session_id != session_id.trim()
        || session_id.chars().count() > MAX_SESSION_ID_CHARS
        || session_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || crate::pr_feedback::classify::is_hidden(c))
    {
        return Err(format!(
            "session_id must be 1..={} chars with no whitespace, control, or hidden characters.",
            MAX_SESSION_ID_CHARS
        ));
    }
    Ok(())
}

fn validate_request(req: &StrategistStepRequest) -> Result<(), String> {
    validate_session_id(&req.session_id)?;
    if req.prompt.trim().is_empty() || req.prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!(
            "prompt must be non-empty and at most {} characters.",
            MAX_PROMPT_CHARS
        ));
    }
    if let Some(tc) = req.test_code.as_deref() {
        if tc.chars().count() > MAX_PROMPT_CHARS {
            return Err(format!(
                "test_code must be at most {} characters.",
                MAX_PROMPT_CHARS
            ));
        }
    }
    if !req.target_score.is_finite() || !(0.0..=1.0).contains(&req.target_score) {
        return Err("target_score must be a finite number in 0.0..=1.0.".into());
    }
    if let Some(b) = &req.budget {
        b.validate()?;
    }
    Ok(())
}

fn validate_db_usize(val: i64, field: &str, max: usize) -> Result<usize, (StatusCode, String)> {
    if val < 0 || (val as usize) > max {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Invalid stored session {field} value."),
        ));
    }
    Ok(val as usize)
}

fn validate_db_cost(val: f64, field: &str) -> Result<f64, (StatusCode, String)> {
    if !val.is_finite() || val < 0.0 {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Invalid stored {field} value."),
        ));
    }
    Ok(val)
}

/// Reads existing locked privacy class for a strategist session without mutating DB.
fn read_session_privacy(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT privacy_class FROM strategist_sessions WHERE session_id = ?1",
        params![session_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
}

/// Loads or creates the locked budget and privacy_class for `session_id` inside
/// the caller's `BEGIN IMMEDIATE` transaction. Subsequent requests may only
/// tighten the locked budget or privacy_class; any attempt to raise a budget
/// field fails closed with 400 Bad Request.
fn lock_or_check_session(
    conn: &Connection,
    session_id: &str,
    requested: Option<&StrategistHardBudget>,
    effective_privacy: &str,
) -> Result<(StrategistHardBudget, &'static str), (StatusCode, String)> {
    let existing: Option<(StrategistHardBudget, String)> = conn
        .query_row(
            "SELECT max_trials, max_total_tokens, max_total_cost_usd, stagnation_limit, privacy_class
             FROM strategist_sessions WHERE session_id = ?1",
            params![session_id],
            |r| {
                Ok((
                    StrategistHardBudget {
                        max_trials: r.get::<_, i64>(0)? as usize,
                        max_total_tokens: r.get::<_, i64>(1)? as usize,
                        max_total_cost_usd: r.get::<_, f64>(2)?,
                        stagnation_limit: r.get::<_, i64>(3)? as usize,
                    },
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;

    match existing {
        None => {
            let eff = requested.cloned().unwrap_or_default();
            eff.validate().map_err(|e| (StatusCode::BAD_REQUEST, e))?;
            let priv_canon = crate::privacy::normalize(effective_privacy);
            conn.execute(
                "INSERT INTO strategist_sessions
                    (session_id, max_trials, max_total_tokens, max_total_cost_usd, stagnation_limit, privacy_class, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    session_id,
                    eff.max_trials as i64,
                    eff.max_total_tokens as i64,
                    eff.max_total_cost_usd,
                    eff.stagnation_limit as i64,
                    priv_canon,
                    Utc::now().to_rfc3339(),
                ],
            )
            .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
            Ok((eff, priv_canon))
        }
        Some((mut locked, locked_privacy)) => {
            // Re-validate DB row fail-closed.
            locked.validate().map_err(|_| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Stored session budget is corrupted.".to_string(),
                )
            })?;
            let new_privacy = crate::privacy::stricter(&locked_privacy, effective_privacy);
            let mut changed = new_privacy != crate::privacy::normalize(&locked_privacy);

            if let Some(req_b) = requested {
                req_b.validate().map_err(|e| (StatusCode::BAD_REQUEST, e))?;
                if req_b.exceeds(&locked) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Cannot raise a locked session budget; only tightening is allowed.".into(),
                    ));
                }
                if req_b.is_tighter_than(&locked) {
                    locked = req_b.clone();
                    changed = true;
                }
            }
            if changed {
                conn.execute(
                    "UPDATE strategist_sessions
                     SET max_trials = ?1, max_total_tokens = ?2, max_total_cost_usd = ?3,
                         stagnation_limit = ?4, privacy_class = ?5
                     WHERE session_id = ?6",
                    params![
                        locked.max_trials as i64,
                        locked.max_total_tokens as i64,
                        locked.max_total_cost_usd,
                        locked.stagnation_limit as i64,
                        new_privacy,
                        session_id,
                    ],
                )
                .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
            }
            Ok((locked, new_privacy))
        }
    }
}

fn load_session_totals(
    conn: &Connection,
    session_id: &str,
) -> Result<(usize, usize, f64, Vec<(f64, String)>), (StatusCode, String)> {
    let mut stmt = conn
        .prepare(
            "SELECT status, tokens_used, cost_usd, reserved_cost_usd, score, score_source
             FROM strategist_trials
             WHERE session_id = ?1
             ORDER BY rowid ASC",
        )
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;

    let rows = stmt
        .query_map(params![session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, f64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;

    let mut trials = 0usize;
    let mut tokens = 0usize;
    let mut cost = 0.0_f64;
    let mut scores = Vec::new();
    for row in rows {
        let (status, t, c, res_c, s, src) =
            row.map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
        let t_usize = validate_db_usize(t, "tokens_used", usize::MAX)?;
        let c_ok = validate_db_cost(c, "cost_usd")?;
        let res_ok = validate_db_cost(res_c, "reserved_cost_usd")?;
        trials = trials.saturating_add(1);
        tokens = tokens.saturating_add(t_usize);
        if status == "in_flight" {
            cost += c_ok.max(res_ok);
        } else {
            cost += c_ok;
        }
        if status == "done" {
            scores.push((s, src));
        }
    }
    Ok((trials, tokens, cost, scores))
}

fn load_ledger(conn: &Connection, session_id: Option<&str>) -> rusqlite::Result<Vec<TrialEntry>> {
    let map_row = |r: &rusqlite::Row<'_>| {
        Ok(TrialEntry {
            trial_id: r.get(0)?,
            session_id: r.get(1)?,
            strategist_model: r.get(2)?,
            provider: r.get(3)?,
            status: r.get(4)?,
            score: r.get(5)?,
            score_source: r.get(6)?,
            tokens_used: r.get::<_, i64>(7)?.max(0) as usize,
            cost_usd: r.get(8)?,
            wall_ms: r.get::<_, i64>(9)?.max(0) as u64,
            decision: StrategistAction::from_db(&r.get::<_, String>(10)?),
            reason: r.get(11)?,
            created_at: r.get(12)?,
        })
    };
    match session_id {
        Some(sid) => {
            let mut stmt = conn.prepare(
                "SELECT trial_id, session_id, strategist_model, provider, status, score, score_source,
                        tokens_used, cost_usd, wall_ms, decision, reason, created_at
                 FROM strategist_trials
                 WHERE session_id = ?1
                 ORDER BY rowid ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![sid, MAX_LEDGER_LIMIT], map_row)?;
            rows.collect()
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT trial_id, session_id, strategist_model, provider, status, score, score_source,
                        tokens_used, cost_usd, wall_ms, decision, reason, created_at
                 FROM strategist_trials
                 ORDER BY rowid ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![MAX_LEDGER_LIMIT], map_row)?;
            rows.collect()
        }
    }
}

fn strip_fence(s: &str) -> &str {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        if let Some(body) = rest.strip_suffix("```") {
            return match body.find('\n') {
                Some(i) => body[i + 1..].trim(),
                None => body.trim(),
            };
        }
    }
    t
}

fn extract_code_block(text: &str) -> String {
    if let Some(start) = text.find("```") {
        let after = &text[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
        let body = &after[body_start..];
        if let Some(end) = body.find("```") {
            return body[..end].to_string();
        }
    }
    text.to_string()
}

/// Strictly parses a model-stated JSON reply:
/// `{"score": <0.0..=1.0>, "action_hint": "...", "plan": "..."}`
/// Rejects extra unknown fields, duplicate keys, non-object JSON, or
/// missing/non-finite/out-of-range scores fail-closed as `(0.0, "unparseable_reply")`.
fn parse_model_reply(reply: &str) -> (f64, &'static str, Option<String>, Option<String>) {
    let Ok(val) = crate::tools::json::parse_strict(strip_fence(reply)) else {
        return (0.0, "unparseable_reply", None, None);
    };
    let Some(obj) = val.as_object() else {
        return (0.0, "unparseable_reply", None, None);
    };
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "score" | "action_hint" | "plan"))
    {
        return (0.0, "unparseable_reply", None, None);
    }
    let Some(score) = obj
        .get("score")
        .and_then(|v| v.as_f64())
        .filter(|x| x.is_finite() && (0.0..=1.0).contains(x))
    else {
        return (0.0, "unparseable_reply", None, None);
    };
    let action_hint = match obj.get("action_hint") {
        None => None,
        Some(v) => match v.as_str() {
            Some(s) => Some(s.to_string()),
            None => return (0.0, "unparseable_reply", None, None),
        },
    };
    let plan = match obj.get("plan") {
        None => None,
        Some(v) => match v.as_str() {
            Some(s) => Some(s.to_string()),
            None => return (0.0, "unparseable_reply", None, None),
        },
    };
    (score, "model_stated", action_hint, plan)
}

#[allow(clippy::too_many_arguments)]
fn decide_next(
    eff: &StrategistHardBudget,
    prior_scores: &[(f64, String)],
    cumulative_trials: usize,
    cumulative_tokens: usize,
    cumulative_cost_usd: f64,
    score: f64,
    score_source: &str,
    target_score: f64,
    has_tests: bool,
    restrict_egress: bool,
) -> (StrategistAction, String) {
    // Walk forward tracking running best; count only trailing consecutive
    // non-improving verified/model-stated trials since the last strict improvement.
    let mut running_best: Option<f64> = None;
    let mut non_improving = 0usize;
    for &(s, ref src) in prior_scores {
        if src == "sandbox_not_verified" {
            continue;
        }
        match running_best {
            None => {
                running_best = Some(s);
                non_improving = 0;
            }
            Some(best) if s > best + 1e-6 => {
                running_best = Some(s);
                non_improving = 0;
            }
            Some(_) => {
                non_improving += 1;
            }
        }
    }
    if score_source != "sandbox_not_verified" {
        match running_best {
            None => {
                non_improving = 0;
            }
            Some(best) if score > best + 1e-6 => {
                non_improving = 0;
            }
            Some(_) => {
                non_improving += 1;
            }
        }
    }

    let can_converge = if has_tests {
        score_source == "sandbox_passed"
    } else {
        score_source == "model_stated"
    };

    if cumulative_cost_usd >= eff.max_total_cost_usd - EPS_USD {
        (
            StrategistAction::HaltBudgetExceeded,
            format!(
                "Hard USD budget (${:.2}) reached (spent ${:.6}).",
                eff.max_total_cost_usd, cumulative_cost_usd
            ),
        )
    } else if cumulative_tokens >= eff.max_total_tokens {
        (
            StrategistAction::HaltBudgetExceeded,
            format!(
                "Hard token budget ({}) reached (used {}).",
                eff.max_total_tokens, cumulative_tokens
            ),
        )
    } else if cumulative_trials >= eff.max_trials {
        (
            StrategistAction::HaltBudgetExceeded,
            format!("Hard trial budget ({}) reached.", eff.max_trials),
        )
    } else if score_source == "sandbox_not_verified" {
        (
            StrategistAction::ContinueLocal,
            "Sandbox verification could not run (sandbox_not_verified); not counting as converged or stagnant.".into(),
        )
    } else if can_converge && score >= target_score {
        (
            StrategistAction::HaltConverged,
            format!(
                "Target score {:.2} reached (score {:.2}, source {}).",
                target_score, score, score_source
            ),
        )
    } else if non_improving >= eff.stagnation_limit {
        if restrict_egress {
            (
                StrategistAction::CompactAndRetry,
                "Stagnation detected under restricted privacy mode: compacting context and retrying locally (frontier escalation blocked).".into(),
            )
        } else {
            (
                StrategistAction::EscalateFrontier,
                format!(
                    "Stagnation across {} trials; escalating single step to frontier verifier.",
                    non_improving
                ),
            )
        }
    } else {
        (
            StrategistAction::ContinueLocal,
            "Within hard budgets and making progress; continue local strategist.".into(),
        )
    }
}

fn usage_row(resp: &GenerationResponse) -> UsageRecord {
    UsageRecord {
        id: Uuid::new_v4().to_string(),
        session_id: "strategist-step".to_string(),
        provider: resp.provider_used.clone(),
        model_id: resp.model_used.clone(),
        residency: resp.metrics.residency.clone(),
        input_tokens: resp.metrics.input_tokens,
        output_tokens: resp.metrics.output_tokens,
        cached_tokens: resp.metrics.cached_tokens,
        ttft_ms: resp.metrics.ttft_ms,
        cold_load_ms: resp.metrics.cold_load_ms,
        tok_per_sec: resp.metrics.tok_per_sec,
        cache_hit_rate: resp.metrics.cache_hit_rate,
        context_used: resp.metrics.context_used,
        context_limit: resp.metrics.context_limit,
        est_cost_usd: resp.metrics.est_cost_usd,
        cost_source: resp.metrics.cost_source.clone(),
        created_at: Utc::now().to_rfc3339(),
        cache: crate::db::UsageCacheFields::from_metrics(&resp.metrics),
    }
}

fn validate_provider_model_endpoint(
    raw_provider: &str,
    raw_model_id: &str,
    raw_endpoint: Option<&str>,
) -> Result<(String, String, Option<String>), axum::response::Response> {
    let provider = raw_provider.trim().to_string();
    let model_id = raw_model_id.trim().to_string();
    let endpoint = raw_endpoint
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_string);

    if !(is_local_engine(&provider) || is_third_party_api(&provider)) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            format!(
                "Unsupported provider '{}'. Use a local engine or a supported third-party API provider.",
                provider
            ),
        ));
    }
    if model_id.is_empty()
        || model_id.len() > MAX_MODEL_ID_LEN
        || model_id.chars().any(char::is_control)
    {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            format!(
                "model_id must be 1..={} characters with no control characters.",
                MAX_MODEL_ID_LEN
            ),
        ));
    }
    if let Some(ep) = endpoint.as_deref() {
        if ep.chars().count() > MAX_ENDPOINT_CHARS || ep.chars().any(char::is_control) {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                format!(
                    "endpoint must be at most {} characters with no control characters.",
                    MAX_ENDPOINT_CHARS
                ),
            ));
        }
        if !(is_local_engine(&provider) || provider == "openai_compat") {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "A server address can only be set for a local engine or a custom OpenAI-compatible server.",
            ));
        }
    }
    if provider == "openai_compat" && endpoint.is_none() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "A custom OpenAI-compatible provider needs a server address.",
        ));
    }
    Ok((provider, model_id, endpoint))
}

fn resolve_model(
    state: &AppState,
    req: &StrategistStepRequest,
) -> Result<(String, String, Option<String>), axum::response::Response> {
    let raw_ep = req
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());

    match (req.provider.as_deref(), req.model_id.as_deref()) {
        (Some(p), Some(m)) => validate_provider_model_endpoint(p, m, raw_ep),
        (None, None) => {
            if raw_ep.is_some() {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "An endpoint cannot be set without specifying provider and model_id.",
                ));
            }
            match crate::spend::slots::get(&state.db, "draft") {
                Ok(Some(s)) => {
                    validate_provider_model_endpoint(&s.provider, &s.model_id, s.endpoint.as_deref())
                }
                Ok(None) => Err(err_resp(
                    StatusCode::CONFLICT,
                    "No draft model is set. Pick one in Settings > Utility models, or send provider and model_id. No paid model is chosen for you.",
                )),
                Err(e) => Err(err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string())),
            }
        }
        _ => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Send both provider and model_id, or neither.",
        )),
    }
}

async fn step_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Json(req): Json<StrategistStepRequest>,
) -> impl IntoResponse {
    // 1. Read-only request validation (never creates/tightens a session row on 400).
    if let Err(msg) = validate_request(&req) {
        return err_resp(StatusCode::BAD_REQUEST, msg);
    }

    // 2. Resolve and validate model/provider/endpoint (read-only, 400/409).
    let (provider, model_id, endpoint) = match resolve_model(&state, &req) {
        Ok(x) => x,
        Err(resp) => return resp,
    };

    // 3. Read-only privacy folding: request class + persisted strategist session +
    //    chat session (if present) + gateway-wide Local Only lock.
    let prior_privacy =
        match state.db.with_conn(|conn| Ok(read_session_privacy(conn, &req.session_id)?)) {
            Ok(p) => p,
            Err(e) => return err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
        };
    let chat_privacy = match state.db.get_session(&req.session_id) {
        Ok(s) => s.map(|r| r.privacy_class),
        Err(e) => return err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    };
    let req_privacy = req
        .privacy_class
        .as_deref()
        .map(crate::privacy::normalize)
        .unwrap_or(crate::privacy::API_OK);
    let mut folded_privacy = req_privacy;
    if let Some(p) = prior_privacy.as_deref() {
        folded_privacy = crate::privacy::stricter(folded_privacy, p);
    }
    if let Some(p) = chat_privacy.as_deref() {
        folded_privacy = crate::privacy::stricter(folded_privacy, p);
    }
    let effective_privacy = crate::privacy::effective(&state.db, &[folded_privacy]);
    let local_only = effective_privacy == crate::privacy::LOCAL_ONLY;
    let restrict_egress = effective_privacy != crate::privacy::API_OK;

    if local_only && is_third_party_api(&provider) {
        return err_resp(
            StatusCode::CONFLICT,
            format!(
                "Local Only mode blocks third-party API provider '{}'.",
                provider
            ),
        );
    }
    let endpoint = if local_only {
        if let Some(ep) = endpoint.as_deref().filter(|s| !s.trim().is_empty()) {
            if let Err(e) = validate_endpoint(&provider, ep, true) {
                return err_resp(StatusCode::CONFLICT, e.to_string());
            }
            Some(ep.to_string())
        } else {
            match crate::spend::slots::local_only_target_for(FEATURE, &provider, None) {
                Ok(ep) => Some(ep),
                Err(msg) => return err_resp(StatusCode::CONFLICT, msg),
            }
        }
    } else if let Some(ep) = endpoint.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Err(e) = validate_endpoint(&provider, ep, false) {
            return err_resp(StatusCode::BAD_REQUEST, e.to_string());
        }
        Some(ep.to_string())
    } else {
        None
    };

    if restrict_egress && destination(&provider, endpoint.as_deref()).is_paid() {
        return err_resp(
            StatusCode::CONFLICT,
            format!(
                "Privacy class '{}' blocks paid provider '{}'.",
                effective_privacy, provider
            ),
        );
    }

    // 4. Model integrity gate (read-only/audit, before creating/tightening session row).
    if let Err(reason) =
        crate::model_integrity::gate_chat_request(&state.db, "strategist_step", &[&model_id])
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": reason, "type": "model_integrity", "sent": false })),
        )
            .into_response();
    }

    // 5. Build prompt & generation request and compute input token bound.
    let has_tests = req
        .test_code
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let messages = if has_tests {
        vec![ChatMessage {
            role: "user".to_string(),
            content: req.prompt.clone(),
        }]
    } else {
        vec![
            ChatMessage {
                role: "system".to_string(),
                content: "Reply with one JSON object and nothing else: {\"score\": <0.0..=1.0>, \"action_hint\": \"...\", \"plan\": \"...\"}. No other keys.".to_string(),
            },
            ChatMessage {
                role: "user".to_string(),
                content: req.prompt.clone(),
            },
        ]
    };

    let mut gen_req = GenerationRequest {
        provider: provider.clone(),
        model_id: model_id.clone(),
        endpoint,
        privacy_class: effective_privacy.clone(),
        explanation_level: "Technical".to_string(),
        messages,
        temperature: 0.2,
        max_tokens: 2048,
        context_limit: 32_000,
    };

    let input_bound = crate::providers::input_token_bound(&gen_req, &ReplayHistory::default())
        .max(0) as usize;

    // 6. Atomic BEGIN IMMEDIATE reservation: lock/tighten budget & privacy_class,
    //    re-check provider/endpoint against locked_privacy, sum ALL rows
    //    (including in_flight), pre-check limits + input token bound,
    //    and pre-insert the 'in_flight' trial row BEFORE calling any model.
    let trial_id = Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();
    let reserve_res = state.db.with_conn(|conn| {
        let tx = crate::db::begin_step(conn)?;
        let (eff, locked_privacy) = match lock_or_check_session(
            &tx,
            &req.session_id,
            req.budget.as_ref(),
            &effective_privacy,
        ) {
            Ok(x) => x,
            Err(pair) => return Ok(Err(pair)),
        };

        // Re-check (provider, endpoint) against the locked privacy class under
        // the write lock so a concurrent downgrade/tighten race cannot slip a
        // paid/external call through before inserting 'in_flight'.
        let locked_local_only = locked_privacy == crate::privacy::LOCAL_ONLY;
        let locked_restrict_egress = locked_privacy != crate::privacy::API_OK;
        if locked_local_only && is_third_party_api(&provider) {
            return Ok(Err((
                StatusCode::CONFLICT,
                format!(
                    "Local Only mode blocks third-party API provider '{}'.",
                    provider
                ),
            )));
        }
        if let Some(ep) = gen_req.endpoint.as_deref() {
            if let Err(e) = validate_endpoint(&provider, ep, locked_local_only) {
                return Ok(Err((StatusCode::CONFLICT, e.to_string())));
            }
        }
        if locked_restrict_egress && destination(&provider, gen_req.endpoint.as_deref()).is_paid() {
            return Ok(Err((
                StatusCode::CONFLICT,
                format!(
                    "Privacy class '{}' blocks paid provider '{}'.",
                    locked_privacy, provider
                ),
            )));
        }

        let (prev_trials, prev_tokens, prev_cost, prior_scores) =
            match load_session_totals(&tx, &req.session_id) {
                Ok(x) => x,
                Err(pair) => return Ok(Err(pair)),
            };

        let pre_halt_reason = if prev_cost >= eff.max_total_cost_usd - EPS_USD {
            Some(format!(
                "Hard USD budget (${:.2}) already exhausted (spent ${:.6}).",
                eff.max_total_cost_usd, prev_cost
            ))
        } else if prev_tokens >= eff.max_total_tokens {
            Some(format!(
                "Hard token budget ({}) already exhausted (used {}).",
                eff.max_total_tokens, prev_tokens
            ))
        } else if prev_trials >= eff.max_trials {
            Some(format!(
                "Hard trial budget ({}) already exhausted.",
                eff.max_trials
            ))
        } else if input_bound > eff.max_total_tokens.saturating_sub(prev_tokens) {
            Some(format!(
                "Prompt input token bound ({}) exceeds remaining token budget ({}).",
                input_bound,
                eff.max_total_tokens.saturating_sub(prev_tokens)
            ))
        } else {
            None
        };

        if let Some(reason) = pre_halt_reason {
            tx.commit()?;
            return Ok(Ok(Err((prev_trials, prev_tokens, prev_cost, reason))));
        }

        tx.execute(
            "INSERT INTO strategist_trials
                (trial_id, session_id, strategist_model, provider, status, reserved_cost_usd,
                 score, score_source, tokens_used, cost_usd, wall_ms, decision, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, 'in_flight', 0.0, 0.0, 'in_flight', ?5, 0.0, 0, 'continue_local', 'in_flight', ?6)",
            params![trial_id, req.session_id, model_id, provider, input_bound as i64, created_at],
        )?;
        tx.commit()?;
        Ok(Ok(Ok((eff, locked_privacy, prev_trials, prev_tokens, prev_cost, prior_scores))))
    });

    let (eff, locked_privacy, prev_trials, prev_tokens, prev_cost, prior_scores) = match reserve_res {
        Ok(Ok(Ok(x))) => x,
        Ok(Ok(Err((prev_trials, prev_tokens, prev_cost, reason)))) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "entry": null,
                    "decision": StrategistAction::HaltBudgetExceeded,
                    "reason": reason,
                    "model_called": false,
                    "sent": false,
                    "cumulative_trials": prev_trials,
                    "cumulative_tokens": prev_tokens,
                    "cumulative_cost_usd": prev_cost,
                })),
            )
                .into_response();
        }
        Ok(Err((st, msg))) => return err_resp(st, msg),
        Err(e) => return err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    };

    let mut guard = TrialReservationGuard::new(state.db.clone(), trial_id.clone(), input_bound);
    gen_req.privacy_class = locked_privacy.to_string();
    let restrict_egress = restrict_egress || locked_privacy != crate::privacy::API_OK;

    // 7. Spend reservation capped by remaining session USD budget and 1 call.
    let remaining_cost_budget = (eff.max_total_cost_usd - prev_cost).max(0.0);
    let limits = match crate::spend::RunLimits::from_env() {
        Ok(l) => l,
        Err(e) => {
            guard.delete_unsent();
            return (e.status(), Json(e.to_json())).into_response();
        }
    };
    let run = crate::spend::Run::start(
        &owner.label(),
        limits.lowered(Some(remaining_cost_budget), Some(1)),
    );
    let permit = match crate::spend::reserve(&state.db, &run, &gen_req) {
        Ok(p) => p,
        Err(e) => {
            guard.delete_unsent();
            return (e.status(), Json(e.to_json())).into_response();
        }
    };
    let reserved_usd = permit.reserved_usd().max(0.0);
    let cost_reserve_res = state.db.with_conn(|conn| {
        let tx = crate::db::begin_step(conn)?;
        let mut stmt = tx.prepare(
            "SELECT status, cost_usd, reserved_cost_usd
             FROM strategist_trials
             WHERE session_id = ?1 AND trial_id != ?2",
        )?;
        let rows = stmt.query_map(params![req.session_id, trial_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, f64>(2)?,
            ))
        })?;
        let mut other_cost = 0.0_f64;
        for row in rows {
            let (status, c, res_c) = row?;
            let c_ok = match validate_db_cost(c, "cost_usd") {
                Ok(v) => v,
                Err(pair) => return Ok(Err(pair)),
            };
            let res_ok = match validate_db_cost(res_c, "reserved_cost_usd") {
                Ok(v) => v,
                Err(pair) => return Ok(Err(pair)),
            };
            if status == "in_flight" {
                other_cost += c_ok.max(res_ok);
            } else {
                other_cost += c_ok;
            }
        }
        drop(stmt);
        if other_cost + reserved_usd > eff.max_total_cost_usd + EPS_USD {
            return Ok(Ok(Err(other_cost)));
        }
        tx.execute(
            "UPDATE strategist_trials
             SET reserved_cost_usd = ?1
             WHERE trial_id = ?2 AND status = 'in_flight'",
            params![reserved_usd, trial_id],
        )?;
        tx.commit()?;
        Ok(Ok(Ok(other_cost)))
    });
    match cost_reserve_res {
        Ok(Ok(Ok(_other_cost))) => {
            guard.set_reserved_cost_usd(reserved_usd);
        }
        Ok(Ok(Err(other_cost))) => {
            guard.delete_unsent();
            drop(permit);
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "entry": null,
                    "decision": StrategistAction::HaltBudgetExceeded,
                    "reason": format!(
                        "Hard USD budget (${:.2}) would be exceeded by reservation (other ${:.6} + reserved ${:.6}).",
                        eff.max_total_cost_usd, other_cost, reserved_usd
                    ),
                    "model_called": false,
                    "sent": false,
                    "cumulative_trials": prev_trials,
                    "cumulative_tokens": prev_tokens,
                    "cumulative_cost_usd": other_cost,
                })),
            )
                .into_response();
        }
        Ok(Err((st, msg))) => {
            guard.delete_unsent();
            drop(permit);
            return err_resp(st, msg);
        }
        Err(e) => {
            guard.delete_unsent();
            drop(permit);
            return err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string());
        }
    }

    // 8. Execute real model call with server-side timing.
    let (was_warm, cold) = state.warm_pool.ensure_warm(&provider, &model_id);
    let t0 = std::time::Instant::now();
    guard.mark_sent_conservative();
    let mut resp = match generate_completion(&gen_req, &permit, &state.vault, was_warm, cold).await {
        Ok(r) => r,
        Err(e) => {
            guard.set_sent(permit.was_sent());
            let wall_ms = t0.elapsed().as_millis() as u64;
            if let Some(d) = e.downcast_ref::<Declined>() {
                let _ = state.db.record_usage(&d.usage_record("strategist-step"));
                let declined_tokens = (d.metrics.input_tokens.max(0) as usize)
                    .saturating_add(d.metrics.output_tokens.max(0) as usize);
                let declined_cost = d.metrics.est_cost_usd.max(0.0);
                let _ = guard.update_terminal(
                    "declined",
                    0.0,
                    "provider_declined",
                    declined_tokens,
                    declined_cost,
                    wall_ms,
                    "halted_declined",
                    "Provider declined the strategist request.",
                );
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": d.message(), "declined": d.to_json() })),
                )
                    .into_response();
            }
            let is_unreachable = e
                .downcast_ref::<crate::providers::model_origin::Unreachable>()
                .is_some();
            if !permit.was_sent() {
                guard.delete_unsent();
                if is_unreachable {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({ "error": "The strategist model endpoint was unreachable.", "sent": false })),
                    )
                        .into_response();
                }
                return err_resp(
                    StatusCode::CONFLICT,
                    "A safety check blocked the request before it was sent.",
                );
            }
            let _ = guard.update_terminal(
                "failed",
                0.0,
                "provider_error",
                0,
                reserved_usd,
                wall_ms,
                "halt_budget_exceeded",
                "provider_error_after_send",
            );
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "The strategist model call failed.", "sent": true })),
            )
                .into_response();
        }
    };
    let wall_ms = t0.elapsed().as_millis() as u64;
    let cost_usd = permit.settle(&mut resp.metrics).max(0.0);
    let _ = state.db.record_usage(&usage_row(&resp));

    // Server-measured token count only (saturating_add).
    let tokens_used = (resp.metrics.input_tokens.max(0) as usize)
        .saturating_add(resp.metrics.output_tokens.max(0) as usize);
    guard.set_settled(tokens_used, cost_usd);

    // Honest scoring: sandbox verdict if test_code is provided, else strict JSON parse.
    let (score, score_source, action_hint, plan) = if let Some(test_code) =
        req.test_code.as_deref().filter(|t| !t.trim().is_empty())
    {
        let code = extract_code_block(&resp.text);
        let verification = code_verify::verify_python_code(&code, test_code).await;
        match verification.verdict {
            Verdict::Passed => (1.0, "sandbox_passed", None, None),
            Verdict::Failed => (0.0, "sandbox_failed", None, None),
            Verdict::NotVerified => (0.0, "sandbox_not_verified", None, None),
        }
    } else {
        parse_model_reply(&resp.text)
    };

    let cumulative_trials = prev_trials.saturating_add(1);
    let cumulative_tokens = prev_tokens.saturating_add(tokens_used);
    let cumulative_cost_usd = prev_cost + cost_usd;

    let (decision, reason) = decide_next(
        &eff,
        &prior_scores,
        cumulative_trials,
        cumulative_tokens,
        cumulative_cost_usd,
        score,
        score_source,
        req.target_score,
        has_tests,
        restrict_egress,
    );

    if let Err(e) = guard.update_terminal(
        "done",
        score,
        score_source,
        tokens_used,
        cost_usd,
        wall_ms,
        decision.as_str(),
        &reason,
    ) {
        return err_resp(StatusCode::SERVICE_UNAVAILABLE, e);
    }

    let entry = TrialEntry {
        trial_id,
        session_id: req.session_id,
        strategist_model: model_id,
        provider,
        status: "done".to_string(),
        score,
        score_source: score_source.to_string(),
        tokens_used,
        cost_usd,
        wall_ms,
        decision: decision.clone(),
        reason: reason.clone(),
        created_at,
    };

    (
        StatusCode::OK,
        Json(StrategistStepOutput {
            entry: Some(entry),
            decision,
            reason,
            model_called: true,
            cumulative_trials,
            cumulative_tokens,
            cumulative_cost_usd,
            action_hint,
            plan,
        }),
    )
        .into_response()
}

async fn ledger_handler(
    OwnerOnly(_owner): OwnerOnly,
    State(state): State<AppState>,
    Query(q): Query<LedgerQuery>,
) -> impl IntoResponse {
    if let Some(sid) = q.session_id.as_deref() {
        if let Err(msg) = validate_session_id(sid) {
            return err_resp(StatusCode::BAD_REQUEST, msg);
        }
    }
    match state
        .db
        .with_conn(|conn| Ok(load_ledger(conn, q.session_id.as_deref())?))
    {
        Ok(entries) => (StatusCode::OK, Json(json!({ "entries": entries }))).into_response(),
        Err(e) => err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    }
}
