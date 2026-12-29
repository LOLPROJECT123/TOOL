//! The strategist step (issue #44): the owner asks a small model once, the
//! answer is checked, and a suggestion for the next step comes back. Nothing
//! is repeated or started on its own.
//!
//! Every step passes the privacy, paid, file-check and spend gates. What a
//! session has used is read from the spend ledger (money) and the step rows
//! (tokens), and a session that has halted takes no more steps.

mod run;
#[cfg(test)]
mod tests;

use crate::api::code_verify::{self, Verdict};
use crate::api::AppState;
use crate::db::UsageRecord;
use crate::principal::OwnerOnly;
use crate::providers::{
    destination, generate_completion, is_local_engine, is_third_party_api, replay::ReplayHistory,
    scrub_upstream_error, validate_endpoint, ChatMessage, Declined, GenerationRequest,
    GenerationResponse,
};
use axum::{
    extract::{
        rejection::{JsonRejection, QueryRejection},
        Query, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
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
/// The shortest answer a step asks for. Every provider path asks for at least
/// this, so a session with less left is refused.
const MIN_OUTPUT_TOKENS: usize = 512;
const MAX_OUTPUT_TOKENS: usize = 2048;
const MAX_SESSION_ID_CHARS: usize = 128;
const MAX_ANSWER_CHARS: usize = 16_000;
const MAX_PROMPT_CHARS: usize = 32_000;
const MAX_MODEL_ID_LEN: usize = 200;
const MAX_ENDPOINT_CHARS: usize = 300;
const MAX_LEDGER_LIMIT: i64 = 500;
/// The most sessions kept. A session holds at most `SERVER_MAX_TRIALS` step
/// rows, so this bounds both tables.
const MAX_SESSIONS: i64 = 200;
/// How much of a refusal's text is passed on, in characters.
const MAX_REFUSAL_CHARS: usize = 600;
const EPS_USD: f64 = 1e-12;
const SCORE_EPS: f64 = 1e-6;
const FEATURE: &str = "The strategist step";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/router/strategist/step",
            post(step_handler).layer(axum::middleware::from_fn(crate::stops::stoppable)),
        )
        .route("/router/strategist/ledger", get(ledger_handler))
        .merge(run::routes())
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS strategist_step_sessions (
            session_id TEXT PRIMARY KEY,
            max_trials INTEGER NOT NULL,
            max_total_tokens INTEGER NOT NULL,
            max_total_cost_usd REAL NOT NULL,
            stagnation_limit INTEGER NOT NULL,
            privacy_class TEXT NOT NULL,
            halted TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS strategist_step_trials (
            trial_id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            strategist_model TEXT NOT NULL,
            provider TEXT NOT NULL,
            status TEXT NOT NULL,
            ledger_run_id TEXT,
            score REAL,
            score_source TEXT NOT NULL,
            tokens_used INTEGER,
            tokens_reserved INTEGER NOT NULL,
            wall_ms INTEGER,
            decision TEXT,
            reason TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_strategist_step_trials_session
            ON strategist_step_trials(session_id);
        "#,
    )?;
    // Databases from before steps kept their answer.
    let has_answer = conn
        .prepare("SELECT 1 FROM pragma_table_info('strategist_step_trials') WHERE name = 'answer'")?
        .exists([])?;
    if !has_answer {
        conn.execute("ALTER TABLE strategist_step_trials ADD COLUMN answer TEXT", [])?;
    }
    // The run an answered step was taken in. Empty for a step asked by itself
    // and for steps from before this.
    let has_run = conn
        .prepare("SELECT 1 FROM pragma_table_info('strategist_step_trials') WHERE name = 'run_id'")?
        .exists([])?;
    if !has_run {
        conn.execute("ALTER TABLE strategist_step_trials ADD COLUMN run_id TEXT", [])?;
    }
    run::migrate(conn)
}

/// For the gateway's start only, not for every `Database::open`: a step still
/// marked as running was cut off when the gateway stopped. Whether it had been
/// sent is not known, so its ledger reservation stays counted and it is shown
/// as possibly billed.
pub fn fail_interrupted_steps(db: &crate::db::Database) -> anyhow::Result<usize> {
    db.with_conn(|conn| {
        run::fail_unfinished(conn)?;
        Ok(conn.execute(
            "UPDATE strategist_step_trials
             SET status = 'cancelled', score_source = 'interrupted', decision = 'cancelled',
                 reason = 'The gateway stopped while this step was running. It may have been billed; what was reserved for it stays counted.'
             WHERE status = 'in_flight'",
            [],
        )?)
    })
}

/// Steps whose end could not be written. Their rows still say running.
static UNCLOSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn note_unclosed(trial_id: &str) {
    UNCLOSED.lock().unwrap_or_else(|e| e.into_inner()).push(trial_id.to_string());
}

fn is_unclosed(trial_id: &str) -> bool {
    UNCLOSED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|t| t == trial_id)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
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
}

/// A budget as a request sends it. A field left out keeps the session's value,
/// or the server's default for a new session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetRequest {
    pub max_trials: Option<usize>,
    pub max_total_tokens: Option<usize>,
    pub max_total_cost_usd: Option<f64>,
    pub stagnation_limit: Option<usize>,
}

