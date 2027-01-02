//! External coding agents: Pi (issue #31), availability only.
//!
//! TOOL does not start Pi. Every OS sandbox the gateway uses (Windows
//! AppContainer, bubblewrap, Seatbelt) blocks all network, including
//! localhost, so a confined Pi could not reach any model; and a per-user npm
//! install of Pi cannot load inside the Windows AppContainer. Running Pi
//! needs a brokered model channel that enforces Local Only and hands the
//! agent a scoped credential. That is an owner design decision and is not
//! built here. Until then this module only describes Pi and reports, in
//! plain words, why it cannot run.
//!
//! What is deliberately absent: no launch route, no spawn function, no
//! network capability, no gateway token or provider key in any child
//! environment.
//!
//! Runs of a program the owner names are in `run`: so far the owner's switch
//! and the check before a start (`docs/agent-runs.md`).
//!
//! `GET /api/agents/external/adapters` only describes Pi; it never starts a
//! process. `POST /api/agents/external/adapters/probe` runs `pi --version`
//! once in the OS sandbox (`run_isolated_opts` with `require_confinement`,
//! empty environment, gateway-owned home, empty work folder) and reports
//! exactly what happened. Both are owner-only (not in
//! `principal::AGENT_ROUTES`, and the handlers take `OwnerOnly`). A probe
//! that succeeds still leaves Pi not runnable.
//!
//! The probe is audited fail-closed: an `intent` audit row is written before
//! anything runs, and if that write fails nothing runs. After the run an
//! outcome row is written; if that write fails the response says so
//! (`outcome_recorded: false` with the error) and the gateway logs it at
//! `error` level. The probe never claims a recorded outcome it did not write.

mod run;

use crate::principal::OwnerOnly;
use crate::sandbox::{
    active_sandbox_tier, agent_home_dir, redact_persisted, run_isolated_opts, LaunchOutput, RunOptions, SandboxMode,
    SandboxTierInfo,
};
use axum::{
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use serde_json::json;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The npm package that provides the `pi` command.
pub const PI_NPM_PACKAGE: &str = "@earendil-works/pi-coding-agent";
pub const PI_BINARY: &str = "pi";
pub const PROBE_ARGV: &[&str] = &[PI_BINARY, "--version"];
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Bytes of probe output kept per stream.
pub const PROBE_MAX_OUTPUT: usize = 4096;
/// Session id hashed into the probe's gateway-owned home folder.
const PROBE_HOME_SESSION: &str = "external-agent-probe";
/// Empty folder (under the data dir) the probe runs in; never the user's workspace.
const PROBE_WORKSPACE_DIR: &str = "external-agent-probe";
/// Audit `tool_name` for probe rows.
pub const PROBE_AUDIT_TOOL: &str = "external_agent_probe";
/// Audit `outcome` of the row written before the probe runs.
pub const PROBE_INTENT_OUTCOME: &str = "intent";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AdapterDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub npm_package: &'static str,
    pub binary: &'static str,
}

pub fn pi_descriptor() -> AdapterDescriptor {
    AdapterDescriptor {
        id: "pi",
        display_name: "Pi coding agent",
        npm_package: PI_NPM_PACKAGE,
        binary: PI_BINARY,
    }
}

/// What happened when `pi --version` was tried in the OS sandbox.
#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub command: String,
    /// True if a process was started; false if it was refused or failed to launch.
    pub started: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    /// Why nothing was started, if so.
    pub error: Option<String>,
    /// Id of the audit row written before the probe ran (None if that write
    /// failed, in which case nothing ran).
    pub audit_id: Option<String>,
    /// True only if the outcome row was written to the audit log.
    pub outcome_recorded: bool,
    /// Why the outcome could not be written, if so.
    pub outcome_record_error: Option<String>,
    pub sandbox: SandboxTierInfo,
    pub note: &'static str,
}

const PROBE_NOTE: &str =
    "This only shows whether the pi program starts inside the sandbox. Even if it does, TOOL does not run Pi.";

