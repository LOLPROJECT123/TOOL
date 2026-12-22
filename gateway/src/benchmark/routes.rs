//! `/api/benchmark/*`. Owner only: runs spend money and replies are model
//! output. Agents, helpers and phones are refused.

use super::plan::{self, Refused, RunRequest};
use super::{runner, sandbox_verifier, stats, store, tasks};
use crate::api::AppState;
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
fn summary(row: &store::RunRow, active: Option<&str>, done_trials: i64) -> Value {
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
    })
}

/// The row and its summary, read while the registry is held.
fn read_run(state: &AppState, id: &str) -> Result<Option<(store::RunRow, Value)>, anyhow::Error> {
    runner::with_active(&state.db, |active| {
        let Some(row) = store::get_run(&state.db, id)? else { return Ok(None) };
        let done = store::trial_count(&state.db, id)?;
        let s = summary(&row, active, done);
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
            out.push(summary(&row, active, store::trial_count(&state.db, &row.id)?));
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
    let trials = match store::trials(&state.db, &id) {
        Ok(t) => t,
        Err(e) => return internal(e),
    };
    let complete = out["status"] == "done";
    let changed = row.provenance["changed"].as_str().unwrap_or_default();
    let per_arm = row.provenance["trials"].as_u64().unwrap_or(0) as u32;
    // Tasks of another suite version would be matched to the wrong prompts.
    let suite = if row.provenance["suite_hash"] == tasks::suite_hash().as_str() { tasks::tasks() } else { Vec::new() };
    out["results"] = stats::results(&suite, &trials, changed, per_arm, complete);
    Json(out).into_response()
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