impl BudgetRequest {
    fn over(&self, base: &StrategistHardBudget) -> StrategistHardBudget {
        StrategistHardBudget {
            max_trials: self.max_trials.unwrap_or(base.max_trials),
            max_total_tokens: self.max_total_tokens.unwrap_or(base.max_total_tokens),
            max_total_cost_usd: self.max_total_cost_usd.unwrap_or(base.max_total_cost_usd),
            stagnation_limit: self.stagnation_limit.unwrap_or(base.stagnation_limit),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StrategistAction {
    ContinueLocal,
    CompactAndRetry,
    EscalateFrontier,
    HaltConverged,
    HaltBudgetExceeded,
    HaltNotVerified,
    HaltDeclined,
    ProviderError,
    Cancelled,
}

impl StrategistAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            StrategistAction::ContinueLocal => "continue_local",
            StrategistAction::CompactAndRetry => "compact_and_retry",
            StrategistAction::EscalateFrontier => "escalate_frontier",
            StrategistAction::HaltConverged => "halt_converged",
            StrategistAction::HaltBudgetExceeded => "halt_budget_exceeded",
            StrategistAction::HaltNotVerified => "halt_not_verified",
            StrategistAction::HaltDeclined => "halt_declined",
            StrategistAction::ProviderError => "provider_error",
            StrategistAction::Cancelled => "cancelled",
        }
    }

    fn from_db(s: &str) -> Option<StrategistAction> {
        use StrategistAction::*;
        [
            ContinueLocal,
            CompactAndRetry,
            EscalateFrontier,
            HaltConverged,
            HaltBudgetExceeded,
            HaltNotVerified,
            HaltDeclined,
            ProviderError,
            Cancelled,
        ]
        .into_iter()
        .find(|a| a.as_str() == s)
    }

    /// No further step of the session is taken after one of these.
    fn halts(&self) -> bool {
        matches!(
            self,
            StrategistAction::HaltConverged
                | StrategistAction::HaltBudgetExceeded
                | StrategistAction::HaltNotVerified
                | StrategistAction::HaltDeclined
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TrialEntry {
    pub trial_id: String,
    pub session_id: String,
    pub strategist_model: String,
    pub provider: String,
    pub status: String,
    /// `None`: there is no score (running, failed, declined, not readable or
    /// not checked).
    pub score: Option<f64>,
    pub score_source: String,
    /// `None`: the provider did not report it.
    pub tokens_used: Option<usize>,
    /// "measured" or "not_measured".
    pub tokens_source: &'static str,
    /// Held against the session's token limit until the use is measured.
    pub tokens_reserved: usize,
    /// What the spend ledger counts for this step.
    pub cost_usd: Option<f64>,
    /// False: `cost_usd` is what stays reserved, not a known charge.
    pub cost_confirmed: bool,
    /// The text for the owner. `None`: the reply held none.
    pub answer: Option<String>,
    pub wall_ms: Option<u64>,
    pub decision: Option<StrategistAction>,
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
    pub budget: Option<BudgetRequest>,
    /// Allows a paid model for this step, beside the owner's own setting.
    #[serde(default)]
    pub allow_paid: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StrategistStepOutput {
    pub entry: TrialEntry,
    pub decision: StrategistAction,
    pub reason: String,
    pub model_called: bool,
    /// True: the session takes no more steps.
    pub halted: bool,
    pub cumulative_trials: usize,
    /// Counted against the session's token limit.
    pub cumulative_tokens: usize,
    /// "measured", or "includes_reserved" when a step's use is not known.
    pub cumulative_tokens_source: &'static str,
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

/// One running step. Dropped without `finish` (an error, Stop, a closed
/// connection): its row is removed if nothing was sent, else kept as
/// cancelled. The permit settles the money by the same rule.
struct StepGuard {
    db: crate::db::Database,
    trial_id: String,
    permit: Option<crate::spend::Permit>,
    /// Set once the permit is used up by `settle`.
    sent: bool,
    /// Measured token use, once known.
    tokens: Option<usize>,
    done: bool,
}

/// How a sent step ended.
struct Ending<'a> {
    status: &'a str,
    score: Option<f64>,
    score_source: &'a str,
    tokens: Option<usize>,
    wall_ms: u64,
    decision: StrategistAction,
    reason: &'a str,
}

impl StepGuard {
    fn new(db: crate::db::Database, trial_id: String) -> Self {
        Self {
            db,
            trial_id,
            permit: None,
            sent: false,
            tokens: None,
            done: false,
        }
    }

    fn was_sent(&self) -> bool {
        self.sent || self.permit.as_ref().is_some_and(|p| p.was_sent())
    }

    fn remove_unsent(&self) -> anyhow::Result<()> {
        self.db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM strategist_step_trials WHERE trial_id = ?1 AND status = 'in_flight'",
                params![self.trial_id],
            )?;
            Ok(())
        })
    }

    /// Nothing was sent: the step leaves no row and costs nothing.
    fn discard(mut self) {
        self.done = true;
        if let Err(e) = self.remove_unsent() {
            note_unclosed(&self.trial_id);
            tracing::error!(error = %e, "a strategist step that was not sent could not be removed");
        }
    }

    fn finish(mut self, session_id: &str, end: Ending<'_>) -> anyhow::Result<()> {
        self.done = true;
        let written = self.db.with_conn(|conn| {
            let tx = crate::db::begin_step(conn)?;
            tx.execute(
                "UPDATE strategist_step_trials
                 SET status = ?1, score = ?2, score_source = ?3, tokens_used = ?4,
                     wall_ms = ?5, decision = ?6, reason = ?7
                 WHERE trial_id = ?8",
                params![
                    end.status,
                    end.score,
                    end.score_source,
                    end.tokens.map(|t| t as i64),
                    end.wall_ms as i64,
                    end.decision.as_str(),
                    end.reason,
                    self.trial_id,
                ],
            )?;
            if end.decision.halts() {
                tx.execute(
                    "UPDATE strategist_step_sessions SET halted = ?1 WHERE session_id = ?2",
                    params![end.reason, session_id],
                )?;
            }
            tx.commit()?;
            Ok(())
        });
        if written.is_err() {
            note_unclosed(&self.trial_id);
        }
        written
    }
}

impl Drop for StepGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // As in `spend::Permit::drop`: a panic while the database was held
        // leaves its lock unusable, and a panic leaving a drop during another
        // one ends the process, so it stops here. The row stays `in_flight`,
        // which the limits count.
        let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !self.was_sent() {
                return self.remove_unsent();
            }
            self.db.with_conn(|conn| {
                conn.execute(
                    "UPDATE strategist_step_trials
                     SET status = 'cancelled', score_source = 'cancelled', tokens_used = ?1,
                         decision = 'cancelled',
                         reason = 'Stopped or cut off after the call was sent. What was reserved for it stays counted.'
                     WHERE trial_id = ?2 AND status = 'in_flight'",
                    params![self.tokens.map(|t| t as i64), self.trial_id],
                )?;
                Ok(())
            })
        }));
        let failed = match written {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => "the database lock is unusable".to_string(),
        };
        note_unclosed(&self.trial_id);
        tracing::error!(error = %failed, "a strategist step could not be closed; it stays counted");
    }
}

