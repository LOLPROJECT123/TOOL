//! `/api/benchmark/*`. Owner only: runs spend money and replies are model
//! output. Agents, helpers and phones are refused.

use super::ab_efficiency::{self, AbEfficiencyReport, AbError, ArmMeta, ClaimSpec, ClaimVerdict, TaskMeasurement};
use super::plan::{self, Refused, RunRequest};
use super::{runner, sandbox_verifier, stats, store, tasks};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{json_error, OwnerOnly};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const INTERRUPTED: &str = "Interrupted: the gateway stopped before this run finished.";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/benchmark/estimate", post(estimate_handler))
        .route("/benchmark/run", post(start_handler))
        .route("/benchmark/runs", get(list_handler))
        .route("/benchmark/runs/{id}", get(detail_handler))
        .route("/benchmark/runs/{id}/ab-efficiency", get(ab_efficiency_handler))
        .route("/benchmark/runs/{id}/status", get(status_handler))
        .route("/benchmark/runs/{id}/cancel", post(cancel_handler))
}

fn refuse(r: Refused) -> Response {
    json_error(r.0, &r.1)
}

fn internal(e: anyhow::Error) -> Response {
    json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
}

async fn estimate_handler(_o: OwnerOnly, State(state): State<AppState>, Json(req): Json<RunRequest>) -> Response {
    match plan::build(&state.db, &state.vault, &req) {
        Ok(p) => Json(runner::estimate(&state.db, &p)).into_response(),
        Err(r) => refuse(r),
    }
}

async fn start_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Json(req): Json<RunRequest>) -> Response {
    let plan = match plan::build(&state.db, &state.vault, &req) {
        Ok(p) => p,
        Err(r) => return refuse(r),
    };
    match runner::launch(&state.db, &state.vault, plan, &p.label(), sandbox_verifier()) {
        Ok((run_id, _job)) => (StatusCode::ACCEPTED, Json(json!({ "run_id": run_id }))).into_response(),
        Err(r) => refuse(r),
    }
}

/// A run's state, with an unfinished run nobody is running shown as
/// interrupted. Progress only: no reply text.
fn summary(db: &Database, row: &store::RunRow, active: Option<&str>, done_trials: i64) -> Value {
    // Both null for a run without a budget; spent is null, never 0, when the
    // ledger cannot be read.
    let budget = row.provenance["budget_usd"].as_f64();
    // A damaged record does not say that there was none.
    let budget_unknown = !row.provenance.is_object() || (budget.is_none() && !row.provenance["budget_usd"].is_null());
    let spent = budget
        .and(row.provenance["spend_run_id"].as_str())
        .and_then(|id| store::spent_usd(db, id).ok());
    let going = active == Some(row.id.as_str());
    let (status, message) = match row.status.as_str() {
        "running" if !going => ("interrupted", Some(INTERRUPTED.to_string())),
        s => (s, row.message.clone()),
    };
    json!({
        "id": row.id, "measured": true, "status": status, "message": message,
        "created_at": row.created_at, "finished_at": row.finished_at,
        "done_trials": done_trials, "total_trials": row.total_trials, "tokens_used": row.tokens_used,
        "provider": row.provenance["provider"], "model_id": row.provenance["model_id"],
        "changed": row.provenance["changed"],
        "budget_usd": budget, "spent_usd": spent, "budget_unknown": budget_unknown,
    })
}

/// The row and its summary, read while the registry is held.
fn read_run(state: &AppState, id: &str) -> Result<Option<(store::RunRow, Value)>, anyhow::Error> {
    runner::with_active(&state.db, |active| {
        let Some(row) = store::get_run(&state.db, id)? else { return Ok(None) };
        let done = store::trial_count(&state.db, id)?;
        let s = summary(&state.db, &row, active, done);
        Ok(Some((row, s)))
    })
}

fn not_found() -> Response {
    json_error(StatusCode::NOT_FOUND, "No run has this id.")
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let runs = runner::with_active(&state.db, |active| -> anyhow::Result<Vec<Value>> {
        let mut out = Vec::new();
        for row in store::list_runs(&state.db)? {
            out.push(summary(&state.db, &row, active, store::trial_count(&state.db, &row.id)?));
        }
        out.extend(store::legacy_runs(&state.db)?);
        Ok(out)
    });
    match runs {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal(e),
    }
}