#[derive(Debug, Clone, Serialize)]
pub struct Availability {
    /// Always false: TOOL has no way to run Pi safely yet.
    pub runnable: bool,
    pub reasons: Vec<String>,
    pub probe: Option<ProbeReport>,
}

/// Plain-language reasons Pi cannot run, for this host.
pub fn reasons(tier: &SandboxTierInfo) -> Vec<String> {
    let mut r = vec![
        "TOOL does not start Pi. Every sandbox TOOL uses blocks all network, including this computer's own \
         addresses, so Pi could not reach a model while it is confined."
            .to_string(),
        "Running Pi needs a model channel run by TOOL that enforces Local Only and gives Pi a limited key of its \
         own. The owner has not decided on that design, so it is not built."
            .to_string(),
        "TOOL never gives an agent the gateway's own token, any other token, or a provider key.".to_string(),
    ];
    if cfg!(target_os = "windows") {
        r.push(
            "On Windows, Pi installed per user with npm cannot load inside the AppContainer sandbox.".to_string(),
        );
    }
    if !tier.filesystem_confined {
        r.push("This computer has no OS sandbox for commands, so TOOL would refuse to start Pi in any case.".to_string());
    }
    r
}

/// Availability of Pi. Never runnable, whatever the probe found.
pub fn availability(tier: &SandboxTierInfo, probe: Option<ProbeReport>) -> Availability {
    Availability { runnable: false, reasons: reasons(tier), probe }
}

/// Options for the probe: no extra environment at all (the sandbox sets
/// only its own fixed variables), a gateway-owned home, confinement
/// required, short timeout, small output.
pub(crate) fn probe_options(home: PathBuf) -> RunOptions {
    let mut o = RunOptions::new(PROBE_TIMEOUT);
    o.env = Vec::new();
    o.home = Some(home);
    o.require_confinement = true;
    o.max_output = PROBE_MAX_OUTPUT;
    o
}

/// Run `argv` the way the probe does. Raw output (tests check it for leaks).
pub(crate) async fn run_probe_raw(data_dir: &Path, argv: &[&str]) -> Result<LaunchOutput, String> {
    let home = agent_home_dir(data_dir, PROBE_HOME_SESSION)
        .map_err(|e| crate::sandbox::whole_line_or(e, |e| format!("Not run: could not prepare the probe's home folder ({}).", e)))?;
    let ws = data_dir.join(PROBE_WORKSPACE_DIR);
    std::fs::create_dir_all(&ws).map_err(|e| format!("Not run: could not prepare the probe folder ({}).", e))?;
    let tier = active_sandbox_tier();
    run_isolated_opts(&tier.tier, &SandboxMode::ReadOnly, &ws, argv, &probe_options(home)).await
}

fn clean(bytes: &[u8]) -> String {
    let s = redact_persisted(&String::from_utf8_lossy(bytes));
    s.chars().take(PROBE_MAX_OUTPUT).collect()
}

fn report_from(command: String, sandbox: SandboxTierInfo, ran: Result<LaunchOutput, String>) -> ProbeReport {
    let base = ProbeReport {
        command,
        started: false,
        exit_code: None,
        timed_out: false,
        stdout: String::new(),
        stderr: String::new(),
        error: None,
        audit_id: None,
        outcome_recorded: false,
        outcome_record_error: None,
        sandbox,
        note: PROBE_NOTE,
    };
    match ran {
        Ok(out) => ProbeReport {
            started: true,
            exit_code: out.exit_code,
            timed_out: out.timed_out,
            stdout: clean(&out.stdout),
            stderr: clean(&out.stderr),
            ..base
        },
        Err(e) => ProbeReport { error: Some(redact_persisted(&e)), ..base },
    }
}