fn err_resp(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into(), "sent": false }))).into_response()
}

fn unavailable(e: impl std::fmt::Display) -> Response {
    err_resp(StatusCode::SERVICE_UNAVAILABLE, e.to_string())
}

/// `unavailable` once the call has gone out.
fn unavailable_after_send(e: impl std::fmt::Display) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": e.to_string(), "sent": true })),
    )
        .into_response()
}

/// Request text as a message shows it.
fn cut(text: &str) -> String {
    match text.char_indices().nth(40) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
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
        b.over(&StrategistHardBudget::default()).validate()?;
    }
    Ok(())
}

fn read_session_privacy(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT privacy_class FROM strategist_step_sessions WHERE session_id = ?1",
        params![session_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
}

/// The privacy classes of a step as they are now.
#[derive(Debug, Clone, Copy)]
struct Classes {
    /// From the request, the chat of this id and the strategist session. This
    /// one is kept with the session.
    own: &'static str,
    /// `own`, or Local Only while the gateway-wide lock is on. The lock is not
    /// kept: turning it off again frees the session.
    in_force: &'static str,
}

fn classes_now(state: &AppState, session_id: &str, requested: &str) -> anyhow::Result<Classes> {
    let mut own = crate::privacy::normalize(requested);
    if let Some(chat) = state.db.get_session(session_id)? {
        own = crate::privacy::stricter(own, &chat.privacy_class);
    }
    if let Some(kept) = state
        .db
        .with_conn(|conn| Ok(read_session_privacy(conn, session_id)?))?
    {
        own = crate::privacy::stricter(own, &kept);
    }
    let in_force = if crate::privacy::local_only_locked(&state.db) {
        crate::privacy::LOCAL_ONLY
    } else {
        own
    };
    Ok(Classes { own, in_force })
}

/// The same for the level in force. The session's own level says why where it
/// would refuse by itself; else Airplane Mode is named when it is why.
fn refusal_now(db: &crate::db::Database, classes: &Classes, provider: &str, endpoint: Option<&str>) -> Option<String> {
    let why = privacy_refusal(classes.in_force, provider, endpoint)?;
    let own = privacy_refusal(classes.own, provider, endpoint);
    // An address nothing is ever sent to is refused with words about itself.
    let provider = match why {
        Held::Level(provider) => provider,
        Held::Address(why) => return Some(why),
    };
    let cause = crate::privacy::cause(db, crate::privacy::Of::Work, classes.own, own.is_some());
    Some(crate::privacy::sentence(cause, &format!("'{provider}' was not used"), "use it"))
}

/// Why a level does not let a step go.
enum Held {
    /// The level or a switch does not allow this provider.
    Level(String),
    Address(String),
}

/// Whether `class` may send to `provider` at `endpoint`; `None`: it may.
fn privacy_refusal(class: &str, provider: &str, endpoint: Option<&str>) -> Option<Held> {
    let local_only = class == crate::privacy::LOCAL_ONLY;
    if local_only && is_third_party_api(provider) {
        return Some(Held::Level(provider.to_string()));
    }
    if let Some(ep) = endpoint {
        if let Err(e) = validate_endpoint(provider, ep, false) {
            return Some(Held::Address(e.to_string()));
        }
        if local_only && validate_endpoint(provider, ep, true).is_err() {
            return Some(Held::Level(provider.to_string()));
        }
    }
    if class != crate::privacy::API_OK && destination(provider, endpoint).is_paid() {
        return Some(Held::Level(provider.to_string()));
    }
    None
}

/// Loads or creates the locked budget and privacy class for `session_id` inside
/// the caller's transaction. Later requests may only tighten them; raising a
/// budget field is refused. Returns the budget and why the session halted.
fn lock_or_check_session(
    conn: &Connection,
    session_id: &str,
    requested: Option<&BudgetRequest>,
    own_class: &str,
) -> Result<(StrategistHardBudget, Option<String>), (StatusCode, String)> {
    fn db(e: rusqlite::Error) -> (StatusCode, String) {
        (StatusCode::SERVICE_UNAVAILABLE, e.to_string())
    }
    let existing = conn
        .query_row(
            "SELECT max_trials, max_total_tokens, max_total_cost_usd, stagnation_limit, privacy_class, halted
             FROM strategist_step_sessions WHERE session_id = ?1",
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
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    let now = Utc::now().to_rfc3339();
    let base = match &existing {
        None => StrategistHardBudget::default(),
        Some((locked, ..)) => {
            locked.validate().map_err(|_| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Stored session budget is corrupted.".to_string(),
                )
            })?;
            locked.clone()
        }
    };
    let budget = requested.map_or_else(|| base.clone(), |r| r.over(&base));
    budget.validate().map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    match existing {
        None => {
            conn.execute(
                "INSERT INTO strategist_step_sessions
                    (session_id, max_trials, max_total_tokens, max_total_cost_usd, stagnation_limit, privacy_class, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    session_id,
                    budget.max_trials as i64,
                    budget.max_total_tokens as i64,
                    budget.max_total_cost_usd,
                    budget.stagnation_limit as i64,
                    own_class,
                    now,
                ],
            )
            .map_err(db)?;
            Ok((budget, None))
        }
        Some((locked, kept_class, halted)) => {
            if budget.exceeds(&locked) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Cannot raise a locked session budget; only tightening is allowed.".into(),
                ));
            }
            conn.execute(
                "UPDATE strategist_step_sessions
                 SET max_trials = ?1, max_total_tokens = ?2, max_total_cost_usd = ?3,
                     stagnation_limit = ?4, privacy_class = ?5, updated_at = ?6
                 WHERE session_id = ?7",
                params![
                    budget.max_trials as i64,
                    budget.max_total_tokens as i64,
                    budget.max_total_cost_usd,
                    budget.stagnation_limit as i64,
                    crate::privacy::stricter(&kept_class, own_class),
                    now,
                    session_id,
                ],
            )
            .map_err(db)?;
            Ok((budget, halted))
        }
    }
}