async fn status_handler(_o: OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match read_run(&state, &id) {
        Ok(Some((_, s))) => Json(s).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e),
    }
}

async fn detail_handler(_o: OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let (row, mut out) = match read_run(&state, &id) {
        Ok(Some(v)) => v,
        Ok(None) => {
            return match store::legacy_runs(&state.db) {
                Ok(old) => match old.into_iter().find(|r| r["id"] == id.as_str()) {
                    Some(r) => Json(r).into_response(),
                    None => not_found(),
                },
                Err(e) => internal(e),
            }
        }
        Err(e) => return internal(e),
    };
    out["provenance"] = row.provenance.clone();
    // Nothing a reply said is returned while the run is going: a correct
    // reply holds the expected answer.
    if out["status"] == "running" {
        return Json(out).into_response();
    }
    out["results"] = match results_of(&state.db, &row, out["status"] == "done") {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    Json(out).into_response()
}

/// The results of a run that has ended, from its stored trials.
fn results_of(db: &Database, row: &store::RunRow, complete: bool) -> anyhow::Result<Value> {
    let (trials, unreadable) = store::trials(db, &row.id)?;
    let changed = row.provenance["changed"].as_str().unwrap_or_default();
    let per_arm = row.provenance["trials"].as_u64().unwrap_or(0) as u32;
    let paid = row.provenance["endpoint_kind"] == "third_party";
    let info = stats::RunInfo { changed, trials_per_arm: per_arm, complete, paid, unreadable };
    Ok(stats::results(&tasks::tasks(), &trials, &info))
}

/// The most runs [`runs_using_skill`] returns.
pub const SKILL_RUNS_MAX: usize = 50;

/// How many records naming a version are read from the database at a time.
const SKILL_RUNS_STEP: usize = 64;

/// The runs that sent exactly this skill version in at least one arm, newest
/// first: the same skill name, version and content hash. Only a finished run
/// carries results. `unreadable` counts records that name the version and
/// cannot be read, among those looked at: reading stops once there is one run
/// more than is returned. Reads the database, nothing else.
pub fn runs_using_skill(db: &Database, name: &str, version_id: &str, content_sha256: &str) -> anyhow::Result<Value> {
    let sent = |arm: &Value| {
        let s = &arm["skill"];
        s["name"] == name && s["version_id"] == version_id && s["content_sha256"] == content_sha256
    };
    let mut unreadable = 0usize;
    let mut more = false;
    // The states are read while the registry is held; the results after it,
    // so that a long list does not hold up a run.
    let (found, listed) = runner::with_active(db, |active| -> anyhow::Result<_> {
        let listed: Vec<String> = store::list_runs(db)?.into_iter().map(|r| r.id).collect();
        let mut found = Vec::new();
        let mut skip = 0;
        'steps: loop {
            let step = store::runs_naming(db, version_id, skip, SKILL_RUNS_STEP)?;
            let last = step.len() < SKILL_RUNS_STEP;
            skip += step.len();
            for row in step {
                let Some(arms) = row.provenance["arms"].as_array() else {
                    unreadable += 1;
                    continue;
                };
                if !arms.iter().any(sent) {
                    continue;
                }
                if found.len() == SKILL_RUNS_MAX {
                    more = true;
                    break 'steps;
                }
                let state = summary(db, &row, active, store::trial_count(db, &row.id)?);
                found.push((row, state));
            }
            if last {
                break;
            }
        }
        Ok((found, listed))
    })?;

    let mut runs = Vec::new();
    for (row, state) in found {
        let results = match state["status"] == "done" {
            true => Some(results_of(db, &row, true)?),
            false => None,
        };
        let arms: Vec<Value> = row.provenance["arms"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|arm| {
                let mut out = json!({ "arm": arm["label"], "model_id": arm["model_id"], "this_version": sent(arm) });
                if let Some(measured) = results
                    .as_ref()
                    .and_then(|r| r["arms"].as_array())
                    .and_then(|all| all.iter().find(|m| m["arm"] == arm["label"]))
                {
                    out["solved"] = measured["solved"].clone();
                    out["graded"] = measured["graded"].clone();
                }
                out
            })
            .collect();
        // Both arms ask every task the same number of times.
        let trials = row.provenance["trials"].as_i64().unwrap_or(0);
        let mut run = json!({
            "id": row.id, "created_at": row.created_at, "status": state["status"],
            "provider": row.provenance["provider"], "trials": trials,
            "tasks": (trials > 0).then(|| row.total_trials / (2 * trials)),
            "arms": arms, "listed": listed.contains(&row.id), "changed": row.provenance["changed"],
        });
        if let Some(r) = &results {
            run["comparison"] = r["comparison"]["sentence"].clone();
            run["unreadable_trials"] = r["unreadable"].clone();
        }
        runs.push(run);
    }
    Ok(json!({ "runs": runs, "unreadable": unreadable, "more": more }))
}

