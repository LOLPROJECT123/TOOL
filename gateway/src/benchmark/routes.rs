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
        .route("/benchmark/table", get(table_handler))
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

/// The most runs in the table over stored runs.
pub const TABLE_RUNS_MAX: usize = 50;

/// One row per arm of the newest runs that are no longer going, from their
/// stored records and trials. Reads the database, nothing else. No run is
/// compared with another: the task set and grader version are returned so
/// that a reader can tell which runs can be.
fn table_of(db: &Database) -> anyhow::Result<Value> {
    let mut rows = runner::with_active(db, |active| {
        store::runs_other_than(db, active.unwrap_or(""), TABLE_RUNS_MAX + 1)
    })?;
    let more = rows.len() > TABLE_RUNS_MAX;
    rows.truncate(TABLE_RUNS_MAX);
    let mut runs = Vec::new();
    for row in rows {
        let p = &row.provenance;
        // Null when the record does not say where the calls went.
        let paid = p["endpoint_kind"].as_str().map(|k| k == "third_party");
        let (trials, unreadable) = store::trials(db, &row.id)?;
        let changed = p["changed"].as_str();
        let arms: Vec<Value> = stats::arm_summaries(&trials, paid == Some(true))
            .into_iter()
            .map(|m| {
                let asked = p["arms"].as_array().and_then(|all| all.iter().find(|a| a["label"] == m["arm"]));
                let setting = asked.zip(changed).and_then(|(a, key)| a["settings"].get(key));
                json!({
                    "arm": m["arm"],
                    "model_id": asked.map(|a| &a["model_id"]),
                    // A recorded null is a skill or adapter that was off.
                    "setting_recorded": setting.is_some(),
                    "setting": setting,
                    "solved": m["solved"],
                    "graded": m["graded"],
                    "cost_per_solved_usd": m["cost_per_solved_usd"],
                    "cost_upper_bound": m["cost_upper_bound"],
                    "usage_not_reported": m["usage_not_reported"],
                    "median_ms": m["median_ms"],
                })
            })
            .collect();
        // This row is not the run going, so one still marked running was cut off.
        let status = if row.status == "running" { "interrupted" } else { row.status.as_str() };
        runs.push(json!({
            "id": row.id, "created_at": row.created_at, "status": status,
            "provider": p["provider"], "model_id": p["model_id"], "changed": changed,
            "suite": p["suite"], "suite_version": p["suite_version"], "suite_hash": p["suite_hash"],
            "grader_version": p["grader_version"], "paid": paid, "unreadable": unreadable, "arms": arms,
        }));
    }
    Ok(json!({ "runs": runs, "more": more }))
}

async fn table_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || table_of(&state.db)).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e.into()),
    }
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

const DEFAULT_MAX_DROP_PP: f64 = 5.0;
/// What a run's record calls the one setting an efficiency claim is about:
/// TOOL's system prompt, off in arm A (the baseline) and on in arm B.
const CLAIM_SETTING: &str = "tool_prompt";

#[derive(Debug, Deserialize)]
struct AbEfficiencyQuery {
    claimed_savings_pct: Option<f64>,
    max_drop_pp: Option<f64>,
}

fn validate_claim_query(q: &AbEfficiencyQuery) -> Result<ClaimSpec, (StatusCode, String)> {
    // Never assumed: the claim is the caller's to name.
    let claimed_savings_pct = q
        .claimed_savings_pct
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Give the claimed saving as claimed_savings_pct.".to_string()))?;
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
    let make = |model_id: &str| ArmMeta {
        suite_name: suite_name.to_string(),
        suite_version,
        provider: provider.to_string(),
        model_id: model_id.to_string(),
    };
    Ok((make(model_a), make(model_b)))
}

/// The tasks of a run that both arms can be compared on.
#[derive(Default)]
struct Matched {
    a: Vec<TaskMeasurement>,
    b: Vec<TaskMeasurement>,
    /// Tasks left out of both arms: not every trial of them was graded.
    left_out: usize,
    /// A kept trial's token count is an upper bound, not a report.
    upper_bound: bool,
}

/// One task of one arm: solved only when every trial passed.
fn measure(task_id: &str, trials: &[&store::Trial]) -> Result<TaskMeasurement, (StatusCode, String)> {
    let bad = || (StatusCode::CONFLICT, format!("The stored figures of task {task_id} are not valid."));
    let mut out = TaskMeasurement { task_id: task_id.to_string(), passed: true, total_tokens: 0, cost_usd: 0.0 };
    for t in trials {
        let input = u64::try_from(t.input_tokens).map_err(|_| bad())?;
        let output = u64::try_from(t.output_tokens).map_err(|_| bad())?;
        out.total_tokens =
            input.checked_add(output).and_then(|n| out.total_tokens.checked_add(n)).ok_or_else(bad)?;
        if !t.cost_usd.is_finite() || t.cost_usd < 0.0 {
            return Err(bad());
        }
        out.cost_usd += t.cost_usd;
        out.passed &= t.outcome == "passed";
    }
    Ok(out)
}