/// Drop the longest unused sessions above `MAX_SESSIONS`. One with a running
/// step, and `current`, are kept.
fn prune_sessions(conn: &Connection, current: &str) -> rusqlite::Result<()> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM strategist_step_sessions", [], |r| r.get(0))?;
    if count <= MAX_SESSIONS {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM strategist_step_sessions WHERE session_id IN (
             SELECT s.session_id FROM strategist_step_sessions s
             WHERE s.session_id != ?1 AND NOT EXISTS (
                 SELECT 1 FROM strategist_step_trials t
                 WHERE t.session_id = s.session_id AND t.status = 'in_flight')
             ORDER BY s.updated_at, s.rowid LIMIT ?2)",
        params![current, count - MAX_SESSIONS],
    )?;
    conn.execute(
        "DELETE FROM strategist_step_trials
         WHERE session_id NOT IN (SELECT session_id FROM strategist_step_sessions)",
        [],
    )?;
    Ok(())
}

/// What the spend ledger counts for a row: a settled call's cost, else what is
/// reserved for it (never less than a cost that was recorded).
const COUNTED_SQL: &str = "CASE WHEN l.status = 'settled' THEN COALESCE(l.actual_usd, l.reserved_usd) ELSE MAX(l.reserved_usd, COALESCE(l.actual_usd, 0.0)) END";

/// The session's money, from the spend ledger.
fn session_spent(conn: &Connection, session_id: &str) -> anyhow::Result<f64> {
    let spent: f64 = conn.query_row(
        &format!(
            "SELECT COALESCE(SUM({COUNTED_SQL}), 0.0) FROM strategist_step_trials t
             JOIN spend_ledger l ON l.run_id = t.ledger_run_id WHERE t.session_id = ?1"
        ),
        params![session_id],
        |r| r.get(0),
    )?;
    anyhow::ensure!(spent.is_finite() && spent >= 0.0, "The spending ledger holds an unusable amount.");
    Ok(spent)
}

#[derive(Debug, Default)]
struct Used {
    trials: usize,
    /// Measured where known, else what was reserved.
    tokens: usize,
    unmeasured: usize,
    /// The id of the step whose row says it is running.
    running: Option<String>,
    cost_usd: f64,
    /// Scores of the steps that were answered, oldest first.
    scores: Vec<Option<f64>>,
}

impl Used {
    fn tokens_source(&self) -> &'static str {
        if self.unmeasured == 0 {
            "measured"
        } else {
            "includes_reserved"
        }
    }
}