const DEFAULT_CLAIMED_SAVINGS_PCT: f64 = 57.0;
const DEFAULT_MAX_DROP_PP: f64 = 5.0;

#[derive(Debug, Deserialize)]
struct AbEfficiencyQuery {
    claimed_savings_pct: Option<f64>,
    max_drop_pp: Option<f64>,
}

fn validate_claim_query(q: &AbEfficiencyQuery) -> Result<ClaimSpec, (StatusCode, String)> {
    let claimed_savings_pct = q.claimed_savings_pct.unwrap_or(DEFAULT_CLAIMED_SAVINGS_PCT);
    if !claimed_savings_pct.is_finite() || !(claimed_savings_pct > 0.0 && claimed_savings_pct <= 100.0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "claimed_savings_pct must be a finite number greater than 0 and at most 100.".into(),
        ));
    }
    let max_drop_pp = q.max_drop_pp.unwrap_or(DEFAULT_MAX_DROP_PP);
    if !max_drop_pp.is_finite() || !(max_drop_pp >= 0.0 && max_drop_pp <= 100.0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "max_drop_pp must be a finite number between 0 and 100.".into(),
        ));
    }
    Ok(ClaimSpec {
        claimed_token_savings_pct: claimed_savings_pct,
        max_solve_rate_drop_pp: max_drop_pp,
    })
}

