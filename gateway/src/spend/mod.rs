//! Spend gate (#71): caps that fail closed.
//!
//! Every model call needs a [`Permit`] (a required argument of
//! `providers::generate_*`, so a caller that skips the gate does not
//! compile). [`reserve`] checks the step cap, the run's dollar cap and the
//! provider's dollar cap and records a reservation in one transaction, so
//! parallel calls cannot all pass the same check. The spent total that the
//! caps compare against includes open and unconfirmed reservations.
//! [`Permit::settle`] replaces the reservation by the call's cost; a call
//! that fails or is cancelled leaves its reservation as unconfirmed spend
//! (the provider may have billed it).
//!
//! Paid means a third-party API, including a remote `openai_compat`
//! endpoint. Paid calls are refused when the cap setting is invalid, the cap
//! is 0, the price is missing or expired, an estimate is not a finite
//! number, or the database cannot be read.

pub mod account_notes;
pub mod month_cap;
#[cfg(test)]
mod month_cap_tests;
pub mod prices;
pub mod routes;
pub mod slots;
#[cfg(test)]
mod tests;

use crate::db::Database;
use crate::providers::tool_calls::ToolContext;
use crate::providers::tool_wire_openai::{add_tool_fields, local_openai_tool_messages, openai_tool_messages};
use crate::providers::{GenerationMetrics, GenerationRequest};
use axum::http::StatusCode;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// Per paid provider, when `HARNESS_BUDGET_CAP_<PROVIDER>` is not set.
pub const DEFAULT_PROVIDER_CAP_USD: f64 = 5.0;
/// Per run (one chat reply, one cascade, one team run, one benchmark).
pub const DEFAULT_RUN_CAP_USD: f64 = 0.50;
/// Model calls per run.
pub const DEFAULT_RUN_MAX_STEPS: u32 = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum SpendError {
    InvalidCap { var: String, value: String },
    PaidDisabled { provider: String, var: String },
    /// `no_row`: a name that answered and still has no price row of its own.
    ProviderCap { provider: String, spent: f64, cap: f64, estimate: f64, no_row: Option<String> },
    RunCap { spent: f64, cap: f64, estimate: f64, no_row: Option<String> },
    StepCap { steps: i64, max: u32 },
    /// A bot's monthly limit (`month_cap`).
    MonthCap { name: String, limit: f64, used: f64, estimate: f64 },
    /// The bot's monthly limit could not be read, so it cannot be kept.
    MonthLimitUnreadable { name: String, detail: String },
    /// `local_label_host`: set when a local-engine label (ollama, …) points at
    /// a host that is not recognised as local, so it counted as paid. Holds
    /// the host only (never a path or credentials), or `None` if unparseable.
    /// `in_the_way`: a longer row that begins the name, and the shorter row it
    /// keeps from pricing it.
    NoPrice { provider: String, model: String, local_label_host: Option<Option<String>>, in_the_way: Option<(String, String)> },
    /// `pattern` and `match_kind` are those of the row that expired.
    PriceExpired { provider: String, model: String, expired_on: String, pattern: String, match_kind: String },
    /// The price rows could not be read, which is not the same as no row.
    PricesUnreadable(String),
    BadEstimate { detail: String },
    /// The tools of a call don't fit it, or its provider takes none.
    ToolsRefused(String),
    Db(String),
}

/// How to add a missing price row. Settings only lists the rows.
const ADD_A_PRICE: &str = "To add a price row for this exact name, send it to PUT /api/spend/prices with the name as model_pattern and match_kind \"exact\" (Settings only lists the rows). A row for several versions of a model has match_kind \"prefix\" and a model_pattern that ends in \"-\". Such a row does not cover the name without the \"-\", which needs its own row.";

/// A name from a row or a request as a message shows it: the first 100
/// characters, with "…" when there is more.
fn short(name: &str) -> String {
    match name.char_indices().nth(100) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_string(),
    }
}

/// Stored in a ledger row's `price_source` before the name that answered.
const ANSWERED_WITHOUT_ROW: &str = "no price row for the answering name: ";

/// The latest name that answered a call, of `provider` or of one run, and
/// still has no price row of its own. Empty: there is such an answer, but no
/// name was kept for it.
fn name_without_a_row(conn: &Connection, provider: Option<&str>, run_id: Option<&str>) -> Option<String> {
    let mut stmt = conn
        .prepare(
            "SELECT provider, price_source FROM spend_ledger WHERE (?1 IS NULL OR provider = ?1) AND (?2 IS NULL OR run_id = ?2) AND paid = 1 AND status = 'unconfirmed' AND actual_usd IS NOT NULL ORDER BY rowid DESC LIMIT 50",
        )
        .ok()?;
    let rows = stmt
        .query_map(params![provider, run_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))
        .ok()?;
    let mut unnamed = None;
    for (provider, source) in rows.flatten() {
        let Some((_, rest)) = source.as_deref().and_then(|s| s.split_once(ANSWERED_WITHOUT_ROW)) else { continue };
        // What may follow the name; a kept name has no ';'.
        let name = rest.split(';').next().unwrap_or_default();
        if name.is_empty() {
            unnamed = Some(String::new());
            continue;
        }
        let own = matches!(prices::lookup(conn, &provider, name, Utc::now()), Ok(Ok(row)) if names_model(name, &row.model_pattern));
        if !own {
            return Some(name.to_string());
        }
    }
    unnamed
}

/// What fills a limit faster than expected, and what to do about it.
fn way_out(no_row: &Option<String>) -> String {
    match no_row {
        Some(name) if name.is_empty() => " Some answers came from a model with no price row of its own, so what was reserved for them stays counted. To price later calls, add a price row for the model name your provider reports: PUT /api/spend/prices with match_kind \"exact\".".into(),
        Some(name) => format!(
            " Some answers came from '{0}', which has no price row of its own, so what was reserved for them stays counted. To price later calls, add a row for that name: PUT /api/spend/prices with model_pattern '{0}' and match_kind \"exact\".",
            short(name)
        ),
        None => String::new(),
    }
}

/// A sentence naming the row that stops a shorter one from pricing a name.
fn row_in_the_way(rows: &Option<(String, String)>) -> String {
    match rows {
        Some((longer, shorter)) => format!(
            " The name begins with the price row '{}', so the shorter row '{}' does not price it.",
            short(longer),
            short(shorter)
        ),
        None => String::new(),
    }
}