fn session_used(conn: &Connection, session_id: &str) -> anyhow::Result<Used> {
    let mut used = Used::default();
    let mut stmt = conn.prepare(
        "SELECT status, tokens_used, tokens_reserved, score, trial_id FROM strategist_step_trials
         WHERE session_id = ?1 ORDER BY rowid",
    )?;
    let rows = stmt.query_map(params![session_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<f64>>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    for row in rows {
        let (status, measured, reserved, score, trial_id) = row?;
        let tokens = measured.unwrap_or(reserved);
        anyhow::ensure!(tokens >= 0, "A stored token count is unusable.");
        used.trials += 1;
        used.tokens = used.tokens.saturating_add(tokens as usize);
        if measured.is_none() {
            used.unmeasured += 1;
        }
        match status.as_str() {
            "in_flight" => used.running = Some(trial_id),
            "done" => used.scores.push(score),
            _ => {}
        }
    }
    used.cost_usd = session_spent(conn, session_id)?;
    Ok(used)
}

/// Newest first. `only` narrows to one session, `one` to one step.
fn load_ledger(
    conn: &Connection,
    only: Option<&str>,
    one: Option<&str>,
) -> rusqlite::Result<Vec<TrialEntry>> {
    let sql = format!(
        "SELECT t.trial_id, t.session_id, t.strategist_model, t.provider, t.status, t.score,
                t.score_source, t.tokens_used, t.tokens_reserved, t.wall_ms, t.decision,
                t.reason, t.created_at, {COUNTED_SQL}, l.status, t.answer
         FROM strategist_step_trials t LEFT JOIN spend_ledger l ON l.run_id = t.ledger_run_id
         WHERE (?1 IS NULL OR t.session_id = ?1) AND (?2 IS NULL OR t.trial_id = ?2)
         ORDER BY t.rowid DESC LIMIT ?3"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![only, one, MAX_LEDGER_LIMIT], |r| {
        let tokens_used = r.get::<_, Option<i64>>(7)?.map(|t| t.max(0) as usize);
        Ok(TrialEntry {
            trial_id: r.get(0)?,
            session_id: r.get(1)?,
            strategist_model: r.get(2)?,
            provider: r.get(3)?,
            status: r.get(4)?,
            score: r.get(5)?,
            score_source: r.get(6)?,
            tokens_used,
            tokens_source: if tokens_used.is_some() { "measured" } else { "not_measured" },
            tokens_reserved: r.get::<_, i64>(8)?.max(0) as usize,
            wall_ms: r.get::<_, Option<i64>>(9)?.map(|w| w.max(0) as u64),
            decision: r
                .get::<_, Option<String>>(10)?
                .and_then(|d| StrategistAction::from_db(&d)),
            reason: r.get(11)?,
            created_at: r.get(12)?,
            cost_usd: r.get(13)?,
            cost_confirmed: r.get::<_, Option<String>>(14)?.as_deref() == Some("settled"),
            answer: r.get(15)?,
        })
    })?;
    rows.collect()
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

/// A score and what it rests on, with the model's hint and plan.
type Scored = (Option<f64>, &'static str, Option<String>, Option<String>);

const UNPARSEABLE: Scored = (None, "unparseable_reply", None, None);

/// The reply's `answer`, if it is text. Never made up from anything else.
fn reply_answer(reply: &str) -> Option<String> {
    let val = crate::tools::json::parse_strict(strip_fence(reply)).ok()?;
    let answer = val.get("answer")?.as_str()?;
    (!answer.trim().is_empty()).then(|| answer.to_string())
}

/// Strictly parses a model-stated JSON reply:
/// `{"answer": "...", "score": <0.0..=1.0>, "action_hint": "...", "plan": "..."}`
/// Extra or duplicate keys, a reply that is not an object, or a missing or
/// out-of-range score give no score.
fn parse_model_reply(reply: &str) -> Scored {
    let Ok(val) = crate::tools::json::parse_strict(strip_fence(reply)) else {
        return UNPARSEABLE;
    };
    let Some(obj) = val.as_object() else {
        return UNPARSEABLE;
    };
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "answer" | "score" | "action_hint" | "plan"))
    {
        return UNPARSEABLE;
    }
    let Some(score) = obj
        .get("score")
        .and_then(|v| v.as_f64())
        .filter(|x| x.is_finite() && (0.0..=1.0).contains(x))
    else {
        return UNPARSEABLE;
    };
    let text = |key: &str| match obj.get(key) {
        None => Ok(None),
        Some(v) => v.as_str().map(|s| Some(s.to_string())).ok_or(()),
    };
    match (text("action_hint"), text("plan")) {
        (Ok(hint), Ok(plan)) => (Some(score), "model_stated", hint, plan),
        _ => UNPARSEABLE,
    }
}

/// What to suggest after an answered step. `used` counts this step.
#[allow(clippy::too_many_arguments)]
fn decide_next(
    eff: &StrategistHardBudget,
    prior_scores: &[Option<f64>],
    used_trials: usize,
    used_tokens: usize,
    used_cost_usd: f64,
    score: Option<f64>,
    score_source: &str,
    target_score: f64,
    has_tests: bool,
    restrict_egress: bool,
) -> (StrategistAction, String) {
    let can_converge = if has_tests {
        score_source == "sandbox_passed"
    } else {
        score_source == "model_stated"
    };
    // Steps since the score last rose. A step without a score is not progress.
    let mut best: Option<f64> = None;
    let mut non_improving = 0usize;
    for s in prior_scores.iter().copied().chain([score]) {
        match s {
            Some(s) if best.map_or(true, |b| s > b + SCORE_EPS) => {
                best = Some(s);
                non_improving = 0;
            }
            _ => non_improving += 1,
        }
    }

    if score_source == "sandbox_not_verified" {
        (
            StrategistAction::HaltNotVerified,
            "The code could not be run in a sandbox, so it was not checked. This session stops here.".into(),
        )
    } else if can_converge && score.is_some_and(|s| s >= target_score) {
        (
            StrategistAction::HaltConverged,
            format!(
                "Target score {:.2} reached (score {:.2}, {}).",
                target_score,
                score.unwrap_or_default(),
                if has_tests { "the tests passed" } else { "the model's own estimate" }
            ),
        )
    } else if used_cost_usd > 0.0 && used_cost_usd >= eff.max_total_cost_usd - EPS_USD {
        (
            StrategistAction::HaltBudgetExceeded,
            format!(
                "USD limit (${:.2}) reached (${:.6} used or reserved).",
                eff.max_total_cost_usd, used_cost_usd
            ),
        )
    } else if used_tokens >= eff.max_total_tokens {
        (
            StrategistAction::HaltBudgetExceeded,
            format!(
                "Token limit ({}) reached ({} used or reserved).",
                eff.max_total_tokens, used_tokens
            ),
        )
    } else if used_trials >= eff.max_trials {
        (
            StrategistAction::HaltBudgetExceeded,
            format!("Step limit ({}) reached.", eff.max_trials),
        )
    } else if non_improving >= eff.stagnation_limit {
        if restrict_egress {
            (
                StrategistAction::CompactAndRetry,
                "The score has stopped rising. Suggestion: shorten the context and try again with a local model (a paid model is blocked by the privacy setting).".into(),
            )
        } else {
            (
                StrategistAction::EscalateFrontier,
                format!(
                    "The score has not risen for {} steps. Suggestion: ask a stronger model to check once.",
                    non_improving
                ),
            )
        }
    } else {
        (
            StrategistAction::ContinueLocal,
            "Within the limits. Suggestion: take another step with the local model.".into(),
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

/// The provider's own token counts, or nothing.
fn measured_tokens(metrics: &crate::providers::GenerationMetrics) -> Option<usize> {
    metrics.usage_reported.then(|| {
        (metrics.input_tokens.max(0) as usize).saturating_add(metrics.output_tokens.max(0) as usize)
    })
}

fn validate_provider_model_endpoint(
    raw_provider: &str,
    raw_model_id: &str,
    raw_endpoint: Option<&str>,
) -> Result<(String, String, Option<String>), Response> {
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
                cut(&provider)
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
) -> Result<(String, String, Option<String>), Response> {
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
                Err(e) => Err(unavailable(e)),
            }
        }
        _ => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Send both provider and model_id, or neither.",
        )),
    }
}

