//! "Check what this model can do" (#118).
//!
//! The owner presses a button and TOOL tries fixed requests of its own against
//! the model that runs in the llama.cpp server TOOL started. The requests go
//! through `engine_host::ask`, which keeps the server's key. A result belongs
//! to the model file's hash, the program and the settings it was found with.
//! Nothing else in TOOL acts on a result.
//!
//! Every route is owner only.

mod checks;
mod pictures;
mod run;
mod store;
#[cfg(test)]
pub(crate) mod tests;

use crate::api::AppState;
use crate::engine_host::{self, ask, Host};
use crate::principal::{json_error, OwnerOnly, Principal};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use run::{Active, Limits, Run, Slot};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::OnceLock;

pub(crate) use store::migrate;

const NO_SERVER: &str = "No server is ready. Start one in the llama.cpp panel above and wait until it says Ready.";
const OTHER_FILE: &str = "The server runs another model file than the one this page showed. Look again, then start the check.";
const RUNNING: &str = "A check is already running.";
const UNREADABLE: &str = "TOOL could not read this request.";
const FAILED: &str = "TOOL could not read or write the check results.";

#[derive(Clone, Default)]
struct Checker {
    /// `None`: this gateway's own server.
    host: Option<Host>,
    slot: Slot,
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartCheck {
    /// SHA-256 of the model file, as the page saw it.
    sha256: String,
}

/// How a saved result relates to the server that runs now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Standing {
    Current,
    NoServer,
    OtherFile,
    OtherProgram,
    OtherSettings,
}

fn standing(row: &store::Row, server: Option<&ask::Server>) -> Standing {
    let Some(server) = server else { return Standing::NoServer };
    if row.sha256 != server.sha256 {
        Standing::OtherFile
    } else if row.program != server.program || row.version != server.version {
        Standing::OtherProgram
    } else if row.settings != store::settings_of(server) {
        Standing::OtherSettings
    } else {
        Standing::Current
    }
}

#[derive(Serialize)]
struct ServerShown {
    model_name: String,
    sha256: String,
    program: String,
    version: Option<String>,
}

#[derive(Serialize)]
struct RunShown {
    id: String,
    model_name: String,
    sha256: String,
    program: String,
    version: Option<String>,
    settings: Value,
    state: store::State,
    standing: Standing,
    started_at: String,
    results: Vec<store::CheckResult>,
}

#[derive(Serialize)]
struct View {
    server: Option<ServerShown>,
    /// Id of the run in progress.
    running: Option<String>,
    /// Newest first.
    runs: Vec<RunShown>,
    /// How many older ones are stored and not listed here.
    more: u64,
}

impl Checker {
    fn host(&self) -> Host {
        engine_host::handle(self.host.as_ref())
    }

    fn view(&self, state: &AppState) -> anyhow::Result<View> {
        let server = ask::server(&self.host());
        // Held over the reading, so a row is "running" exactly while its run is.
        let slot = self.slot.lock().unwrap();
        let running = slot.as_ref().map(|a| a.id.clone());
        let runs = store::list(&state.db)?
            .into_iter()
            .map(|row| {
                let standing = standing(&row, server.as_ref());
                let state = match row.state {
                    store::State::Running if running.as_ref() != Some(&row.id) => store::State::EndedEarly,
                    other => other,
                };
                RunShown {
                    id: row.id,
                    model_name: row.model_name,
                    sha256: row.sha256,
                    program: row.program,
                    version: row.version,
                    settings: row.settings,
                    state,
                    standing,
                    started_at: row.started_at,
                    results: row.results,
                }
            })
            .collect::<Vec<_>>();
        let more = store::count(&state.db)?.saturating_sub(runs.len() as u64);
        drop(slot);
        let server = server.map(|s| ServerShown {
            model_name: s.model_name,
            sha256: s.sha256,
            program: s.program,
            version: s.version,
        });
        Ok(View { server, running, runs, more })
    }