impl std::fmt::Display for SpendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpendError::InvalidCap { var, value } => write!(
                f,
                "Paid calls are off: {} is set to '{}', which is not a dollar amount of 0 or more. Fix or remove it.",
                var, value
            ),
            SpendError::PaidDisabled { provider, var } => write!(
                f,
                "Paid calls to {} are off ({} is 0). Use a local model or raise the cap.",
                provider, var
            ),
            SpendError::ProviderCap { provider, spent, cap, estimate, no_row } => write!(
                f,
                "Spending cap for {} reached: ${:.4} used or reserved of ${:.2}; this call could cost up to ${:.4}. Use a local model or raise the cap.{}",
                provider, spent, cap, estimate, way_out(no_row)
            ),
            SpendError::RunCap { spent, cap, estimate, no_row } => write!(
                f,
                "This run's spending cap is reached: ${:.4} used or reserved of ${:.2}; the next call could cost up to ${:.4}.{}",
                spent, cap, estimate, way_out(no_row)
            ),
            SpendError::StepCap { steps, max } => {
                write!(f, "This run already made {} of its {} model calls. Start a new run.", steps, max)
            }
            SpendError::MonthCap { name, limit, used, estimate } => {
                f.write_str(&month_cap::refusal(&short(name), *limit, *used, *estimate))
            }
            SpendError::MonthLimitUnreadable { name, detail } => write!(
                f,
                "The monthly limit of {} could not be read ({}), so the call was not sent. Set it again in Team Channels.",
                short(name), detail
            ),
            SpendError::NoPrice { provider, model, local_label_host: Some(host), in_the_way } => write!(
                f,
                "'{}' is a local engine, but its address {} is not recognised as this computer or your local network, so it counts as a paid service. No price is on file for {} / {}, so nothing was sent. Plain names like 'ollama', 'host.docker.internal' or Tailscale names are not recognised; use localhost, a .local name, or the machine's IP address on your network.{} {}",
                short(provider),
                host.as_deref().map(|h| format!("'{}'", short(h))).unwrap_or_else(|| "(not shown)".into()),
                short(provider),
                short(model),
                row_in_the_way(in_the_way),
                ADD_A_PRICE
            ),
            SpendError::NoPrice { provider, model, local_label_host: None, in_the_way } => write!(
                f,
                "No price is on file for {} / {}, so the cost cannot be capped and nothing was sent.{} {} Or use a local model.",
                short(provider), short(model), row_in_the_way(in_the_way), ADD_A_PRICE
            ),
            SpendError::PriceExpired { provider, model, expired_on, pattern, match_kind } => write!(
                f,
                "The price on file for {} / {} expired on {}, so nothing was sent. Check the provider's price page, then send the row again to PUT /api/spend/prices with model_pattern '{}', match_kind \"{}\" and a new expires_on (Settings only lists the rows).",
                short(provider), short(model), expired_on, short(pattern), match_kind
            ),
            SpendError::PricesUnreadable(e) => write!(f, "The prices couldn't be read ({}), so the call was not sent.", e),
            SpendError::BadEstimate { detail } => write!(f, "The cost could not be estimated ({}), so the call was not sent.", detail),
            SpendError::Db(e) => write!(f, "The spending ledger could not be read ({}), so the call was not sent.", e),
            SpendError::ToolsRefused(why) => f.write_str(why),
        }
    }
}

impl SpendError {
    pub fn code(&self) -> &'static str {
        match self {
            SpendError::InvalidCap { .. } => "invalid_cap_setting",
            SpendError::PaidDisabled { .. } => "paid_disabled",
            SpendError::ProviderCap { .. } => "provider_cap",
            SpendError::RunCap { .. } => "run_cap",
            SpendError::StepCap { .. } => "step_cap",
            SpendError::MonthCap { .. } => "month_cap",
            SpendError::MonthLimitUnreadable { .. } => "month_limit_unreadable",
            SpendError::NoPrice { .. } => "no_price",
            SpendError::PriceExpired { .. } => "price_expired",
            SpendError::PricesUnreadable(_) => "prices_unreadable",
            SpendError::BadEstimate { .. } => "bad_estimate",
            SpendError::Db(_) => "ledger_unavailable",
            SpendError::ToolsRefused(_) => "tools_refused",
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            SpendError::Db(_) | SpendError::PricesUnreadable(_) | SpendError::MonthLimitUnreadable { .. } => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            SpendError::ToolsRefused(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::PAYMENT_REQUIRED,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "error": self.to_string(), "spend_refused": self.code(), "sent": false })
    }
}

/// Paid = the request's data goes to a host on the internet. Decided by the
/// destination host (`providers::destination`), never the provider label:
/// an `ollama` label pointing at a public host is paid (and refused unless
/// a price row exists); `openai_compat` on loopback, LAN, mesh or an mDNS
/// name is free. No endpoint for `openai_compat`, or one that does not
/// parse cleanly, is paid (fail closed).
pub fn is_paid(provider: &str, endpoint: Option<&str>) -> bool {
    crate::providers::destination(provider, endpoint).is_paid()
}

pub fn cap_env_var(provider: &str) -> String {
    format!("HARNESS_BUDGET_CAP_{}", provider.to_ascii_uppercase())
}

/// A dollar setting: unset uses `default`; otherwise it must be a finite
/// number of 0 or more. Anything else (text, negative, NaN, inf, empty) is
/// an error, never "uncapped".
pub fn parse_usd(raw: Option<&str>, default: f64) -> Result<f64, String> {
    let Some(raw) = raw else { return Ok(default) };
    match raw.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(v),
        _ => Err(raw.to_string()),
    }
}

/// The provider cap from `HARNESS_BUDGET_CAP_<PROVIDER>`, default $5.
pub fn provider_cap(provider: &str) -> Result<f64, SpendError> {
    let var = cap_env_var(provider);
    let raw = match std::env::var_os(&var) {
        None => None,
        Some(os) => Some(os.into_string().map_err(|_| SpendError::InvalidCap {
            var: var.clone(),
            value: "(not text)".into(),
        })?),
    };
    parse_usd(raw.as_deref(), DEFAULT_PROVIDER_CAP_USD).map_err(|value| SpendError::InvalidCap { var, value })
}

/// Server-side limits of one run. Built only by the gateway; requests can
/// lower them (`lowered`), never raise them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RunLimits {
    pub max_usd: f64,
    pub max_steps: u32,
}