/// Test seam: run something between the reservation and the last check before
/// sending, for one session id.
#[cfg(test)]
type Hook = Box<dyn FnOnce() + Send>;
#[cfg(test)]
static BEFORE_SEND: std::sync::Mutex<Vec<(String, Hook)>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
fn before_send(session_id: &str) {
    let hook = {
        let mut hooks = BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner());
        hooks
            .iter()
            .position(|(id, _)| id == session_id)
            .map(|i| hooks.remove(i).1)
    };
    if let Some(hook) = hook {
        hook();
    }
}

fn halt_refusal(used: &Used, reason: String) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({
            "entry": null,
            "decision": StrategistAction::HaltBudgetExceeded,
            "reason": reason,
            "error": reason,
            "model_called": false,
            "sent": false,
            "cumulative_trials": used.trials,
            "cumulative_tokens": used.tokens,
            "cumulative_cost_usd": used.cost_usd,
        })),
    )
        .into_response()
}

async fn step_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    body: Result<Json<StrategistStepRequest>, JsonRejection>,
) -> Response {
    let req = match body {
        Ok(Json(req)) => req,
        Err(e) => {
            return err_resp(
                e.status(),
                "The request is not a strategist step: send JSON with session_id, prompt and target_score, and no unknown fields.",
            )
        }
    };
    take_step(&state, &owner.label(), req).await
}

/// What an answered step also carries, for a run that repeats steps.
#[derive(Clone)]
struct Answered {
    trial_id: String,
    decision: StrategistAction,
    reason: String,
    answer: String,
    /// The text for the owner, if the reply held one.
    result: Option<String>,
    /// What the answer's check found, as the next question tells it.
    check: String,
}

