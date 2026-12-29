//! The money budget of one whole run (#42), and the reservation of each call.
//!
//! All calls of a run share one [`Run`] of the spend gate, whose dollar cap is
//! the budget. So the gate itself checks "spent + reserved + this call's
//! highest estimate" against the budget, in the transaction that records the
//! reservation. The caps of one trial are checked here, on top of it; the
//! trial's calls are made one after another.

use super::plan::Refused;
use crate::db::Database;
use crate::providers::GenerationRequest;
use crate::spend::{Permit, Run, RunLimits, SpendError};
use axum::http::StatusCode;

/// The largest budget a run can be given. It is a bound against a slip of the
/// keyboard, not an amount that is ever filled in.
pub const MAX_BUDGET_USD: f64 = 100.0;

/// The status of a run the budget ended.
pub const STOPPED: &str = "stopped_budget";

/// The budget of a run that is about to start. A run that calls no paid model
/// has none; a paid one needs an amount the owner gave.
pub fn check(given: Option<f64>, paid: bool) -> Result<Option<f64>, Refused> {
    if !paid {
        return Ok(None);
    }
    let no = |why: String| Err(Refused(StatusCode::BAD_REQUEST, format!("{why} Nothing was sent.")));
    match given {
        None => no("This run would call a paid model. Give a budget for the whole run in US dollars.".into()),
        Some(v) if !v.is_finite() => no("The budget must be a number of US dollars.".into()),
        Some(v) if v <= 0.0 => no("The budget must be more than $0.".into()),
        Some(v) if v > MAX_BUDGET_USD => no(format!("The budget can be at most {}.", dollars(MAX_BUDGET_USD))),
        Some(v) => Ok(Some(v)),
    }
}

/// An amount in words: cents, or every digit when cents would round it.
pub fn dollars(v: f64) -> String {
    let cents = v * 100.0;
    if (cents - cents.round()).abs() < 1e-6 && cents.round() != 0.0 {
        format!("${v:.2}")
    } else {
        format!("${v}")
    }
}

/// The spend gate's run for a whole eval run. The number of calls is bounded
/// per trial, so here it is not. Without a budget the cap is 0: should a paid
/// call turn up in such a run, it is refused.
pub fn whole_run(actor: &str, budget: Option<f64>) -> Run {
    Run::start(actor, RunLimits { max_usd: budget.unwrap_or(0.0), max_steps: u32::MAX })
}

/// What one trial has reserved so far.
#[derive(Debug, Default, Clone, Copy)]
pub struct TrialUse {
    pub calls: u32,
    /// What the ledger counts for the trial: settled cost, or the reservation
    /// where the cost is not confirmed.
    pub usd: f64,
}

/// Why a call was not reserved: the run's status and message.
#[derive(Debug, PartialEq)]
pub struct Refusal {
    pub status: &'static str,
    pub message: String,
}

fn spend_refusal(e: impl std::fmt::Display) -> Refusal {
    Refusal { status: "stopped_spend", message: e.to_string() }
}

/// Reserve one call. Every existing cap applies and the lowest wins: the
/// provider's and the whole run's budget in the gate, then one trial's dollar
/// and call caps. A permit that is refused here is dropped before anything is
/// sent, which releases its reservation.
pub fn reserve(
    db: &Database,
    run: &Run,
    trial: TrialUse,
    limits: RunLimits,
    req: &GenerationRequest,
) -> Result<Permit, Refusal> {
    if trial.calls >= limits.max_steps {
        return Err(spend_refusal(SpendError::StepCap { steps: i64::from(trial.calls), max: limits.max_steps }));
    }
    let no_budget = || spend_refusal("This run has no budget, so a paid call was not sent.");
    let permit = crate::spend::reserve(db, run, req).map_err(|e| match e {
        // The only run cap the gate has here is the budget, 0 when there is none.
        SpendError::RunCap { cap, .. } if cap <= 0.0 => no_budget(),
        SpendError::RunCap { spent, cap, estimate, .. } => {
            // The gate's own words end with what to do about a missing price row.
            let said = e.to_string();
            let hint = said.find(" Some answers ").map_or("", |at| &said[at..]);
            Refusal {
                status: STOPPED,
                message: format!(
                    "Stopped: the budget of {} was reached. ${spent:.6} spent or reserved; the next call could cost up to ${estimate:.6}.{hint}",
                    dollars(cap)
                ),
            }
        }
        other => spend_refusal(other),
    })?;
    // A price of 0 would pass a cap of 0.
    if permit.is_paid() && run.limits().max_usd <= 0.0 {
        return Err(no_budget());
    }
    let room = limits.max_usd - trial.usd;
    // Anything that is not a number refuses.
    let fits = room.partial_cmp(&permit.reserved_usd()).is_some_and(|order| order.is_ge());
    if permit.is_paid() && !fits {
        return Err(spend_refusal(format!(
            "The spending cap of {} for one trial is reached: ${:.6} used or reserved; the next call could cost up to ${:.6}.",
            dollars(limits.max_usd),
            trial.usd,
            permit.reserved_usd()
        )));
    }
    Ok(permit)
}