impl RunLimits {
    /// `HARNESS_RUN_CAP_USD` (default $0.50) and `HARNESS_RUN_MAX_STEPS`
    /// (default 8), set by the owner on the gateway. Invalid values refuse.
    pub fn from_env() -> Result<Self, SpendError> {
        let usd_raw = std::env::var("HARNESS_RUN_CAP_USD").ok();
        let max_usd = parse_usd(usd_raw.as_deref(), DEFAULT_RUN_CAP_USD)
            .map_err(|value| SpendError::InvalidCap { var: "HARNESS_RUN_CAP_USD".into(), value })?;
        let max_steps = match std::env::var("HARNESS_RUN_MAX_STEPS").ok() {
            None => DEFAULT_RUN_MAX_STEPS,
            Some(s) => s.trim().parse::<u32>().map_err(|_| SpendError::InvalidCap {
                var: "HARNESS_RUN_MAX_STEPS".into(),
                value: s.clone(),
            })?,
        };
        Ok(RunLimits { max_usd, max_steps })
    }

    /// Apply a request's own limits: each may only make the run stricter.
    /// Values that are not finite or are negative are ignored.
    pub fn lowered(self, usd: Option<f64>, steps: Option<u32>) -> Self {
        let max_usd = match usd {
            Some(v) if v.is_finite() && v >= 0.0 => v.min(self.max_usd),
            _ => self.max_usd,
        };
        let max_steps = match steps {
            Some(s) => s.min(self.max_steps),
            None => self.max_steps,
        };
        RunLimits { max_usd, max_steps }
    }
}

/// One run. The id is made here and the principal comes from the server's
/// auth (`Principal::label`), never from a request body.
#[derive(Debug, Clone)]
pub struct Run {
    id: String,
    principal: String,
    limits: RunLimits,
    /// Set for a bot's turn.
    month: Option<month_cap::MonthCap>,
}

impl Run {
    pub fn start(principal: &str, limits: RunLimits) -> Run {
        Run { id: format!("run_{}", uuid::Uuid::new_v4().simple()), principal: principal.to_string(), limits, month: None }
    }

    /// Also hold the run's paid calls to a bot's monthly limit.
    pub fn with_month_cap(mut self, month: month_cap::MonthCap) -> Run {
        self.month = Some(month);
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn limits(&self) -> RunLimits {
        self.limits
    }
}

/// What one call may cost at most.
#[derive(Debug, Clone)]
pub struct Ask<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub endpoint: Option<&'a str>,
    pub est_input_tokens: i64,
    pub max_output_tokens: u32,
}

impl<'a> Ask<'a> {
    /// Prompt bound from the body that will actually be sent (after egress
    /// redaction), at one token per 2 bytes — an upper bound for English
    /// and CJK alike (see `providers::input_token_bound`).
    pub fn for_request(req: &'a GenerationRequest) -> Self {
        Self::for_request_with_history(req, &crate::providers::replay::ReplayHistory::default())
    }

    /// Same, including reasoning blocks that `history` will replay.
    pub fn for_request_with_history(req: &'a GenerationRequest, history: &crate::providers::replay::ReplayHistory) -> Self {
        Ask {
            provider: &req.provider,
            model: &req.model_id,
            endpoint: req.endpoint.as_deref(),
            est_input_tokens: crate::providers::input_token_bound(req, history),
            max_output_tokens: crate::providers::effective_max_tokens(req),
        }
    }

    /// Same as `for_request`, with what `tools` adds to the body, measured on
    /// what the functions that write it produce, after the same egress walk.
    // For `/v1/chat/completions`, which follows.
    #[allow(dead_code)]
    pub fn for_request_with_tools(req: &'a GenerationRequest, tools: &ToolContext) -> Self {
        let mut ask = Self::for_request(req);
        ask.est_input_tokens = ask.est_input_tokens.saturating_add(tool_token_bound(req, tools));
        ask
    }
}

/// Tokens for the tool part of the body, at one per 2 bytes and rounded up.
pub(crate) fn tool_token_bound(req: &GenerationRequest, tools: &ToolContext) -> i64 {
    // A context that is refused here is refused before sending too.
    let tools = tools.redacted().unwrap_or_else(|_| tools.clone());
    let local = crate::providers::is_local_engine(&req.provider);
    let size = |context: &ToolContext| {
        let messages = if local {
            local_openai_tool_messages(req, context)
        } else {
            openai_tool_messages(req, context)
        };
        // Tool data that has no place is refused before sending; until then it
        // counts as too much to pay for.
        let Ok(messages) = messages else { return i64::MAX / 4 };
        let mut body = serde_json::json!({ "model": req.model_id, "messages": messages });
        add_tool_fields(&mut body, context);
        serde_json::to_vec(&body).map(|v| v.len() as i64).unwrap_or(i64::MAX / 4)
    };
    (size(&tools) - size(&ToolContext::default()) + 1).max(0) / 2
}

/// Step check: a run that already made `max` calls makes no more.
pub(crate) fn check_steps(steps_so_far: i64, max: u32) -> Result<(), SpendError> {
    if steps_so_far >= max as i64 {
        return Err(SpendError::StepCap { steps: steps_so_far, max });
    }
    Ok(())
}