    fn answer(&self, state: &AppState, code: StatusCode) -> Response {
        match self.view(state) {
            Ok(view) => (code, Json(view)).into_response(),
            Err(e) => {
                tracing::warn!(error = %e, "could not list engine checks");
                json_error(StatusCode::INTERNAL_SERVER_ERROR, FAILED)
            }
        }
    }

    fn start(&self, state: &AppState, actor: &str, seen: &str) -> Result<(), (StatusCode, String)> {
        let conflict = |why: &str| (StatusCode::CONFLICT, why.to_string());
        let host = self.host();
        let server = ask::server(&host).ok_or_else(|| conflict(NO_SERVER))?;
        if server.sha256 != seen {
            return Err(conflict(OTHER_FILE));
        }
        run::may_send(&state.db, &server).map_err(|why| (StatusCode::CONFLICT, why))?;
        let mut slot = self.slot.lock().unwrap();
        if slot.is_some() {
            return Err(conflict(RUNNING));
        }
        let id = uuid::Uuid::new_v4().to_string();
        store::begin(&state.db, &id, &server).map_err(|e| {
            tracing::warn!(error = %e, "could not start an engine check");
            (StatusCode::INTERNAL_SERVER_ERROR, FAILED.to_string())
        })?;
        let what = json!({ "action": "check", "model": server.model_name, "program": server.program });
        if let Err(e) = state.db.record_audit("engine_check", actor, "engine_check", &what.to_string(), "n/a", None, Some(actor), "ok", "") {
            tracing::warn!(error = %e, "could not write the engine check audit row");
        }
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        *slot = Some(Active { id: id.clone(), cancel });
        let run = Run { db: state.db.clone(), host, server, id, limits: self.limits, cancel: cancelled };
        tokio::spawn(run.go(self.slot.clone()));
        Ok(())
    }
}

async fn view_handler(_: OwnerOnly, State(state): State<AppState>, Extension(checker): Extension<Checker>) -> Response {
    checker.answer(&state, StatusCode::OK)
}

async fn start_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Extension(checker): Extension<Checker>,
    body: Result<Json<StartCheck>, JsonRejection>,
) -> Response {
    let Ok(Json(req)) = body else { return json_error(StatusCode::BAD_REQUEST, UNREADABLE) };
    match checker.start(&state, &Principal::label(&p), &req.sha256) {
        Ok(()) => checker.answer(&state, StatusCode::ACCEPTED),
        Err((code, why)) => json_error(code, &why),
    }
}

async fn cancel_handler(_: OwnerOnly, State(state): State<AppState>, Extension(checker): Extension<Checker>) -> Response {
    if let Some(active) = checker.slot.lock().unwrap().as_ref() {
        let _ = active.cancel.send(true);
    }
    checker.answer(&state, StatusCode::OK)
}

async fn delete_handler(
    _: OwnerOnly,
    State(state): State<AppState>,
    Extension(checker): Extension<Checker>,
    Path(id): Path<String>,
) -> Response {
    if checker.slot.lock().unwrap().as_ref().is_some_and(|a| a.id == id) {
        return json_error(StatusCode::CONFLICT, "That check is still running. Cancel it first.");
    }
    match store::delete(&state.db, &id) {
        Ok(true) => checker.answer(&state, StatusCode::OK),
        Ok(false) => json_error(StatusCode::NOT_FOUND, "That result is not there any more."),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, FAILED),
    }
}

fn routes_with(checker: Checker) -> Router<AppState> {
    Router::new()
        .route("/engine-check", get(view_handler).post(start_handler))
        .route("/engine-check/cancel", post(cancel_handler))
        .route("/engine-check/{id}", delete(delete_handler))
        .layer(Extension(checker))
}

/// The routes over another server, for tests of what runs beside a check.
#[cfg(test)]
pub(crate) fn test_routes(host: Host) -> Router<AppState> {
    routes_with(Checker { host: Some(host), ..Checker::default() })
}

pub fn routes() -> Router<AppState> {
    static CHECKER: OnceLock<Checker> = OnceLock::new();
    routes_with(CHECKER.get_or_init(Checker::default).clone())
}