/// One step with every gate. A request and a run both take steps here.
async fn take_step(state: &AppState, owner: &str, req: StrategistStepRequest) -> Response {
    if let Err(msg) = validate_request(&req) {
        return err_resp(StatusCode::BAD_REQUEST, msg);
    }
    let (provider, model_id, endpoint) = match resolve_model(&state, &req) {
        Ok(x) => x,
        Err(resp) => return resp,
    };

    let requested_class = req.privacy_class.as_deref().unwrap_or(crate::privacy::API_OK);
    let classes = match classes_now(&state, &req.session_id, requested_class) {
        Ok(c) => c,
        Err(e) => return unavailable(e),
    };
    let local_only = classes.in_force == crate::privacy::LOCAL_ONLY;
    let endpoint = match endpoint {
        None if local_only && !is_third_party_api(&provider) => {
            match crate::spend::slots::local_only_target_for(FEATURE, &provider, None) {
                Ok(ep) => Some(ep),
                Err(msg) => return err_resp(StatusCode::CONFLICT, msg),
            }
        }
        other => other,
    };
    if let Some(why) = refusal_now(&state.db, &classes, &provider, endpoint.as_deref()) {
        return err_resp(StatusCode::CONFLICT, why);
    }
    if destination(&provider, endpoint.as_deref()).is_paid()
        && !(req.allow_paid && crate::model_picker::allow_paid(&state))
    {
        return err_resp(
            StatusCode::CONFLICT,
            "This is a paid model. A step uses it only when the request sends allow_paid and paid models are allowed in Settings. Nothing was sent.",
        );
    }
    if let Err(reason) =
        crate::model_integrity::gate_chat_request(&state.db, &req.session_id, &[&model_id])
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": reason, "type": "model_integrity", "sent": false })),
        )
            .into_response();
    }

    let test_code = req.test_code.as_deref().filter(|t| !t.trim().is_empty());
    let mut messages = vec![ChatMessage {
        role: "user".to_string(),
        content: req.prompt.clone(),
    }];
    if test_code.is_none() {
        messages.insert(
            0,
            ChatMessage {
                role: "system".to_string(),
                content: "Reply with one JSON object and nothing else: {\"answer\": \"the full answer for the person who asked\", \"score\": <0.0..=1.0, how good you judge your answer>, \"action_hint\": \"...\", \"plan\": \"...\"}. No other keys.".to_string(),
            },
        );
    }
    let mut gen_req = GenerationRequest {
        provider: provider.clone(),
        model_id: model_id.clone(),
        endpoint,
        privacy_class: classes.in_force.to_string(),
        explanation_level: "Technical".to_string(),
        messages,
        temperature: 0.2,
        max_tokens: MAX_OUTPUT_TOKENS as u32,
        context_limit: 32_000,
    };
    let input_bound =
        crate::providers::input_token_bound(&gen_req, &ReplayHistory::default()).max(0) as usize;
    let limits = match crate::spend::RunLimits::from_env() {
        Ok(l) => l,
        Err(e) => return (e.status(), Json(e.to_json())).into_response(),
    };

    // One transaction: lock the session's limits, add up what it has used, and
    // insert this step as running. One step of a session runs at a time, so
    // what is read here cannot be used twice.
    let trial_id = Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();
    let started = state.db.with_conn(|conn| {
        let tx = crate::db::begin_step(conn)?;
        let (mut eff, halted) = match lock_or_check_session(
            &tx,
            &req.session_id,
            req.budget.as_ref(),
            classes.own,
        ) {
            Ok(x) => x,
            Err((status, msg)) => return Ok(Err(err_resp(status, msg))),
        };
        if let Some(why) = halted {
            return Ok(Err(err_resp(
                StatusCode::CONFLICT,
                format!("This session has stopped, so no more steps are taken: {why} Use a new session_id to start over."),
            )));
        }
        // The gateway's run limits count for the whole session.
        eff.max_trials = eff.max_trials.min(limits.max_steps as usize);
        eff.max_total_cost_usd = eff.max_total_cost_usd.min(limits.max_usd);
        let used = session_used(&tx, &req.session_id)?;
        let left = eff.max_total_tokens.saturating_sub(used.tokens);
        let spent_out = used.cost_usd > 0.0 && used.cost_usd >= eff.max_total_cost_usd - EPS_USD;
        let why = if spent_out {
            Some(format!(
                "USD limit (${:.2}) already reached (${:.6} used or reserved).",
                eff.max_total_cost_usd, used.cost_usd
            ))
        } else if used.trials >= eff.max_trials {
            Some(format!("Step limit ({}) already reached.", eff.max_trials))
        } else if left < input_bound.saturating_add(MIN_OUTPUT_TOKENS) {
            Some(format!(
                "Too few tokens left: {left} of {}, and this step needs up to {input_bound} for the question and at least {MIN_OUTPUT_TOKENS} for the answer.",
                eff.max_total_tokens
            ))
        } else {
            None
        };
        if let Some(why) = why {
            // A refused new session is kept too, so the bound applies here.
            prune_sessions(&tx, &req.session_id)?;
            tx.commit()?;
            return Ok(Err(halt_refusal(&used, why)));
        }
        if let Some(trial) = &used.running {
            return Ok(Err(err_resp(
                StatusCode::CONFLICT,
                if is_unclosed(trial) {
                    "Could not confirm how the last step ended. Restart TOOL, then try again."
                } else {
                    "A step of this session is still running. Wait for it, or stop it."
                },
            )));
        }
        let max_output = MAX_OUTPUT_TOKENS.min(left - input_bound);
        tx.execute(
            "INSERT INTO strategist_step_trials
                (trial_id, session_id, strategist_model, provider, status, score_source, tokens_reserved, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, 'in_flight', 'in_flight', ?5, 'running', ?6)",
            params![
                trial_id,
                req.session_id,
                model_id,
                provider,
                (input_bound + max_output) as i64,
                created_at
            ],
        )?;
        prune_sessions(&tx, &req.session_id)?;
        tx.commit()?;
        Ok(Ok((eff, used, max_output)))
    });
    let (eff, before, max_output) = match started {
        Ok(Ok(x)) => x,
        Ok(Err(resp)) => return resp,
        Err(e) => return unavailable(e),
    };
    let mut guard = StepGuard::new(state.db.clone(), trial_id.clone());
    gen_req.max_tokens = max_output as u32;

    let remaining_usd = (eff.max_total_cost_usd - before.cost_usd).max(0.0);
    let run = crate::spend::Run::start(owner, limits.lowered(Some(remaining_usd), Some(1)));
    let noted = state.db.with_conn(|conn| {
        conn.execute(
            "UPDATE strategist_step_trials SET ledger_run_id = ?1 WHERE trial_id = ?2",
            params![run.id(), trial_id],
        )?;
        Ok(())
    });
    if let Err(e) = noted {
        guard.discard();
        return unavailable(e);
    }
    match crate::spend::reserve(&state.db, &run, &gen_req) {
        Ok(permit) => guard.permit = Some(permit),
        Err(e) => {
            guard.discard();
            return (e.status(), Json(e.to_json())).into_response();
        }
    }

    #[cfg(test)]
    before_send(&req.session_id);

    // The chat's class, the strategist session and the gateway lock once more,
    // with nothing awaited between this and the call.
    match classes_now(&state, &req.session_id, requested_class) {
        Ok(now) if crate::privacy::stricter(classes.in_force, now.in_force) == classes.in_force => {}
        Ok(now) => {
            guard.discard();
            let why = match crate::privacy::held_by(&state.db) {
                Some(cause) => crate::privacy::sentence(cause, "the step was not run: the privacy setting became stricter while it was being prepared", "run it"),
                None => format!(
                    "The privacy setting became stricter ('{}') while the step was being prepared. Nothing was sent.",
                    now.in_force
                ),
            };
            return err_resp(StatusCode::CONFLICT, why);
        }
        Err(e) => {
            guard.discard();
            return unavailable(e);
        }
    }

    let (was_warm, cold) = state.warm_pool.ensure_warm(&provider, &model_id);
    let t0 = std::time::Instant::now();
    let Some(permit) = guard.permit.as_ref() else {
        guard.discard();
        return unavailable("The spending reservation is missing.");
    };
    // A step and a run have a Stop, so a local answer may take longer.
    let answer = crate::providers::net::with_stop(generate_completion(
        &gen_req,
        permit,
        &state.vault,
        was_warm,
        cold,
    ))
    .await;
    let wall_ms = t0.elapsed().as_millis() as u64;
    let mut resp = match answer {
        Ok(r) => r,
        Err(e) => {
            if let Some(d) = e.downcast_ref::<Declined>() {
                let _ = state.db.record_usage(&d.usage_record("strategist-step"));
                let reason = "The provider declined this request. Nothing was sent to another model.";
                if let Err(e) = guard.finish(
                    &req.session_id,
                    Ending {
                        status: "declined",
                        score: None,
                        score_source: "provider_declined",
                        tokens: measured_tokens(&d.metrics),
                        wall_ms,
                        decision: StrategistAction::HaltDeclined,
                        reason,
                    },
                ) {
                    return unavailable_after_send(e);
                }
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": d.message(), "declined": d.to_json(), "sent": true })),
                )
                    .into_response();
            }
            if !guard.was_sent() {
                guard.discard();
                if e.downcast_ref::<crate::providers::model_origin::Unreachable>().is_some() {
                    return err_resp(StatusCode::BAD_GATEWAY, "The strategist model endpoint was unreachable.");
                }
                // A gate's own plain sentence, with any key taken out.
                let key = state.vault.get_key(&provider).unwrap_or_default();
                let why: String = scrub_upstream_error(&e.to_string(), &key)
                    .chars()
                    .take(MAX_REFUSAL_CHARS)
                    .collect();
                return err_resp(StatusCode::CONFLICT, why);
            }
            if let Err(e) = guard.finish(
                &req.session_id,
                Ending {
                    status: "failed",
                    score: None,
                    score_source: "provider_error",
                    tokens: None,
                    wall_ms,
                    decision: StrategistAction::ProviderError,
                    reason: "The model call failed after it was sent. What was reserved for it stays counted.",
                },
            ) {
                return unavailable_after_send(e);
            }
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "The strategist model call failed.", "sent": true })),
            )
                .into_response();
        }
    };
    guard.sent = true;
    if let Some(permit) = guard.permit.take() {
        permit.settle(&mut resp.metrics);
    }
    let _ = state.db.record_usage(&usage_row(&resp));
    let tokens = measured_tokens(&resp.metrics);
    guard.tokens = tokens;

    let mut check = String::new();
    let (score, score_source, action_hint, plan) = match test_code {
        Some(test_code) => {
            let code = extract_code_block(&resp.text);
            let verification = code_verify::verify_python_code(&code, test_code).await;
            match verification.verdict {
                Verdict::Passed => (Some(1.0), "sandbox_passed", None, None),
                Verdict::Failed => {
                    check = format!("The tests failed: {}", verification.message);
                    (Some(0.0), "sandbox_failed", None, None)
                }
                Verdict::NotVerified => (None, "sandbox_not_verified", None, None),
            }
        }
        None => parse_model_reply(&resp.text),
    };
    if check.is_empty() {
        check = match score {
            Some(s) => format!("Score {s:.2} ({score_source})."),
            None => "The answer could not be scored.".to_string(),
        };
    }

    // This step's money is already in the ledger; its tokens are not in the
    // row yet.
    let spent = match state.db.with_conn(|conn| session_spent(conn, &req.session_id)) {
        Ok(s) => s,
        Err(e) => return unavailable_after_send(e),
    };
    let used_trials = before.trials + 1;
    let used_tokens = before
        .tokens
        .saturating_add(tokens.unwrap_or(input_bound + max_output));
    let (decision, reason) = decide_next(
        &eff,
        &before.scores,
        used_trials,
        used_tokens,
        spent,
        score,
        score_source,
        req.target_score,
        test_code.is_some(),
        classes.in_force != crate::privacy::API_OK,
    );
    // With tests, the reply is the code that was checked. Without them it is
    // the `answer` key; a reply without it has no answer.
    let owners = match test_code {
        Some(_) => Some(resp.text.clone()),
        None => reply_answer(&resp.text),
    };
    if let Some(owners) = owners {
        let owners: String = owners.chars().take(MAX_ANSWER_CHARS).collect();
        let saved = state.db.with_conn(|conn| {
            Ok(conn.execute(
                "UPDATE strategist_step_trials SET answer = ?1 WHERE trial_id = ?2",
                params![owners, trial_id],
            )?)
        });
        if let Err(e) = saved {
            tracing::error!(error = %e, "a strategist step's answer could not be saved");
        }
    }
    if let Err(e) = guard.finish(
        &req.session_id,
        Ending {
            status: "done",
            score,
            score_source,
            tokens,
            wall_ms,
            decision: decision.clone(),
            reason: &reason,
        },
    ) {
        return unavailable_after_send(e);
    }
    let entry = state.db.with_conn(|conn| {
        Ok(load_ledger(conn, None, Some(&trial_id))?.into_iter().next())
    });
    let entry = match entry {
        Ok(Some(entry)) => entry,
        Ok(None) => return unavailable_after_send("The step could not be read back."),
        Err(e) => return unavailable_after_send(e),
    };
    let answered = Answered {
        trial_id: entry.trial_id.clone(),
        decision: decision.clone(),
        reason: reason.clone(),
        answer: resp.text,
        result: entry.answer.clone(),
        check,
    };
    let mut response = (
        StatusCode::OK,
        Json(StrategistStepOutput {
            entry,
            halted: decision.halts(),
            decision,
            reason,
            model_called: true,
            cumulative_trials: used_trials,
            cumulative_tokens: used_tokens,
            cumulative_tokens_source: if tokens.is_some() {
                before.tokens_source()
            } else {
                "includes_reserved"
            },
            cumulative_cost_usd: spent,
            action_hint,
            plan,
        }),
    )
        .into_response();
    response.extensions_mut().insert(answered);
    response
}

async fn ledger_handler(
    OwnerOnly(_owner): OwnerOnly,
    State(state): State<AppState>,
    query: Result<Query<LedgerQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = query else {
        return err_resp(StatusCode::BAD_REQUEST, "Only session_id can be given here.");
    };
    if let Some(sid) = q.session_id.as_deref() {
        if let Err(msg) = validate_session_id(sid) {
            return err_resp(StatusCode::BAD_REQUEST, msg);
        }
    }
    match state
        .db
        .with_conn(|conn| Ok(load_ledger(conn, q.session_id.as_deref(), None)?))
    {
        Ok(mut entries) => {
            // Answers are long: they come only when one session is asked for.
            if q.session_id.is_none() {
                entries.iter_mut().for_each(|e| e.answer = None);
            }
            (StatusCode::OK, Json(json!({ "entries": entries }))).into_response()
        }
        Err(e) => unavailable(e),
    }
}
