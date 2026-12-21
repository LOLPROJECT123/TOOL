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
//! environment, no request-supplied Local Only flag.
//!
//! `GET /api/agents/external/adapters` is owner-only (not in
//! `principal::AGENT_ROUTES`, and the handler takes `OwnerOnly`). With
//! `?probe=true` it runs `pi --version` once in the OS sandbox
//! (`run_isolated_opts` with `require_confinement`, empty environment,
//! gateway-owned home, empty work folder) and reports exactly what happened.
//! A probe that succeeds still leaves Pi not runnable.

use crate::principal::OwnerOnly;
use crate::sandbox::{
    active_sandbox_tier, agent_home_dir, redact_persisted, run_isolated_opts, LaunchOutput, RunOptions, SandboxMode,
    SandboxTierInfo,
};
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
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
        .map_err(|e| format!("Not run: could not prepare the probe's home folder ({}).", e))?;
    let ws = data_dir.join(PROBE_WORKSPACE_DIR);
    std::fs::create_dir_all(&ws).map_err(|e| format!("Not run: could not prepare the probe folder ({}).", e))?;
    let tier = active_sandbox_tier();
    run_isolated_opts(&tier.tier, &SandboxMode::ReadOnly, &ws, argv, &probe_options(home)).await
}

fn clean(bytes: &[u8]) -> String {
    let s = redact_persisted(&String::from_utf8_lossy(bytes));
    s.chars().take(PROBE_MAX_OUTPUT).collect()
}

/// Try `pi --version` in the OS sandbox and report exactly what happened.
pub async fn probe_pi(data_dir: &Path) -> ProbeReport {
    let sandbox = active_sandbox_tier();
    let command = PROBE_ARGV.join(" ");
    match run_probe_raw(data_dir, PROBE_ARGV).await {
        Ok(out) => ProbeReport {
            command,
            started: true,
            exit_code: out.exit_code,
            timed_out: out.timed_out,
            stdout: clean(&out.stdout),
            stderr: clean(&out.stderr),
            error: None,
            sandbox,
            note: PROBE_NOTE,
        },
        Err(e) => ProbeReport {
            command,
            started: false,
            exit_code: None,
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(redact_persisted(&e)),
            sandbox,
            note: PROBE_NOTE,
        },
    }
}

pub fn routes() -> Router<crate::api::AppState> {
    Router::new().route("/agents/external/adapters", get(adapters_handler))
}

#[derive(Debug, Deserialize)]
struct AdaptersQuery {
    #[serde(default)]
    probe: bool,
}

async fn adapters_handler(
    owner: OwnerOnly,
    State(state): State<crate::api::AppState>,
    Query(q): Query<AdaptersQuery>,
) -> Response {
    let tier = active_sandbox_tier();
    let probe = if q.probe {
        let report = probe_pi(&state.config.data_dir).await;
        let outcome = if !report.started {
            "not_started"
        } else if report.timed_out {
            "timed_out"
        } else {
            "exited"
        };
        let reason = report.error.clone().unwrap_or_else(|| format!("exit code {:?}", report.exit_code));
        let _ = state.db.record_audit(
            PROBE_HOME_SESSION,
            &owner.0.label(),
            "external_agent_probe",
            &report.command,
            "ReadOnly",
            None,
            None,
            outcome,
            &reason,
        );
        Some(report)
    } else {
        None
    };
    Json(json!({
        "adapters": [{
            "adapter": pi_descriptor(),
            "availability": availability(&tier, probe),
        }],
        "sandbox_tier": tier,
    }))
    .into_response()
}

#[cfg(test)]
mod tests;