fn extract_same_model_meta(provenance: &Value) -> Result<(ArmMeta, ArmMeta), (StatusCode, String)> {
    let conflict = |msg: &str| (StatusCode::CONFLICT, msg.to_string());
    if !provenance.is_object() {
        return Err(conflict("This run's provenance record is missing or unreadable."));
    }
    let suite_name = provenance["suite"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| conflict("This run does not record a suite name."))?;
    let suite_version = provenance["suite_version"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v >= 1)
        .ok_or_else(|| conflict("This run does not record a valid suite version."))?;
    let provider = provenance["provider"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| conflict("This run does not record a provider."))?;
    let arms = provenance["arms"]
        .as_array()
        .ok_or_else(|| conflict("This run does not record arm provenance for an A/B comparison."))?;

    let arm_model = |label: &str| -> Result<&str, (StatusCode, String)> {
        arms.iter()
            .find(|a| a["label"].as_str() == Some(label))
            .and_then(|a| a["model_id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| conflict(&format!("This run is missing a valid model id for arm {label}.")))
    };
    let model_a = arm_model("A")?;
    let model_b = arm_model("B")?;
    if !model_a.eq_ignore_ascii_case(model_b) {
        return Err(conflict(
            "This run did not use the same model for arm A and arm B, so a same-model efficiency claim cannot be checked.",
        ));
    }
    let make = |model_id: &str| ArmMeta {
        suite_name: suite_name.to_string(),
        suite_version,
        provider: provider.to_string(),
        model_id: model_id.to_string(),
    };
    Ok((make(model_a), make(model_b)))
}

struct TaskAcc {
    /// True only when every graded trial for this task in this arm passed.
    passed: bool,
    graded_trials: u64,
    non_graded: u64,
    total_tokens: u64,
    cost_usd: f64,
}

fn aggregate_arm_trials(
    trials: &[store::Trial],
    expected_trials: Option<u64>,
) -> Result<(Vec<TaskMeasurement>, Vec<TaskMeasurement>), (StatusCode, String)> {
    let mut arm_a: BTreeMap<String, TaskAcc> = BTreeMap::new();
    let mut arm_b: BTreeMap<String, TaskAcc> = BTreeMap::new();

    for t in trials {
        let target = match t.arm.as_str() {
            "A" => &mut arm_a,
            "B" => &mut arm_b,
            _ => continue,
        };
        if t.outcome != "passed" && t.outcome != "failed" {
            let acc = target.entry(t.task_id.clone()).or_insert(TaskAcc {
                passed: true,
                graded_trials: 0,
                non_graded: 0,
                total_tokens: 0,
                cost_usd: 0.0,
            });
            acc.non_graded += 1;
            continue;
        }
        let in_tok = u64::try_from(t.input_tokens).map_err(|_| {
            (
                StatusCode::CONFLICT,
                format!("Trial {} for task {} has negative input_tokens.", t.trial, t.task_id),
            )
        })?;
        let out_tok = u64::try_from(t.output_tokens).map_err(|_| {
            (
                StatusCode::CONFLICT,
                format!("Trial {} for task {} has negative output_tokens.", t.trial, t.task_id),
            )
        })?;
        let trial_tokens = in_tok.checked_add(out_tok).ok_or_else(|| {
            (
                StatusCode::CONFLICT,
                format!("Trial {} for task {} overflowed total token count.", t.trial, t.task_id),
            )
        })?;
        if !t.cost_usd.is_finite() || t.cost_usd < 0.0 {
            return Err((
                StatusCode::CONFLICT,
                format!("Trial {} for task {} has an invalid cost_usd.", t.trial, t.task_id),
            ));
        }
        let passed = t.outcome == "passed";
        match target.get_mut(&t.task_id) {
            Some(acc) => {
                acc.passed &= passed;
                acc.graded_trials += 1;
                acc.total_tokens = acc.total_tokens.checked_add(trial_tokens).ok_or_else(|| {
                    (
                        StatusCode::CONFLICT,
                        format!("Task {} in arm {} overflowed total token count.", t.task_id, t.arm),
                    )
                })?;
                acc.cost_usd += t.cost_usd;
            }
            None => {
                target.insert(
                    t.task_id.clone(),
                    TaskAcc {
                        passed,
                        graded_trials: 1,
                        non_graded: 0,
                        total_tokens: trial_tokens,
                        cost_usd: t.cost_usd,
                    },
                );
            }
        }
    }

    let task_ids: BTreeSet<&str> = arm_a.keys().chain(arm_b.keys()).map(String::as_str).collect();
    for task_id in task_ids {
        let a = arm_a.get(task_id);
        let b = arm_b.get(task_id);
        let non_graded_a = a.map_or(0, |x| x.non_graded);
        let non_graded_b = b.map_or(0, |x| x.non_graded);
        if non_graded_a > 0 || non_graded_b > 0 {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "Task {task_id} has non-graded trials (arm A: {non_graded_a}, arm B: {non_graded_b}), so token totals cannot be compared fairly."
                ),
            ));
        }
        let graded_a = a.map_or(0, |x| x.graded_trials);
        let graded_b = b.map_or(0, |x| x.graded_trials);
        if graded_a != graded_b {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "Task {task_id} has unequal graded trial counts (arm A: {graded_a}, arm B: {graded_b}), so token totals cannot be compared fairly."
                ),
            ));
        }
        if let Some(exp) = expected_trials {
            if graded_a != exp {
                return Err((
                    StatusCode::CONFLICT,
                    format!(
                        "Task {task_id} has {graded_a} graded trial(s) per arm, expected {exp}; incomplete or unequal trials cannot be summed fairly."
                    ),
                ));
            }
        }
    }

    let finish = |map: BTreeMap<String, TaskAcc>| -> Vec<TaskMeasurement> {
        map.into_iter()
            .filter(|(_, acc)| acc.graded_trials > 0)
            .map(|(task_id, acc)| TaskMeasurement {
                task_id,
                passed: acc.passed,
                total_tokens: acc.total_tokens,
                cost_usd: acc.cost_usd,
            })
            .collect()
    };
    Ok((finish(arm_a), finish(arm_b)))
}

