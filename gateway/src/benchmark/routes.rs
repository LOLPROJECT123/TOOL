//! `/api/benchmark/*`. Owner only: runs spend money and replies are model
//! output. Agents, helpers and phones are refused.

use super::plan::{self, Refused, RunRequest};
use super::{runner, sandbox_verifier, stats, store, tasks};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{json_error, OwnerOnly};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

const INTERRUPTED: &str = "Interrupted: the gateway stopped before this run finished.";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/benchmark/estimate", post(estimate_handler))
        .route("/benchmark/run", post(start_handler))
        .route("/benchmark/runs", get(list_handler))
        .route("/benchmark/runs/{id}", get(detail_handler))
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