/// Dollar check. `spent` is the ledger read; a read error refuses.
pub(crate) fn check_budget(spent: anyhow::Result<f64>, cap: f64, estimate: f64) -> Result<(), BudgetMiss> {
    let spent = spent.map_err(|e| BudgetMiss::Db(e.to_string()))?;
    if !spent.is_finite() || !cap.is_finite() || !estimate.is_finite() || estimate < 0.0 {
        return Err(BudgetMiss::Bad(format!("spent {}, cap {}, estimate {}", spent, cap, estimate)));
    }
    if cap - spent >= estimate {
        Ok(())
    } else {
        Err(BudgetMiss::Over { spent })
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum BudgetMiss {
    Db(String),
    Bad(String),
    Over { spent: f64 },
}

const SUM_SQL: &str = "COALESCE(SUM(CASE WHEN status = 'settled' THEN COALESCE(actual_usd, reserved_usd) ELSE reserved_usd END), 0.0)";

/// Spent plus reserved (open and unconfirmed) for one paid provider.
pub(crate) fn provider_spent_conn(conn: &Connection, provider: &str) -> anyhow::Result<f64> {
    Ok(conn.query_row(
        &format!("SELECT {} FROM spend_ledger WHERE provider = ?1 AND paid = 1", SUM_SQL),
        params![provider],
        |r| r.get(0),
    )?)
}

fn run_spent_conn(conn: &Connection, run_id: &str) -> anyhow::Result<f64> {
    Ok(conn.query_row(&format!("SELECT {} FROM spend_ledger WHERE run_id = ?1", SUM_SQL), params![run_id], |r| r.get(0))?)
}

pub fn provider_spent(db: &Database, provider: &str) -> anyhow::Result<f64> {
    db.with_conn(|c| provider_spent_conn(c, provider))
}

/// Upper bound of one call's cost: every prompt token at the higher of the
/// input and cache-write prices (a prompt can be written to the cache, and
/// cache reads are never assumed), plus the whole output limit.
pub fn estimate_usd(price: &prices::PriceRow, est_input_tokens: i64, max_output_tokens: u32) -> f64 {
    let prompt_price = price.input_per_m.max(price.cache_write_per_m.unwrap_or(price.input_per_m));
    (est_input_tokens.max(0) as f64 * prompt_price + max_output_tokens as f64 * price.output_per_m) / 1_000_000.0
}

/// Reserve for `req` within `run`. Reads the provider cap from the
/// environment.
pub fn reserve(db: &Database, run: &Run, req: &GenerationRequest) -> Result<Permit, SpendError> {
    reserve_ask(db, run, &Ask::for_request(req), provider_cap)
}

/// `reserve` for a call that will replay stored reasoning (`history`).
pub fn reserve_with_history(
    db: &Database,
    run: &Run,
    req: &GenerationRequest,
    history: &crate::providers::replay::ReplayHistory,
) -> Result<Permit, SpendError> {
    reserve_ask(db, run, &Ask::for_request_with_history(req, history), provider_cap)
}

/// `reserve` for a call that sends tools, calls or results with `req`.
// For `/v1/chat/completions`, which follows.
#[allow(dead_code)]
pub fn reserve_with_tools(
    db: &Database,
    run: &Run,
    req: &GenerationRequest,
    tools: &ToolContext,
) -> Result<Permit, SpendError> {
    // Refused before anything is reserved.
    tools.check(req).map_err(SpendError::ToolsRefused)?;
    reserve_ask(db, run, &Ask::for_request_with_tools(req, tools), provider_cap)
}

/// `reserve` with the cap source passed in (tests use a fixed cap).
pub(crate) fn reserve_ask(
    db: &Database,
    run: &Run,
    ask: &Ask<'_>,
    cap_of: impl Fn(&str) -> Result<f64, SpendError>,
) -> Result<Permit, SpendError> {
    let paid = is_paid(ask.provider, ask.endpoint);
    let cap = if paid {
        let cap = cap_of(ask.provider)?;
        if cap <= 0.0 {
            return Err(SpendError::PaidDisabled { provider: ask.provider.into(), var: cap_env_var(ask.provider) });
        }
        Some(cap)
    } else {
        None
    };
    let id = format!("spend_{}", uuid::Uuid::new_v4().simple());
    let now = Utc::now();
    let outcome = db.with_conn(|conn| -> anyhow::Result<Result<(f64, Option<prices::PriceRow>), SpendError>> {
        // The connection mutex serialises every reservation in this
        // process; the IMMEDIATE transaction also holds the write lock
        // against other processes between the check and the insert.
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> anyhow::Result<Result<(f64, Option<prices::PriceRow>), SpendError>> {
            let steps: i64 =
                conn.query_row("SELECT COUNT(*) FROM spend_ledger WHERE run_id = ?1", params![run.id], |r| r.get(0))?;
            if let Err(e) = check_steps(steps, run.limits.max_steps) {
                return Ok(Err(e));
            }
            let (estimate, price) = match cap {
                None => (0.0, None),
                Some(cap) => {
                    let found = match prices::lookup(conn, ask.provider, ask.model, now) {
                        Ok(found) => found,
                        Err(e) => return Ok(Err(SpendError::PricesUnreadable(e.to_string()))),
                    };
                    let price = match found {
                        Ok(p) => p,
                        Err(SpendError::NoPrice { provider, model, in_the_way, .. }) if crate::providers::is_local_engine(ask.provider) => {
                            // Host only: never the path or credentials.
                            let host = ask
                                .endpoint
                                .and_then(|e| crate::providers::parse_endpoint(e).ok())
                                .and_then(|u| u.host_str().map(str::to_string));
                            return Ok(Err(SpendError::NoPrice { provider, model, local_label_host: Some(host), in_the_way }));
                        }
                        Err(e) => return Ok(Err(e)),
                    };
                    let estimate = estimate_usd(&price, ask.est_input_tokens, ask.max_output_tokens);
                    match check_budget(provider_spent_conn(conn, ask.provider), cap, estimate) {
                        Ok(()) => {}
                        Err(BudgetMiss::Over { spent }) => {
                            let no_row = name_without_a_row(conn, Some(ask.provider), None);
                            return Ok(Err(SpendError::ProviderCap { provider: ask.provider.into(), spent, cap, estimate, no_row }))
                        }
                        Err(BudgetMiss::Db(e)) => return Ok(Err(SpendError::Db(e))),
                        Err(BudgetMiss::Bad(d)) => return Ok(Err(SpendError::BadEstimate { detail: d })),
                    }
                    match check_budget(run_spent_conn(conn, &run.id), run.limits.max_usd, estimate) {
                        Ok(()) => {}
                        Err(BudgetMiss::Over { spent }) => {
                            let no_row = name_without_a_row(conn, None, Some(&run.id));
                            return Ok(Err(SpendError::RunCap { spent, cap: run.limits.max_usd, estimate, no_row }))
                        }
                        Err(BudgetMiss::Db(e)) => return Ok(Err(SpendError::Db(e))),
                        Err(BudgetMiss::Bad(d)) => return Ok(Err(SpendError::BadEstimate { detail: d })),
                    }
                    if let Some(month) = &run.month {
                        if let Err(e) = month.check(conn, &run.principal, now, estimate) {
                            return Ok(Err(e));
                        }
                    }
                    (estimate, Some(price))
                }
            };
            conn.execute(
                "INSERT INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, price_source, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, 'reserved', ?8, ?9)",
                params![
                    id,
                    run.id,
                    run.principal,
                    ask.provider,
                    ask.model,
                    paid as i64,
                    estimate,
                    price.as_ref().map(|p| p.source.clone()),
                    now.to_rfc3339()
                ],
            )?;
            Ok(Ok((estimate, price)))
        })();
        match &res {
            Ok(Ok(_)) => conn.execute_batch("COMMIT")?,
            _ => {
                let _ = conn.execute_batch("ROLLBACK");
            }
        }
        res
    });
    let (reserved_usd, price) = match outcome {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return Err(e),
        Err(e) => return Err(SpendError::Db(e.to_string())),
    };
    Ok(Permit {
        id,
        db: Some(db.clone()),
        provider: ask.provider.to_string(),
        model: ask.model.to_string(),
        endpoint: normalized_endpoint(ask.endpoint),
        max_out: ask.max_output_tokens,
        max_in: ask.est_input_tokens,
        paid,
        reserved_usd,
        price,
        done: false.into(),
        state: std::sync::atomic::AtomicU8::new(UNUSED),
        keeps_names: true,
    })
}

/// What prices the model that answered a call.
enum Answer {
    /// The reserved row: the same model, or no name was reported.
    Reserved,
    /// Another row, and whether it is that model's own.
    Row(prices::PriceRow, bool),
    /// No row fits the name.
    Unknown,
    /// The rows could not be read.
    Unreadable,
}


const UNUSED: u8 = 0;
const CLAIMED: u8 = 1;
const SENT: u8 = 2;

fn normalized_endpoint(endpoint: Option<&str>) -> Option<String> {
    endpoint.map(str::trim).filter(|e| !e.is_empty()).map(str::to_string)
}

/// Permission for exactly one model call, made only by `reserve`. Not
/// `Clone` or `Copy`; `claim` lets it be used once, for the provider,
/// model, endpoint and output limit it was reserved for.
/// Dropped without `settle` (error, cancel, panic): the reservation stays
/// counted and is marked unconfirmed.
pub struct Permit {
    id: String,
    db: Option<Database>,
    provider: String,
    model: String,
    /// The endpoint as reserved (trimmed; `None` = the provider default).
    endpoint: Option<String>,
    max_out: u32,
    /// Prompt-token bound the reservation was priced for.
    max_in: i64,
    paid: bool,
    reserved_usd: f64,
    price: Option<prices::PriceRow>,
    done: std::sync::atomic::AtomicBool,
    /// UNUSED -> CLAIMED (first `claim`; local gates running) -> SENT (just
    /// before the request goes out). Dropped before SENT: released, nothing
    /// was sent. After SENT the reservation stays.
    state: std::sync::atomic::AtomicU8,
    /// False: nothing an answer names is kept (`without_answer_names`).
    keeps_names: bool,
}

impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Permit")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("paid", &self.paid)
            .field("reserved_usd", &self.reserved_usd)
            .finish()
    }
}