fn verdict_str(v: ClaimVerdict) -> &'static str {
    match v {
        ClaimVerdict::Reproduced => "reproduced",
        ClaimVerdict::Refuted => "refuted",
        ClaimVerdict::Inconclusive => "inconclusive",
        ClaimVerdict::InsufficientTasks => "insufficient_tasks",
    }
}

fn report_json(report: &AbEfficiencyReport, claim: &ClaimSpec) -> Value {
    let totals = |t: &ab_efficiency::ArmTotals| {
        json!({
            "matched_tasks": t.matched_tasks,
            "solved": t.solved,
            "solve_rate": t.solve_rate,
            "total_tokens": t.total_tokens,
            "total_cost_usd": t.total_cost_usd,
            "cost_per_success_usd": t.cost_per_success_usd,
        })
    };
    json!({
        "matched_tasks": report.matched_tasks,
        "arm_a": totals(&report.arm_a),
        "arm_b": totals(&report.arm_b),
        "overall_token_savings_pct": report.overall_token_savings_pct,
        "token_savings_pct_ci_95": report.token_savings_pct_ci_95.map(|(lo, hi)| json!([lo, hi])),
        "solve_diff_ci_95": json!([report.solve_diff_ci_95.0, report.solve_diff_ci_95.1]),
        "verdict": verdict_str(report.verdict),
        "eval_digest": report.eval_digest,
        "claim": {
            "claimed_savings_pct": claim.claimed_token_savings_pct,
            "max_drop_pp": claim.max_solve_rate_drop_pp,
        },
        "aggregation_rule": "all_graded_trials_passed",
        "note": "A task counts as passed in an arm only when all graded trials for that task in that arm passed. Tasks with zero graded trials in an arm are skipped.",
    })
}

async fn ab_efficiency_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AbEfficiencyQuery>,
) -> Response {
    let claim = match validate_claim_query(&query) {
        Ok(c) => c,
        Err((status, msg)) => return json_error(status, &msg),
    };

    let result = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, String)> {
        let (row, sum) = read_run(&state, &id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| (StatusCode::NOT_FOUND, "No run has this id.".to_string()))?;

        let status = sum["status"].as_str().unwrap_or("unknown");
        if status == "running" {
            return Err((
                StatusCode::CONFLICT,
                "This run is still in progress. Wait for it to finish before checking an efficiency claim.".into(),
            ));
        }
        if status != "done" {
            return Err((
                StatusCode::CONFLICT,
                format!("This run did not complete (status: {status}), so an efficiency claim cannot be evaluated."),
            ));
        }

        let (meta_a, meta_b) = extract_same_model_meta(&row.provenance)?;
        let expected_trials = row.provenance["trials"].as_u64().filter(|&v| v > 0);

        let (trials, unreadable) = store::trials(&state.db, &id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if unreadable > 0 {
            return Err((
                StatusCode::CONFLICT,
                format!("{unreadable} trial record(s) could not be read, so the claim cannot be evaluated."),
            ));
        }

        let (arm_a_tasks, arm_b_tasks) = aggregate_arm_trials(&trials, expected_trials)?;
        let report = ab_efficiency::evaluate_same_model_ab(&meta_a, &meta_b, &arm_a_tasks, &arm_b_tasks, &claim)
            .map_err(|e| match e {
                AbError::InvalidInput(_) | AbError::TooManyTasks => (StatusCode::BAD_REQUEST, e.to_string()),
                AbError::SuiteMismatch | AbError::ModelMismatch | AbError::DuplicateTaskId(_) => {
                    (StatusCode::CONFLICT, e.to_string())
                }
            })?;

        Ok(report_json(&report, &claim))
    })
    .await;

    match result {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err((status, msg))) => json_error(status, &msg),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn cancel_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if runner::cancel(&state.db, &id) {
        runner::audit_cancel(&state.db, &p.label(), &id);
        return Json(json!({ "ok": true })).into_response();
    }
    match store::get_run(&state.db, &id) {
        Ok(Some(_)) => json_error(StatusCode::CONFLICT, "That run is not going."),
        Ok(None) => not_found(),
        Err(e) => internal(e),
    }
}