/// A task counts only when both arms hold every trial of it and all of them
/// were graded; otherwise it is left out of both.
fn matched_tasks(trials: &[store::Trial], expected_trials: Option<u64>) -> Result<Matched, (StatusCode, String)> {
    let mut by_task: BTreeMap<&str, [Vec<&store::Trial>; 2]> = BTreeMap::new();
    for t in trials {
        let arm = match t.arm.as_str() {
            "A" => 0,
            "B" => 1,
            _ => continue,
        };
        by_task.entry(t.task_id.as_str()).or_default()[arm].push(t);
    }
    let mut out = Matched::default();
    for (task_id, [a, b]) in by_task {
        let each = expected_trials.unwrap_or(a.len() as u64);
        let fair = each > 0
            && [&a, &b].into_iter().all(|arm| {
                arm.len() as u64 == each && arm.iter().all(|t| t.outcome == "passed" || t.outcome == "failed")
            });
        if !fair {
            out.left_out += 1;
            continue;
        }
        out.a.push(measure(task_id, &a)?);
        out.b.push(measure(task_id, &b)?);
        out.upper_bound |= a.iter().chain(&b).any(|t| !t.usage_reported);
    }
    Ok(out)
}

/// Every recorded setting in which arm B differs from arm A, the model
/// included.
fn arm_differences(provenance: &Value) -> Result<Vec<Value>, (StatusCode, String)> {
    let arm = |label: &str| {
        let arm = provenance["arms"].as_array()?.iter().find(|a| a["label"] == label)?;
        Some((arm["settings"].as_object()?, &arm["model_id"]))
    };
    let (Some((a, a_model)), Some((b, b_model))) = (arm("A"), arm("B")) else {
        return Err((StatusCode::CONFLICT, "This run does not record the settings of both arms.".into()));
    };
    let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let mut out: Vec<Value> = keys
        .into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|k| json!({ "setting": k, "a": a.get(k), "b": b.get(k) }))
        .collect();
    let lower = |m: &Value| m.as_str().map(str::to_lowercase);
    if lower(a_model) != lower(b_model) {
        out.push(json!({ "setting": "model", "a": a_model, "b": b_model }));
    }
    Ok(out)
}

/// Why the two arms are not a pair the claim can be checked on, or `None`.
fn not_comparable(provenance: &Value, differs: &[Value]) -> Option<&'static str> {
    let pair = differs.len() == 1
        && differs[0]["setting"] == CLAIM_SETTING
        && differs[0]["a"] == "off"
        && differs[0]["b"] == "on";
    if !pair {
        return Some(
            "No comparable pair. This check needs two arms that differ only in TOOL's own instructions, A without them and B with them.",
        );
    }
    // More than one other name: the arms may not have been answered by one model.
    (provenance["served_model_ids"].as_array().is_some_and(|ids| ids.len() > 1))
        .then_some("The provider answered with more than one other model name, so the arms may not have used the same model.")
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
        "note": "A task counts as passed in an arm only when all trials of it in that arm passed. A task with a trial that was not graded or ended in an error is left out of both arms.",
    })
}

/// The answer for a finished run whose record and trials can be read.
fn claim_check(
    db: &Database,
    row: &store::RunRow,
    claim: &ClaimSpec,
) -> Result<Value, (StatusCode, String)> {
    let internal = |e: anyhow::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let differs = arm_differences(&row.provenance)?;
    if let Some(reason) = not_comparable(&row.provenance, &differs) {
        return Ok(json!({ "verdict": "cant_compare", "reason": reason, "differs": differs }));
    }
    let (meta_a, meta_b) = extract_same_model_meta(&row.provenance)?;
    let expected_trials = row.provenance["trials"].as_u64().filter(|&v| v > 0);
    let (trials, unreadable) = store::trials(db, &row.id).map_err(internal)?;
    if unreadable > 0 {
        return Err((
            StatusCode::CONFLICT,
            format!("{unreadable} trial record(s) could not be read, so the claim cannot be evaluated."),
        ));
    }
    let matched = matched_tasks(&trials, expected_trials)?;
    if matched.a.is_empty() {
        return Ok(json!({
            "verdict": "no_verdict",
            "reason": "No task was graded in both arms on every trial.",
            "differs": differs,
            "left_out_tasks": matched.left_out,
        }));
    }
    let report = ab_efficiency::evaluate_same_model_ab(&meta_a, &meta_b, &matched.a, &matched.b, claim)
        .map_err(|e| match e {
            AbError::InvalidInput(_) | AbError::TooManyTasks => (StatusCode::BAD_REQUEST, e.to_string()),
            AbError::SuiteMismatch | AbError::ModelMismatch | AbError::DuplicateTaskId(_) => {
                (StatusCode::CONFLICT, e.to_string())
            }
        })?;
    // Null when the record does not say where the calls went.
    let paid = row.provenance["endpoint_kind"].as_str().map(|k| k == "third_party");
    let mut out = report_json(&report, claim);
    out["differs"] = json!(differs);
    out["left_out_tasks"] = json!(matched.left_out);
    out["paid"] = json!(paid);
    out["upper_bound"] = json!(matched.upper_bound);
    if matched.upper_bound {
        // A saving worked out from upper bounds is not a measured one.
        out["verdict"] = json!("no_verdict");
        out["reason"] =
            json!("Some calls did not report their usage, so the token counts are upper bounds and give no verdict.");
        out["overall_token_savings_pct"] = Value::Null;
        out["token_savings_pct_ci_95"] = Value::Null;
    }
    Ok(out)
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

        claim_check(&state.db, &row, &claim)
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