/// Audit-first wrapper around one probe run.
///
/// 1. Write an `intent` audit row. If that fails, `run` is never called and
///    the report says nothing was started and why (fail closed).
/// 2. Call `run`.
/// 3. Write the outcome row (it names the intent row). If that fails, the
///    report carries `outcome_recorded: false` and the error, and the
///    failure is logged at `error` level.
pub(crate) async fn audited_probe<F, Fut>(db: &crate::db::Database, actor: &str, command: &str, run: F) -> ProbeReport
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<LaunchOutput, String>>,
{
    let sandbox = active_sandbox_tier();
    let intent_id = match db.record_audit(
        PROBE_HOME_SESSION,
        actor,
        PROBE_AUDIT_TOOL,
        command,
        "ReadOnly",
        None,
        None,
        PROBE_INTENT_OUTCOME,
        "About to run the probe in the OS sandbox.",
    ) {
        Ok(id) => id,
        Err(e) => {
            let e = redact_persisted(&e.to_string());
            tracing::error!(error = %e, "external agent probe not run: the audit log could not record it first");
            let msg = format!("Not run: the audit log could not record the probe before it started ({}).", e);
            let mut r = report_from(command.to_string(), sandbox, Err(msg.clone()));
            r.outcome_record_error = Some(msg);
            return r;
        }
    };
    let mut report = report_from(command.to_string(), sandbox, run().await);
    report.audit_id = Some(intent_id.clone());
    let outcome = if !report.started {
        "not_started"
    } else if report.timed_out {
        "timed_out"
    } else {
        "exited"
    };
    let detail = report.error.clone().unwrap_or_else(|| match report.exit_code {
        Some(c) => format!("exit code {}", c),
        None => "no exit code".to_string(),
    });
    let reason = format!("{} (intent audit row {})", detail, intent_id);
    match db.record_audit(PROBE_HOME_SESSION, actor, PROBE_AUDIT_TOOL, command, "ReadOnly", None, None, outcome, &reason) {
        Ok(_) => report.outcome_recorded = true,
        Err(e) => {
            let e = redact_persisted(&e.to_string());
            tracing::error!(error = %e, intent = %intent_id, "external agent probe ran but its outcome could not be written to the audit log");
            report.outcome_record_error = Some(format!(
                "The probe ran, but the audit log could not record what happened ({}). Only the 'intent' row {} exists.",
                e, intent_id
            ));
        }
    }
    report
}

/// Try `pi --version` in the OS sandbox, audited first, and report exactly
/// what happened.
pub async fn probe_pi(db: &crate::db::Database, actor: &str, data_dir: &Path) -> ProbeReport {
    let command = PROBE_ARGV.join(" ");
    audited_probe(db, actor, &command, || run_probe_raw(data_dir, PROBE_ARGV)).await
}

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/agents/external/adapters", get(adapters_handler))
        .route("/agents/external/adapters/probe", post(probe_handler))
        .route("/agents/external/registry", get(registry_handler))
        .merge(run::routes())
}

fn adapters_body(probe: Option<ProbeReport>) -> Response {
    let tier = active_sandbox_tier();
    Json(json!({
        "adapters": [{
            "adapter": pi_descriptor(),
            "availability": availability(&tier, probe),
        }],
        "sandbox_tier": tier,
    }))
    .into_response()
}

/// Describe Pi. Never starts a process (query parameters are ignored).
async fn adapters_handler(_owner: OwnerOnly) -> Response {
    adapters_body(None)
}

/// List all cataloged external coding-agent adapters with host availability.
/// Availability-only: never starts a process.
async fn registry_handler(_owner: OwnerOnly) -> Response {
    let tier = active_sandbox_tier();
    let adapters: Vec<_> = crate::agents::external_registry::list_adapters()
        .into_iter()
        .filter_map(|entry| crate::agents::external_registry::evaluate_adapter_availability(entry.id, &tier))
        .collect();
    Json(json!({
        "adapters": adapters,
        "sandbox_tier": tier,
        "brokered_model_channel_built": false,
        "note": "Availability catalog only: TOOL does not launch external coding agents.",
    }))
    .into_response()
}

/// Run the audited probe once. Owner-only POST: starting a process is not a read.
async fn probe_handler(owner: OwnerOnly, State(state): State<crate::api::AppState>) -> Response {
    let report = probe_pi(&state.db, &owner.0.label(), &state.config.data_dir).await;
    adapters_body(Some(report))
}

#[cfg(test)]
mod tests;