impl Permit {
    /// Use this permit for `req`. Atomic and single-use: the first claim
    /// wins, every later one (same or another request, any thread) is
    /// refused before anything is sent. The request must match the
    /// reservation (`check_request`).
    pub(crate) fn claim(&self, req: &GenerationRequest) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.state.compare_exchange(UNUSED, CLAIMED, SeqCst, SeqCst).is_err() {
            anyhow::bail!(
                "Spend gate: this reservation was already used for a call; each call needs its own. Nothing was sent."
            );
        }
        self.check_request(req)
    }

    /// For a call of which nothing the answer says may be kept (a Temporary
    /// chat): the model name that answered is not written anywhere. Cost and
    /// state are recorded as for any call.
    pub fn without_answer_names(mut self) -> Self {
        self.keeps_names = false;
        self
    }

    /// A price source that also says which name answered without a row. The
    /// name is cleaned as a stored model name is, or left out.
    fn without_row(&self, source: &str, metrics: &GenerationMetrics) -> String {
        let answered = metrics.model_answered.as_deref().filter(|_| self.keeps_names);
        let name = answered.and_then(crate::trace_log::clean_model).filter(|n| !n.contains(';')).unwrap_or_default();
        format!("{source}; {ANSWERED_WITHOUT_ROW}{name}")
    }

    /// Where the gateway-wide lock comes from now, if it is on: the send path
    /// asks again here, after its caller chose the privacy level.
    pub(crate) fn lock_source(&self) -> Option<&'static str> {
        self.db.as_ref().and_then(crate::privacy::lock_source)
    }

    /// `refusal`, naming Airplane Mode where that is why.
    pub(crate) fn named(&self, refusal: crate::privacy::Refused) -> crate::privacy::Refused {
        match &self.db {
            Some(db) => crate::privacy::named(db, refusal),
            None => refusal,
        }
    }

    pub(crate) fn mark_sent(&self) {
        self.state.store(SENT, std::sync::atomic::Ordering::SeqCst);
    }

    /// Did a request go out under this permit? False when a gate inside
    /// `generate_completion` refused it first (#28).
    pub fn was_sent(&self) -> bool {
        self.state.load(std::sync::atomic::Ordering::SeqCst) == SENT
    }

    #[allow(dead_code)] // read by tests and future callers
    pub fn is_paid(&self) -> bool {
        self.paid
    }
    #[allow(dead_code)]
    pub fn reserved_usd(&self) -> f64 {
        self.reserved_usd
    }

    /// The final body's prompt bound (computed in `dispatch` on exactly what
    /// is sent, replayed reasoning included) must fit what was reserved.
    pub(crate) fn check_input_bound(&self, bound: i64) -> anyhow::Result<()> {
        if self.paid && bound > self.max_in {
            anyhow::bail!(
                "Spend gate: the prompt to send (up to {} tokens) is larger than what was reserved ({} tokens). Nothing was sent.",
                bound,
                self.max_in
            );
        }
        Ok(())
    }

    /// The request must be the one the permit was reserved for.
    pub(crate) fn check_request(&self, req: &GenerationRequest) -> anyhow::Result<()> {
        if req.provider != self.provider || req.model_id != self.model {
            anyhow::bail!(
                "Spend gate: this call ({} / {}) does not match its reservation ({} / {}). Nothing was sent.",
                req.provider, req.model_id, self.provider, self.model
            );
        }
        if crate::providers::effective_max_tokens(req) > self.max_out {
            anyhow::bail!("Spend gate: this call asks for more output than was reserved. Nothing was sent.");
        }
        if normalized_endpoint(req.endpoint.as_deref()) != self.endpoint {
            anyhow::bail!("Spend gate: this call goes to a different endpoint than was reserved. Nothing was sent.");
        }
        if is_paid(&req.provider, req.endpoint.as_deref()) != self.paid {
            anyhow::bail!("Spend gate: the endpoint changed after the reservation. Nothing was sent.");
        }
        Ok(())
    }

    /// Record the call's cost. Paid calls are priced from the same price
    /// row the reservation used (cache reads and writes at their own price
    /// when the row has one, else at the input price), or OpenRouter's
    /// billed figure. `metrics.est_cost_usd` is set to the settled cost.
    /// Returns the settled cost.
    pub fn settle(self, metrics: &mut GenerationMetrics) -> f64 {
        self.record(metrics, false)
    }

    /// Settle a call the provider declined (#48): on the tokens it reported,
    /// marked as perhaps not billed. No field says whether a refusal is
    /// billed, so it is never settled to zero on a guess, and with no usage
    /// the whole reservation stays counted, as for any sent call.
    pub fn settle_declined(&self, metrics: &mut GenerationMetrics) -> f64 {
        self.record(metrics, true)
    }

    /// What prices the model that answered.
    fn answering_price(&self, metrics: &GenerationMetrics) -> Answer {
        let (Some(db), Some(answered)) = (self.db.as_ref(), metrics.model_answered.as_deref()) else {
            return Answer::Reserved;
        };
        let name = prices::normalize(answered);
        if name.is_empty() || name == prices::normalize(&self.model) {
            return Answer::Reserved;
        }
        let asked = prices::normalize(&self.model);
        let same_or_dated = |other: &str| name == other || dated_form(&name, other) || dated_form(other, &name);
        // A reply's name has any path or host taken off (`clean_model`), so a
        // name that is only that short form of the asked one may be either.
        if let Some(short) = crate::trace_log::clean_model(&self.model) {
            let form = prices::normalize(&short);
            if form != asked && same_or_dated(&form) {
                return self.short_name_price(db, answered, &short, metrics);
            }
        }
        let dated = same_or_dated(&asked);
        let Ok(found) = db.with_conn(|c| prices::lookup(c, &self.provider, answered, Utc::now())) else {
            return Answer::Unreadable;
        };
        let Ok(row) = found else {
            // No price for the answering name. If a row's name begins it, it
            // is another version of something priced: the dearer of that row
            // and the reserved one, unconfirmed. If none does, the price is
            // not known.
            if dated {
                return Answer::Reserved;
            }
            let Some(held) = self.price.as_ref() else { return Answer::Reserved };
            let Ok(begun) = db.with_conn(|c| Ok(prices::begun_by(c, &self.provider, answered)?)) else {
                return Answer::Unreadable;
            };
            // Only a date or a number after the reserved row's own name, and no
            // longer row begins it: that row's model.
            let longer = begun.as_ref().is_some_and(|b| b.model_pattern.len() > held.model_pattern.len());
            if !longer && names_model(answered, &held.model_pattern) {
                return Answer::Reserved;
            }
            let another = name.starts_with(&held.model_pattern) && !prices::covers(&held.model_pattern, answered);
            if begun.is_none() && !another {
                return Answer::Unknown;
            }
            let dearer = begun.filter(|b| prices::cost_of(b, metrics) > prices::cost_of(held, metrics));
            return Answer::Row(dearer.unwrap_or_else(|| held.clone()), false);
        };
        // A dated name of the asked model, or of the reserved row (an owner's
        // exact price), stays on the reserved row unless a longer row is that
        // model's own. The built-in rows are often shorter than a model name,
        // and a date can begin like a longer row (`claude-fable-5-2025…`
        // starts with `claude-fable-5-2`).
        let same = |p: &str| dated || names_model(answered, p);
        let reserved = self.price.as_ref().map(|p| p.model_pattern.as_str());
        let longer_own = |p: &str| row.model_pattern.len() > p.len() && names_model(answered, &row.model_pattern);
        if reserved.is_some_and(|p| !longer_own(p) && same(p)) {
            return Answer::Reserved;
        }
        let own = names_model(answered, &row.model_pattern);
        Answer::Row(row, own)
    }

    /// The asked name's row, or the short name's own row when that is dearer,
    /// so the answer is never counted too low.
    fn short_name_price(&self, db: &Database, answered: &str, short: &str, metrics: &GenerationMetrics) -> Answer {
        let Some(held) = self.price.as_ref() else { return Answer::Reserved };
        for name in [answered, short] {
            let Ok(found) = db.with_conn(|c| prices::lookup(c, &self.provider, name, Utc::now())) else {
                return Answer::Unreadable;
            };
            match found {
                Ok(row) if names_model(name, &row.model_pattern) => {
                    let dearer = prices::cost_of(&row, metrics) > prices::cost_of(held, metrics);
                    return if dearer { Answer::Row(row, true) } else { Answer::Reserved };
                }
                _ => {}
            }
        }
        Answer::Reserved
    }

    fn record(&self, metrics: &mut GenerationMetrics, declined: bool) -> f64 {
        use std::sync::atomic::Ordering::SeqCst;
        if self.done.load(SeqCst) && self.db.is_some() {
            return metrics.est_cost_usd;
        }
        // The row really used, when it is not the reserved one.
        let mut source = None;
        let mut unsure = false;
        let mut billed = None;
        let actual = if !self.paid {
            0.0
        } else if !metrics.usage_reported {
            // No token counts from the provider: the cost is unknown, so the
            // whole reservation stays counted (marked unconfirmed on drop).
            metrics.est_cost_usd = self.reserved_usd;
            metrics.cost_source = if declined {
                "declined_usage_not_reported_may_not_be_billed".into()
            } else {
                "reserved_upper_bound_usage_not_reported".into()
            };
            f64::NAN
        } else if self.provider == "openrouter"
            && metrics.cost_source == "openrouter_billed"
            && metrics.est_cost_usd.is_finite()
            && metrics.est_cost_usd >= 0.0
        {
            // Only OpenRouter bills a `usage.cost`; any other provider's
            // self-reported cost is ignored in favour of the price row.
            billed = Some(true);
            metrics.est_cost_usd
        } else {
            match (self.answering_price(metrics), &self.price) {
                (Answer::Row(p, own), _) => {
                    let c = prices::cost_of(&p, metrics);
                    metrics.est_cost_usd = c;
                    unsure = !own;
                    billed = Some(false);
                    metrics.cost_source = if own {
                        "price_row_answering_model".into()
                    } else {
                        // Another model answered and has no row of its own.
                        "price_row_other_model_unconfirmed".into()
                    };
                    source = Some(if own { p.source } else { self.without_row(&p.source, metrics) });
                    c
                }
                (found @ (Answer::Unknown | Answer::Unreadable), Some(p)) => {
                    if matches!(found, Answer::Unknown) {
                        source = Some(self.without_row(&p.source, metrics));
                    }
                    // No row says what this cost: what was held stays held,
                    // unconfirmed, and it is never counted as less.
                    let c = prices::cost_of(p, metrics).max(self.reserved_usd);
                    metrics.est_cost_usd = c;
                    unsure = true;
                    metrics.cost_source = "price_row_other_model_unconfirmed".into();
                    c
                }
                (_, Some(p)) => {
                    let c = prices::cost_of(p, metrics);
                    metrics.est_cost_usd = c;
                    metrics.cost_source = "price_row".into();
                    billed = Some(false);
                    c
                }
                (_, None) => f64::NAN,
            }
        };
        // An unconfirmed cost keeps saying so, also for a declined call.
        if declined && self.paid && !unsure && actual.is_finite() {
            metrics.cost_source = "declined_may_not_be_billed".into();
        }
        if !actual.is_finite() || actual < 0.0 {
            // Keep the reservation; Drop marks it unconfirmed. A refused call
            // is marked now, so it never looks like it is still running.
            if let Some(db) = self.db.as_ref().filter(|_| declined) {
                let marked = db.with_conn(|c| {
                    Ok(c.execute("UPDATE spend_ledger SET status = 'unconfirmed' WHERE id = ?1", params![self.id])?)
                });
                if marked.is_ok() {
                    self.done.store(true, SeqCst);
                }
            }
            return self.reserved_usd;
        }
        if let Some(db) = &self.db {
            let ok = db.with_conn(|c| {
                Ok(c.execute(
                    // An unconfirmed row counts its reserved amount, so that
                    // is raised to the cost when the cost is higher.
                    "UPDATE spend_ledger SET status = ?5, actual_usd = ?2, settled_at = ?3, billed_by_provider = ?7,
                         reserved_usd = CASE WHEN ?5 = 'unconfirmed' THEN MAX(reserved_usd, ?2) ELSE reserved_usd END,
                         price_source = CASE WHEN ?6 THEN
                             COALESCE(?4 || '; ', price_source || '; ', '') || 'may not be billed'
                             ELSE COALESCE(?4, price_source) END
                     WHERE id = ?1",
                    params![self.id, actual, Utc::now().to_rfc3339(), source, if unsure { "unconfirmed" } else { "settled" }, declined && self.paid, billed],
                )?)
            });
            if ok.is_err() {
                return self.reserved_usd;
            }
        }
        self.done.store(true, SeqCst);
        actual
    }

    /// The same permit with a reservation for at most `max_in` prompt tokens.
    #[cfg(test)]
    pub fn with_input_bound_for_test(mut self, max_in: i64) -> Permit {
        self.max_in = max_in;
        self
    }

    /// A permit for tests that call a provider directly. Not metered.
    #[cfg(test)]
    pub fn unmetered_for_test(req: &GenerationRequest) -> Permit {
        Permit {
            id: "test".into(),
            db: None,
            provider: req.provider.clone(),
            model: req.model_id.clone(),
            endpoint: normalized_endpoint(req.endpoint.as_deref()),
            max_out: crate::providers::effective_max_tokens(req),
            max_in: i64::MAX,
            paid: is_paid(&req.provider, req.endpoint.as_deref()),
            reserved_usd: 0.0,
            price: None,
            done: true.into(),
            state: std::sync::atomic::AtomicU8::new(UNUSED),
            keeps_names: true,
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if self.done.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let Some(db) = &self.db else { return };
        let sql = if self.state.load(std::sync::atomic::Ordering::SeqCst) == SENT {
            // Sent, then failed or cancelled: the provider may have billed it.
            "UPDATE spend_ledger SET status = 'unconfirmed' WHERE id = ?1 AND status = 'reserved'"
        } else {
            // Refused by a local gate before sending: nothing was spent.
            "UPDATE spend_ledger SET status = 'settled', actual_usd = 0.0, price_source = 'not sent' WHERE id = ?1 AND status = 'reserved'"
        };
        // A panic while the database was held leaves its lock unusable, and
        // `with_conn` then panics. A panic leaving a drop during another one
        // ends the process, so it stops here: the row stays `reserved`, which
        // the caps count.
        let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            db.with_conn(|c| Ok(c.execute(sql, params![self.id])?))
        }));
        let failed = match written {
            Ok(Ok(_)) => return,
            Ok(Err(e)) => e.to_string(),
            Err(_) => "the database lock is unusable".to_string(),
        };
        tracing::error!(spend = %self.id, error = %failed, "the spending ledger could not be updated; the amount stays reserved");
    }
}

/// Whether `long` is `short` with only a date (`-YYYYMMDD`, `-YYYY-MM-DD`) or
/// `-latest` added. `-5` or `-mini` name another model. Both are normalised.
fn dated_form(long: &str, short: &str) -> bool {
    let Some(rest) = long.strip_prefix(short).and_then(|r| r.strip_prefix('-')) else { return false };
    let shape: String = rest.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    matches!(shape.as_str(), "latest" | "00000000" | "0000-00-00")
}

/// Whether `model` is the model a price row's `pattern` names: the pattern
/// covers it, and what follows is only a date or version suffix.
/// `claude-opus-5-5` is not `claude-opus-5`.
fn names_model(model: &str, pattern: &str) -> bool {
    if !prices::covers(pattern, model) {
        return false;
    }
    let name = prices::normalize(model);
    let rest = &name[pattern.len()..];
    if rest.is_empty() {
        return true;
    }
    if !rest.starts_with(['-', '@']) {
        return false;
    }
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = rest[1..].split(['-', '@']).collect();
    let mut i = 0;
    while i < parts.len() {
        let part = parts[i];
        if digits(part, 4) && parts.get(i + 1).is_some_and(|m| digits(m, 2)) && parts.get(i + 2).is_some_and(|d| digits(d, 2)) {
            i += 3;
            continue;
        }
        let version = part.strip_prefix('v').is_some_and(|v| {
            v.split(':').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        if !(part == "latest" || version || digits(part, 3) || digits(part, 4) || digits(part, 8)) {
            return false;
        }
        i += 1;
    }
    true
}

/// Paid providers the budgets page always lists.
pub const PAID_PROVIDERS: &[&str] = &[
    "claude",
    "gemini",
    "openai",
    "openrouter",
    "opencode",
    "deepseek",
    "minimax",
    "qwen",
    "bedrock",
    "azure_foundry",
    "databricks",
    "openai_compat",
];

/// The providers the budgets page lists: the fixed paid ones, then by name any
/// other with a paid ledger row, or a local engine whose cap setting is set (an
/// engine name with an address on the internet is paid).
fn listed_providers(db: &Database, set_variables: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    let mut others: std::collections::BTreeSet<String> = db
        .with_conn(|c| {
            let mut stmt = c.prepare("SELECT DISTINCT provider FROM spend_ledger WHERE paid = 1")?;
            let rows = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        // Unreadable: the fixed rows say so.
        .unwrap_or_default();
    others.extend(set_variables.filter_map(|name| {
        let name = name.to_str()?;
        // Windows reads a variable's name in any case.
        let name = if cfg!(windows) { name.to_ascii_uppercase() } else { name.to_string() };
        let provider = name.strip_prefix("HARNESS_BUDGET_CAP_")?.to_ascii_lowercase();
        crate::providers::is_local_engine(&provider).then_some(provider)
    }));
    others.retain(|p| !PAID_PROVIDERS.contains(&p.as_str()));
    PAID_PROVIDERS.iter().map(|p| p.to_string()).chain(others).collect()
}

/// Budgets page rows. A provider whose cap setting is invalid or whose
/// ledger cannot be read is shown as refusing, never as uncapped.
pub fn budget_rows(db: &Database) -> serde_json::Value {
    let round = |v: f64| (v * 1_000_000.0).round() / 1_000_000.0;
    let rows: Vec<serde_json::Value> = listed_providers(db, std::env::vars_os().map(|(name, _)| name))
        .iter()
        .map(|p| {
            let spent = provider_spent(db, p);
            let cap = provider_cap(p);
            // Calls answered by a model whose price is not certain: only they
            // are unconfirmed with a cost on record.
            let uncertain: Option<i64> = db
                .with_conn(|c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM spend_ledger WHERE provider = ?1 AND paid = 1 AND status = 'unconfirmed' AND actual_usd IS NOT NULL",
                        params![p],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                // Unreadable: no count, and `spent` says why.
                .ok();
            let (state, mut note) = match (&spent, &cap) {
                (Err(e), _) => ("refusing", format!("Ledger unreadable: {}", e)),
                (_, Err(e)) => ("refusing", e.to_string()),
                (Ok(_), Ok(c)) if *c <= 0.0 => ("off", format!("{} is 0: paid calls are off.", cap_env_var(p))),
                (Ok(s), Ok(c)) if s >= c => ("cap_reached", "Cap reached.".to_string()),
                _ => ("ok", String::new()),
            };
            if let Some(n) = uncertain.filter(|n| *n > 0) {
                let calls = if n == 1 { "1 call".to_string() } else { format!("{n} calls") };
                let no_row = db.with_conn(|c| Ok(name_without_a_row(c, Some(p), None))).unwrap_or_default();
                let more = format!(
                    "No certain price for {calls} answered by another model than asked for, so more may have been spent.{}",
                    way_out(&no_row)
                );
                note = if note.is_empty() { more } else { format!("{} {}", note, more) };
            }
            serde_json::json!({
                "provider": p,
                "spent_usd": spent.as_ref().ok().map(|s| round(*s)),
                "cap_usd": cap.as_ref().ok().copied(),
                "remaining_usd": match (&spent, &cap) { (Ok(s), Ok(c)) => Some(round((c - s).max(0.0))), _ => None },
                "state": state,
                "note": note,
                "price_uncertain_calls": uncertain,
                "cap_setting": cap_env_var(p),
            })
        })
        .collect();
    let run = RunLimits::from_env();
    serde_json::json!({
        "budgets": rows,
        "run_limits": run.as_ref().ok(),
        "run_limits_error": run.as_ref().err().map(|e| e.to_string()),
        "spent_includes": "settled cost + open and unconfirmed reservations",
    })
}

/// Add `billed_by_provider` once, also when several starts meet: looked for
/// again under the write lock, and a column that is already there is done.
fn add_billed_column(conn: &Connection) -> rusqlite::Result<()> {
    let has = |c: &Connection| -> rusqlite::Result<bool> {
        c.prepare("SELECT 1 FROM pragma_table_info('spend_ledger') WHERE name = 'billed_by_provider'")?.exists([])
    };
    if has(conn)? {
        return Ok(());
    }
    let tx = crate::db::begin_step(conn)?;
    if !has(&tx)? {
        match tx.execute_batch("ALTER TABLE spend_ledger ADD COLUMN billed_by_provider INTEGER;") {
            Err(e) if !e.to_string().contains("duplicate column name") => return Err(e),
            _ => {}
        }
    }
    tx.commit()
}

/// Called from `Database::migrate`, after `usage_ledger` exists.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    account_notes::migrate(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS spend_ledger (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            principal TEXT NOT NULL,
            provider TEXT NOT NULL,
            model_id TEXT NOT NULL,
            paid INTEGER NOT NULL,
            reserved_usd REAL NOT NULL,
            actual_usd REAL,
            status TEXT NOT NULL CHECK (status IN ('reserved', 'settled', 'unconfirmed')),
            price_source TEXT,
            created_at TEXT NOT NULL,
            settled_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_spend_provider ON spend_ledger(provider, paid);
        CREATE INDEX IF NOT EXISTS idx_spend_run ON spend_ledger(run_id);
        CREATE TABLE IF NOT EXISTS spend_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        "#,
    )?;
    // 1: the amount is the provider's own bill; 0: priced from a price row;
    // NULL: not known.
    add_billed_column(conn)?;
    // Once: carry spend recorded before this ledger existed (usage_ledger)
    // into it, so upgrading does not reset anyone's caps.
    let done: bool = conn
        .query_row("SELECT 1 FROM spend_meta WHERE key = 'carryover_done'", [], |_| Ok(true))
        .optional()?
        .is_some();
    if !done {
        let now = Utc::now().to_rfc3339();
        let tx = crate::db::begin_step(conn)?;
        for p in PAID_PROVIDERS {
            let total: f64 = tx.query_row(
                "SELECT COALESCE(SUM(est_cost_usd), 0.0) FROM usage_ledger WHERE provider = ?1",
                params![p],
                |r| r.get(0),
            )?;
            if total > 0.0 {
                tx.execute(
                    "INSERT OR IGNORE INTO spend_ledger (id, run_id, principal, provider, model_id, paid, reserved_usd, actual_usd, status, price_source, created_at, settled_at)
                     VALUES (?1, 'carryover', 'gateway', ?2, '', 1, ?3, ?3, 'settled', 'usage_ledger before #71', ?4, ?4)",
                    params![format!("carryover_{}", p), p, total, now],
                )?;
            }
        }
        tx.execute("INSERT OR REPLACE INTO spend_meta (key, value) VALUES ('carryover_done', ?1)", params![now])?;
        tx.commit()?;
    }
    prices::migrate(conn)?;
    slots::migrate(conn)?;
    crate::router::pareto::migrate(conn)?;
    Ok(())
}
