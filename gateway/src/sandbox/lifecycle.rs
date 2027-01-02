//! Background commands (issue #66): start a command that keeps running
//! across tool turns, read its output while it runs, stop it, and have it
//! ended by a timeout.
//!
//! Every background command goes through the same gates as
//! `/api/sandbox/exec` (`sandbox::authorize`: source trust, workspace
//! canary, ReadOnly policy, owner approval by public `approval_id`, consumed
//! once; the approval code never goes back to the requester), then runs in
//! the OS sandbox (`run_isolated_opts` with `require_confinement`: Windows
//! AppContainer, bubblewrap or Seatbelt; never unconfined). Background
//! commands have no network at all, including localhost, so a dev server
//! started here cannot be reached from the browser or from other commands.
//!
//! Identity comes from the bearer token (`Principal`), never from the body:
//! the actor is the principal's label; an agent acts only in its own chat
//! session. Each command records the principal that started it and that
//! principal's ancestors (helpers, #27). An agent sees and stops only the
//! commands it started and those of its own helpers (below it), not those
//! of another agent in the same chat or of the owner; the owner sees and
//! stops all of them. Stopping is never charged to the call budget, so an
//! agent that is out of calls can still stop its own command.
//!
//! Revocation and expiry (#73): revoking an agent stops every running
//! command of that agent and of every helper below it (the whole process
//! tree, recorded in GateLog and the audit log as stopped by revocation).
//! A periodic reaper, and every list, stop and start request, also checks
//! each running command's principal and ancestors in the database, so a
//! token that expired, or was revoked outside this process, ends its
//! commands too.
//!
//! GateLog: an `intent` row is written before the command starts (nothing
//! runs if that fails) and finished exactly once with the real outcome
//! (`done` for a normal exit, `failed` for a stop, timeout, launch error or
//! an aborted runner). If that finish cannot be written (retried once, only
//! while the row is still `intent`), the job shows `outcome_recorded:
//! false` with the reason, an audit row `gatelog_unrecorded` is written and
//! an error is logged; the row stays `intent` (unknown on replay).

use super::{
    active_sandbox_tier, agent_home_dir, approval_action_hash_at, authorize, finish_journal, persisted_command, redact_persisted,
    GATELOG_UNRECORDED_NOTE,
    run_isolated_opts, validate_command_args_confined, validate_run_env, workspace_head_or_refuse, Authz, BgCommand, OutputTail, RunOptions,
    SandboxMode, SandboxTierInfo, ToolExecRequest, ApprovalPolicy,
};
use crate::db::Database;
use crate::principal::{json_error, Principal};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Tool name bound into the approval hash and GateLog. Not in `EXEC_TOOLS`:
/// `/api/sandbox/exec` refuses it.
pub const BG_TOOL: &str = "shell_bg";
pub const MAX_BG_PER_SESSION: usize = 3;
pub const MAX_BG_TOTAL: usize = 8;
pub const DEFAULT_BG_TIMEOUT_SECS: u64 = 120;
pub const MAX_BG_TIMEOUT_SECS: u64 = 600;
/// Bytes kept per stream (the most recent ones).
pub const MAX_BG_OUTPUT_BYTES: usize = 64 * 1024;
/// Finished commands kept per session for reading their output.
pub const MAX_FINISHED_PER_SESSION: usize = 10;
/// Finished commands are forgotten after this long.
pub const FINISHED_KEEP: Duration = Duration::from_secs(30 * 60);
pub const MAX_ARGV: usize = 64;
pub const MAX_ARG_BYTES: usize = 4096;

/// Shown with every background command (API and UI).
pub const NO_NETWORK_NOTE: &str = "Background commands run in the sandbox with no network at all, including localhost: a dev server started here cannot be opened in your browser or reached by other commands.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BgState {
    /// Slot reserved, checks and approval in progress (not listed).
    Starting,
    Running,
    /// Stop requested; the command is being ended.
    Stopping,
    Exited,
    Stopped,
    TimedOut,
    Failed,
}

impl BgState {
    fn is_active(self) -> bool {
        matches!(self, BgState::Starting | BgState::Running | BgState::Stopping)
    }
}

/// Why a command was stopped before it finished on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopCause {
    /// A stop request (the agent itself, its parent, or the owner).
    Request,
    /// The agent that started it, or an agent above it, was revoked.
    Revoked,
    /// The token of the agent that started it, or of one above it, expired.
    Expired,
    /// The gateway is shutting down.
    Shutdown,
}

impl StopCause {
    fn reason(self) -> &'static str {
        match self {
            StopCause::Request => "Stopped on request; the command and everything it started were ended.",
            StopCause::Revoked => "Stopped because the agent that started it (or an agent above it) was revoked; the command and everything it started were ended.",
            StopCause::Expired => "Stopped because the token of the agent that started it (or of an agent above it) expired; the command and everything it started were ended.",
            StopCause::Shutdown => "Stopped because the gateway is shutting down; the command and everything it started were ended.",
        }
    }
    fn audit_outcome(self) -> &'static str {
        match self {
            StopCause::Request => "stop_requested",
            StopCause::Revoked => "stopped_revoked",
            StopCause::Expired => "stopped_expired",
            StopCause::Shutdown => "stopped_shutdown",
        }
    }
}

/// Who is looking at (or stopping) background commands.
#[derive(Debug, Clone, Copy)]
pub enum Viewer<'a> {
    /// Sees everything (optionally one chat session).
    Owner { session: Option<&'a str> },
    /// Sees the commands it started and those of its helpers.
    Agent { id: &'a str, session: &'a str },
}

impl<'a> Viewer<'a> {
    pub fn of(p: &'a Principal, owner_session: Option<&'a str>) -> Self {
        match p.as_agent() {
            Some(a) => Viewer::Agent { id: &a.id, session: &a.session_id },
            None => Viewer::Owner { session: owner_session },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BgView {
    pub id: String,
    pub session_id: String,
    /// Redacted for display.
    pub argv: Vec<String>,
    pub state: BgState,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub timeout_secs: u64,
    pub sandbox_mode: SandboxMode,
    pub actor: String,
    pub gatelog_run_id: String,
    pub gatelog_step: Option<i64>,
    /// `None` while running; `Some(false)` if GateLog could not record the
    /// outcome (the reason then says so), `Some(true)` once it is recorded.
    pub outcome_recorded: Option<bool>,
    pub reason: String,
    pub network: &'static str,
    /// Principal id of the agent that started it (`None`: the owner).
    pub principal_id: Option<String>,
    /// Set when it was stopped before finishing on its own.
    pub stopped_by: Option<StopCause>,
}

struct Job {
    view: BgView,
    /// The starting agent's ancestors, nearest first (empty for the owner
    /// and owner-issued agents).
    ancestors: Vec<String>,
    cancel: Arc<AtomicBool>,
    tail: OutputTail,
    finished: Option<Instant>,
}

impl Job {
    fn visible_to(&self, v: &Viewer) -> bool {
        match v {
            Viewer::Owner { session } => session.map(|s| self.view.session_id == s).unwrap_or(true),
            Viewer::Agent { id, session } => {
                self.view.session_id == *session
                    && (self.view.principal_id.as_deref() == Some(*id) || self.ancestors.iter().any(|a| a == id))
            }
        }
    }

    /// Started by `id` or by a helper below it.
    fn in_subtree_of(&self, id: &str) -> bool {
        self.view.principal_id.as_deref() == Some(id) || self.ancestors.iter().any(|a| a == id)
    }

    /// Signal the runner to end the command. True if this call stopped it
    /// (it was starting or running and had no stop cause yet).
    fn request_stop(&mut self, cause: StopCause) -> bool {
        if !matches!(self.view.state, BgState::Starting | BgState::Running) || self.view.stopped_by.is_some() {
            return false;
        }
        self.cancel.store(true, Ordering::SeqCst);
        self.view.stopped_by = Some(cause);
        if self.view.state == BgState::Running {
            self.view.state = BgState::Stopping;
        }
        true
    }
}

#[derive(Clone, Default)]
pub struct BgProcessManager {
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    shutting_down: Arc<AtomicBool>,
}

fn lock(m: &Mutex<HashMap<String, Job>>) -> std::sync::MutexGuard<'_, HashMap<String, Job>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn clean(bytes: &[u8]) -> String {
    redact_persisted(&String::from_utf8_lossy(bytes))
}

impl BgProcessManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget finished commands that are old, or beyond the per-session
    /// limit (oldest first). Called with the lock held.
    fn evict(map: &mut HashMap<String, Job>) {
        map.retain(|_, j| j.finished.map(|t| t.elapsed() < FINISHED_KEEP).unwrap_or(true));
        let mut by_session: HashMap<String, Vec<(Instant, String)>> = HashMap::new();
        for (id, j) in map.iter() {
            if let Some(t) = j.finished {
                by_session.entry(j.view.session_id.clone()).or_default().push((t, id.clone()));
            }
        }
        for (_, mut v) in by_session {
            if v.len() > MAX_FINISHED_PER_SESSION {
                v.sort();
                for (_, id) in v.iter().take(v.len() - MAX_FINISHED_PER_SESSION) {
                    map.remove(id);
                }
            }
        }
    }

    /// Check the limits and insert the job under one lock, before anything
    /// runs, so two requests cannot both take the last slot and a fast
    /// command cannot finish before its entry exists.
    fn reserve(&self, view: BgView, ancestors: Vec<String>, cancel: Arc<AtomicBool>, tail: OutputTail) -> Result<(), String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("The gateway is shutting down; no new background commands.".into());
        }
        let mut map = lock(&self.jobs);
        Self::evict(&mut map);
        let active = map.values().filter(|j| j.view.state.is_active());
        let (mut total, mut mine) = (0usize, 0usize);
        for j in active {
            total += 1;
            if j.view.session_id == view.session_id {
                mine += 1;
            }
        }
        if mine >= MAX_BG_PER_SESSION {
            return Err(format!(
                "This chat already has {} background commands running. Stop one first.",
                MAX_BG_PER_SESSION
            ));
        }
        if total >= MAX_BG_TOTAL {
            return Err(format!("{} background commands are already running. Stop one first.", MAX_BG_TOTAL));
        }
        map.insert(view.id.clone(), Job { view, ancestors, cancel, tail, finished: None });
        Ok(())
    }

    fn release(&self, id: &str) {
        lock(&self.jobs).remove(id);
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Job)) {
        if let Some(j) = lock(&self.jobs).get_mut(id) {
            f(j);
        }
    }

    fn render(j: &Job) -> BgView {
        let mut v = j.view.clone();
        if j.finished.is_none() {
            v.stdout = clean(&j.tail.stdout_bytes());
            v.stderr = clean(&j.tail.stderr_bytes());
        }
        v
    }

    /// Every command (optionally of one chat session), as the owner sees
    /// them, newest first. Commands still being checked are not listed.
    pub fn list(&self, session: Option<&str>) -> Vec<BgView> {
        self.list_for(&Viewer::Owner { session })
    }

    /// Commands visible to `viewer`, newest first.
    pub fn list_for(&self, viewer: &Viewer) -> Vec<BgView> {
        let mut map = lock(&self.jobs);
        Self::evict(&mut map);
        let mut out: Vec<BgView> = map
            .values()
            .filter(|j| j.view.state != BgState::Starting)
            .filter(|j| j.visible_to(viewer))
            .map(Self::render)
            .collect();
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        out
    }

    /// Ask a command to stop. Only signals: the state is `stopping` until
    /// the runner has really ended the process (then `stopped`). `None` if
    /// no command with this id is visible to `viewer`.
    pub fn stop(&self, id: &str, viewer: &Viewer) -> Option<BgView> {
        let mut map = lock(&self.jobs);
        let j = map.get_mut(id)?;
        if j.view.state == BgState::Starting || !j.visible_to(viewer) {
            return None;
        }
        j.request_stop(StopCause::Request);
        Some(Self::render(j))
    }

    /// Stop every command started by principal `id` or by a helper below
    /// it (revocation). Returns the commands this call stopped.
    pub fn stop_subtree(&self, id: &str, cause: StopCause) -> Vec<BgView> {
        let mut map = lock(&self.jobs);
        map.values_mut()
            .filter(|j| j.in_subtree_of(id))
            .filter_map(|j| j.request_stop(cause).then(|| Self::render(j)))
            .collect()
    }

    /// Check the principal (and ancestors) of every running agent command
    /// in the database, and stop those whose agent, or an agent above it,
    /// was revoked or has expired. Each stop is written to the audit log.
    /// A database error stops nothing (logged; the next check retries), and
    /// such a token is refused at the door anyway.
    pub fn reap(&self, db: &Database) -> Vec<BgView> {
        let candidates: Vec<(String, Vec<String>)> = lock(&self.jobs)
            .iter()
            .filter(|(_, j)| matches!(j.view.state, BgState::Starting | BgState::Running) && j.view.stopped_by.is_none())
            .filter_map(|(id, j)| {
                let p = j.view.principal_id.clone()?;
                Some((id.clone(), std::iter::once(p).chain(j.ancestors.iter().cloned()).collect()))
            })
            .collect();
        let mut stopped = Vec::new();
        for (id, chain) in candidates {
            let cause = match crate::principal::chain_state(db, &chain) {
                Ok(crate::principal::ChainState::Live) => continue,
                Ok(crate::principal::ChainState::Revoked) => StopCause::Revoked,
                Ok(crate::principal::ChainState::Expired) => StopCause::Expired,
                Err(e) => {
                    tracing::warn!(error = %e, command = %id, "could not check a background command's agent; will retry");
                    continue;
                }
            };
            let view = lock(&self.jobs).get_mut(&id).and_then(|j| j.request_stop(cause).then(|| Self::render(j)));
            if let Some(v) = view {
                audit_stop(db, &v, "gateway", cause);
                stopped.push(v);
            }
        }
        stopped
    }

    /// Run `reap` every `every` until the gateway stops.
    pub fn spawn_reaper(&self, db: Database, every: Duration) -> tokio::task::JoinHandle<()> {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if mgr.shutting_down.load(Ordering::SeqCst) {
                    return;
                }
                mgr.reap(&db);
            }
        })
    }

    fn stop_cause(&self, id: &str) -> Option<StopCause> {
        lock(&self.jobs).get(id).and_then(|j| j.view.stopped_by)
    }

    /// Stop everything (gateway shutdown) and wait up to `wait` for the
    /// runners to record their outcome.
    pub async fn shutdown(&self, wait: Duration) {
        self.shutting_down.store(true, Ordering::SeqCst);
        {
            let mut map = lock(&self.jobs);
            for j in map.values_mut() {
                j.request_stop(StopCause::Shutdown);
                // Also anything already stopping or not yet marked.
                j.cancel.store(true, Ordering::SeqCst);
            }
        }
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if !lock(&self.jobs).values().any(|j| j.view.state.is_active()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Audit row for a command stopped because the owner revoked its agent.
pub fn audit_revoked_stop(db: &Database, v: &BgView) {
    audit_stop(db, v, "owner", StopCause::Revoked);
}

/// How often the reaper checks running commands' agents (expiry, and
/// revocations made outside this process).
pub const REAP_EVERY: Duration = Duration::from_secs(5);

/// Audit row for a stop: who asked (`by`) and why.
fn audit_stop(db: &Database, v: &BgView, by: &str, cause: StopCause) {
    let _ = db.record_audit(
        &v.session_id,
        by,
        "shell_bg_stop",
        &v.id,
        &format!("{:?}", v.sandbox_mode),
        None,
        None,
        cause.audit_outcome(),
        &format!(
            "{} Started by {} (principal {}).",
            match cause {
                StopCause::Request => "Stop requested; the command is ended together with everything it started.",
                other => other.reason(),
            },
            v.actor,
            v.principal_id.as_deref().unwrap_or("owner")
        ),
    );
}

/// Finishes the GateLog row exactly once. If the runner is dropped before
/// `finish` (panic or abort), the row is closed as `failed` and the job is
/// marked failed, so nothing stays `intent`/`running` forever.
struct FinishGuard {
    db: Database,
    mgr: BgProcessManager,
    id: String,
    run_id: String,
    step: i64,
    armed: bool,
    audit: AuditCtx,
}

impl FinishGuard {
    /// Close the GateLog row (once). On failure the error is logged
    /// (`finish_journal`), an audit row `gatelog_unrecorded` is written, and
    /// the returned note must be shown on the job: nothing may claim the
    /// outcome was recorded.
    fn finish(&mut self, state: &str, result: &Value) -> Result<(), String> {
        if !self.armed {
            return Ok(());
        }
        self.armed = false;
        finish_journal(&self.db, &self.run_id, self.step, state, &result.to_string()).map_err(|e| {
            let note = format!("{} ({})", GATELOG_UNRECORDED_NOTE, e);
            let audit = &self.audit;
            let _ = self.db.record_audit(
                &audit.session_id,
                &audit.actor,
                BG_TOOL,
                &audit.command,
                &audit.mode,
                None,
                None,
                "gatelog_unrecorded",
                &format!("{} Background command {}, step {}#{}.", note, self.id, self.run_id, self.step),
            );
            note
        })
    }
}

/// What the audit row for an unrecorded outcome names.
struct AuditCtx {
    session_id: String,
    actor: String,
    command: String,
    mode: String,
}

/// Apply a finished state to the job, with `recorded` telling whether
/// GateLog holds the outcome (`Err` carries the note to show).
fn finish_view(j: &mut Job, recorded: &Result<(), String>) {
    j.view.outcome_recorded = Some(recorded.is_ok());
    if let Err(note) = recorded {
        j.view.reason = if j.view.reason.is_empty() { note.clone() } else { format!("{} {}", j.view.reason, note) };
    }
    j.view.finished_at = Some(Utc::now().to_rfc3339());
    j.finished = Some(Instant::now());
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        if self.armed {
            let reason = "The background runner ended without finishing normally (it panicked or was aborted). The command was stopped.";
            let recorded = self.finish("failed", &json!({ "status": "failed", "reason": reason }));
            self.mgr.update(&self.id, |j| {
                j.cancel.store(true, Ordering::SeqCst);
                j.view.state = BgState::Failed;
                j.view.reason = reason.into();
                finish_view(j, &recorded);
            });
        }
    }
}

/// Body of `POST /api/sandbox/bg/spawn`. `actor` and `source_trust` are
/// accepted only because the identity layer writes them into agent bodies;
/// the handler derives both from the token.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BgSpawnBody {
    pub session_id: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub sandbox_mode: SandboxMode,
    #[serde(default)]
    pub approval_policy: Option<ApprovalPolicy>,
    #[serde(default)]
    pub approval_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    actor: Option<Value>,
    #[serde(default)]
    source_trust: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BgStopBody {
    id: String,
    /// Written by the identity layer for agents; the token decides.
    #[serde(default)]
    #[allow(dead_code)]
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    session_id: Option<String>,
}

fn validate_argv(ws: &Path, argv: &[String]) -> Result<(), String> {
    if argv.is_empty() || argv[0].trim().is_empty() {
        return Err("'argv' must start with the program to run.".into());
    }
    if argv.len() > MAX_ARGV {
        return Err(format!("At most {} arguments.", MAX_ARGV));
    }
    for a in argv {
        if a.len() > MAX_ARG_BYTES {
            return Err(format!("Each argument must be at most {} bytes.", MAX_ARG_BYTES));
        }
        if a.contains(['\0', '\n', '\r']) {
            return Err("Arguments cannot contain NUL or line breaks.".into());
        }
    }
    let parts: Vec<&str> = argv.iter().map(String::as_str).collect();
    // What cmd.exe runs for itself: refused here, so that the owner is not
    // asked to approve a list that the launch would then turn down.
    #[cfg(target_os = "windows")]
    if matches!(parts[0], "echo" | "mkdir") {
        super::win_appcontainer::builtin_list_words(parts[0], &parts[1..]).map_err(|why| format!("{}.", why))?;
    }
    validate_command_args_confined(ws, &parts)
}

fn bad(msg: impl Into<String>) -> Response {
    json_error(StatusCode::BAD_REQUEST, &format!("{} Nothing was run.", msg.into()))
}

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/sandbox/bg", get(list_handler))
        .route("/sandbox/bg/spawn", post(spawn_handler))
        .route("/sandbox/bg/stop", post(stop_handler))
}

async fn list_handler(
    principal: Principal,
    State(state): State<crate::api::AppState>,
    Query(q): Query<ListQuery>,
) -> Response {
    // Every poll also ends commands of revoked or expired agents.
    state.bg_procs.reap(&state.db);
    // The query string narrows the owner's view only; an agent's view comes
    // from its token.
    let viewer = Viewer::of(&principal, q.session_id.as_deref());
    Json(json!({ "commands": state.bg_procs.list_for(&viewer), "note": NO_NETWORK_NOTE })).into_response()
}

async fn stop_handler(
    principal: Principal,
    State(state): State<crate::api::AppState>,
    body: axum::body::Bytes,
) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else { return bad("The body must be JSON.") };
    let Ok(v) = crate::tools::json::parse_strict(text) else { return bad("The body must be one JSON object.") };
    let Ok(req) = serde_json::from_value::<BgStopBody>(v) else {
        return bad("Send {\"id\": \"<background command id>\"}.");
    };
    state.bg_procs.reap(&state.db);
    match state.bg_procs.stop(&req.id, &Viewer::of(&principal, None)) {
        Some(view) => {
            audit_stop(&state.db, &view, &principal.label(), StopCause::Request);
            Json(json!({ "command": view, "note": "Stopping: the state changes to \"stopped\" once the command and everything it started have ended." }))
                .into_response()
        }
        None => json_error(StatusCode::NOT_FOUND, "No background command with this id."),
    }
}

async fn spawn_handler(
    principal: Principal,
    State(state): State<crate::api::AppState>,
    body: axum::body::Bytes,
) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else { return bad("The body must be JSON.") };
    let Ok(v) = crate::tools::json::parse_strict(text) else {
        return bad("The body must be one JSON object without repeated keys.");
    };
    if v.get("approval_code").is_some_and(|c| !c.is_null()) {
        return json_error(
            StatusCode::FORBIDDEN,
            "Approval codes are entered only in the owner's approvals inbox. Send \"approval_id\" after the owner approves. Nothing was run.",
        );
    }
    let body: BgSpawnBody = match serde_json::from_value(v) {
        Ok(b) => b,
        Err(e) => {
            return bad(format!(
                "Expected session_id, argv (array of strings), sandbox_mode, and optionally timeout_secs, env, approval_policy, approval_id ({}).",
                e
            ))
        }
    };
    state.bg_procs.reap(&state.db);
    let main_ws = state.config.data_dir.join("workspace");
    let _ = std::fs::create_dir_all(&main_ws);
    // Same rule as /api/sandbox/exec and /api/tools/call (#81): an agent with
    // its own worktree runs there; a deleted or broken one is refused, never
    // a silent fallback to the main workspace.
    let ws = match crate::worktrees::agent_lifecycle::exec_workspace(&state.db, &main_ws, &principal) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let (code, v) = spawn(&state.bg_procs, &state.db, &state.config.data_dir, &ws, &principal, body).await;
    (code, Json(v)).into_response()
}

/// Server-derived source trust: agents are `agent`, the owner is `user`;
/// either may mark its input as untrusted (stricter), never the reverse.
fn derived_trust(p: &Principal, claimed: Option<&str>) -> String {
    match claimed {
        Some(t @ ("untrusted_web" | "untrusted_tool")) => t.to_string(),
        _ if p.is_owner() => "user".into(),
        _ => "agent".into(),
    }
}

pub(crate) async fn spawn(
    mgr: &BgProcessManager,
    db: &Database,
    data_dir: &Path,
    ws: &Path,
    principal: &Principal,
    body: BgSpawnBody,
) -> (StatusCode, Value) {
    let err = |code: StatusCode, msg: String| (code, json!({ "error": msg, "executed": false }));
    let tier = active_sandbox_tier();
    if !tier.filesystem_confined {
        return err(
            StatusCode::FORBIDDEN,
            "This computer has no OS sandbox for commands, so background commands are refused. Nothing was run.".into(),
        );
    }
    // The token decides the session for agents (the identity layer already
    // refused a different one); the owner names an existing chat session.
    let session_id = match principal.as_agent() {
        Some(a) => a.session_id.clone(),
        None => body.session_id.clone(),
    };
    match db.get_session(&session_id) {
        Ok(Some(_)) => {}
        Ok(None) => return err(StatusCode::NOT_FOUND, "No chat session has this id. Nothing was run.".into()),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    if let Err(e) = validate_argv(ws, &body.argv) {
        return err(StatusCode::BAD_REQUEST, format!("{} Nothing was run.", e));
    }
    let env: Vec<(String, String)> = body.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    if let Err(e) = validate_run_env(&env) {
        return err(StatusCode::BAD_REQUEST, format!("{} Nothing was run.", e));
    }
    let timeout_secs = body.timeout_secs.unwrap_or(DEFAULT_BG_TIMEOUT_SECS).clamp(1, MAX_BG_TIMEOUT_SECS);
    let command = serde_json::to_string(&BgCommand { argv: body.argv.clone(), timeout_secs, env: body.env.clone() })
        .unwrap_or_default();
    // `actor` (the label) is what the audit log and the list show;
    // `req.actor` is the server-derived requester the approval is bound to
    // (`owner` / `agent:<id>`, part of the approval action hash), so agent B
    // in the same chat cannot use an approval agent A asked for.
    let actor = principal.label();
    let req = ToolExecRequest {
        session_id: session_id.clone(),
        actor: principal.binding_actor(),
        tool_name: BG_TOOL.into(),
        command,
        source_trust: derived_trust(principal, body.source_trust.as_deref()),
        sandbox_mode: body.sandbox_mode.clone(),
        approval_policy: body.approval_policy.clone().unwrap_or(ApprovalPolicy::Granular),
        approval_code: None,
        approver: None,
    };

    // Reserve the slot first, so an approval is never used up by a request
    // that then hits the limit.
    let id = format!("bg-{}", uuid::Uuid::new_v4().simple());
    let cancel = Arc::new(AtomicBool::new(false));
    let tail = OutputTail::new(MAX_BG_OUTPUT_BYTES);
    let run_id = format!("session:{}", session_id);
    let view = BgView {
        id: id.clone(),
        session_id: session_id.clone(),
        argv: body.argv.iter().map(|a| redact_persisted(a)).collect(),
        state: BgState::Starting,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        started_at: Utc::now().to_rfc3339(),
        finished_at: None,
        timeout_secs,
        sandbox_mode: req.sandbox_mode.clone(),
        actor: actor.clone(),
        gatelog_run_id: run_id.clone(),
        gatelog_step: None,
        outcome_recorded: None,
        reason: String::new(),
        network: "none (not even localhost)",
        principal_id: principal.as_agent().map(|a| a.id.clone()),
        stopped_by: None,
    };
    let principal_id = view.principal_id.clone();
    let ancestors = principal.as_agent().map(|a| a.lineage.ancestors.clone()).unwrap_or_default();
    if let Err(e) = mgr.reserve(view, ancestors, cancel.clone(), tail.clone()) {
        return err(StatusCode::TOO_MANY_REQUESTS, format!("{} Nothing was run.", e));
    }

    let audit_cmd = persisted_command(&req);
    let mode_str = format!("{:?}", req.sandbox_mode);
    // #27: same HEAD binding as /api/sandbox/exec. HEAD is read once; the
    // approval check and the GateLog key both use it, so a commit made after
    // the owner approved makes the approval not match and nothing starts.
    let head = match workspace_head_or_refuse(db, ws, &req, &audit_cmd, &mode_str, &tier) {
        Ok(Ok(h)) => h,
        Ok(Err(r)) => {
            mgr.release(&id);
            let mut v = serde_json::to_value(&r).unwrap_or(Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.insert("note".into(), Value::String(NO_NETWORK_NOTE.into()));
            }
            return (StatusCode::OK, v);
        }
        Err(e) => {
            mgr.release(&id);
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    };
    let action_hash = approval_action_hash_at(&req, ws, &head.hash_marker());
    let (approved_id, approver) =
        match authorize(db, ws, &req, &head, &audit_cmd, &mode_str, &tier, body.approval_id.as_deref()) {
            Ok(Authz::Allowed { approved_id, approver }) => (approved_id, approver),
            Ok(Authz::Refused(r)) => {
                mgr.release(&id);
                let mut v = serde_json::to_value(&r).unwrap_or(Value::Null);
                if let Some(o) = v.as_object_mut() {
                    o.insert("note".into(), Value::String(NO_NETWORK_NOTE.into()));
                }
                return (StatusCode::OK, v);
            }
            Err(e) => {
                mgr.release(&id);
                return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
        };

    let home = match agent_home_dir(data_dir, &session_id) {
        Ok(h) => h,
        Err(e) => {
            mgr.release(&id);
            return err(StatusCode::INTERNAL_SERVER_ERROR, crate::sandbox::whole_line_or(e, |e| format!("Could not prepare the command's home folder ({}). Nothing was run.", e)));
        }
    };

    // GateLog intent before anything runs; nothing runs if it fails.
    let step = match db.journal_intent(&run_id, None, BG_TOOL, &action_hash, approved_id.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            mgr.release(&id);
            let reason = format!("GateLog could not record this command before running it ({}). Nothing was run.", e);
            let _ = db.record_audit(&session_id, &actor, BG_TOOL, &audit_cmd, &mode_str, approved_id.as_deref(), approver.as_deref(), "blocked_journal", &reason);
            return err(StatusCode::CONFLICT, reason);
        }
    };
    let mut guard = FinishGuard {
        db: db.clone(),
        mgr: mgr.clone(),
        id: id.clone(),
        run_id,
        step,
        armed: true,
        audit: AuditCtx { session_id: session_id.clone(), actor: actor.clone(), command: audit_cmd.clone(), mode: mode_str.clone() },
    };
    mgr.update(&id, |j| {
        // Revoked (or expired) while the checks ran: the runner below sees
        // the cancel flag at once and ends the command.
        j.view.state = if j.view.stopped_by.is_some() { BgState::Stopping } else { BgState::Running };
        j.view.gatelog_step = Some(step);
        j.view.reason = format!("Running in the {:?} sandbox. {}", tier.tier, NO_NETWORK_NOTE);
    });
    let started = mgr.list(Some(&session_id)).into_iter().find(|v| v.id == id);

    let opts = RunOptions {
        env,
        home: Some(home),
        timeout: Duration::from_secs(timeout_secs),
        cancel,
        require_confinement: true,
        max_output: MAX_BG_OUTPUT_BYTES,
        tail: Some(tail),
        exact_args: true,
        pipes: None,
    };
    let mgr2 = mgr.clone();
    let db2 = db.clone();
    let ws2: PathBuf = ws.to_path_buf();
    let argv = body.argv.clone();
    let mode = req.sandbox_mode.clone();
    let tier2: SandboxTierInfo = tier.clone();
    tokio::spawn(async move {
        let parts: Vec<&str> = argv.iter().map(String::as_str).collect();
        let res = run_isolated_opts(&tier2.tier, &mode, &ws2, &parts, &opts).await;
        let cause = mgr2.stop_cause(&id);
        let (state, status, exit_code, stdout, stderr, reason) = match res {
            Ok(out) => {
                let so = clean(&out.stdout);
                let se = clean(&out.stderr);
                if out.cancelled {
                    let why = cause.unwrap_or(StopCause::Request).reason().to_string();
                    (BgState::Stopped, "stopped", None, so, se, why)
                } else if out.timed_out {
                    (BgState::TimedOut, "timed_out", None, so, se, format!("Ended after the {}s time limit.", timeout_secs))
                } else {
                    (BgState::Exited, "exited", out.exit_code, so, se, "The command finished.".to_string())
                }
            }
            // Stopped before its command was started.
            Err(e) if e == super::start_check::STOPPED => {
                let why = cause.unwrap_or(StopCause::Request).reason().to_string();
                (BgState::Stopped, "stopped", None, String::new(), e, why)
            }
            Err(e) => (BgState::Failed, "failed", None, String::new(), redact_persisted(&e), redact_persisted(&e)),
        };
        let stopped_by = if state == BgState::Stopped { cause.or(Some(StopCause::Request)) } else { None };
        let result = json!({
            "status": status, "exit_code": exit_code, "stdout": stdout, "stderr": stderr, "reason": reason,
            "stopped_by": stopped_by, "principal_id": principal_id,
        });
        let _ = db2.record_audit(
            &req.session_id,
            &req.actor,
            BG_TOOL,
            &audit_cmd,
            &mode_str,
            approved_id.as_deref(),
            approver.as_deref().or(Some("auto_readonly")),
            status,
            &reason,
        );
        let recorded = guard.finish(if state == BgState::Exited { "done" } else { "failed" }, &result);
        mgr2.update(&id, |j| {
            j.view.state = state;
            j.view.stopped_by = stopped_by;
            j.view.exit_code = exit_code;
            j.view.stdout = stdout;
            j.view.stderr = stderr;
            j.view.reason = reason;
            finish_view(j, &recorded);
        });
    });

    (
        StatusCode::CREATED,
        json!({ "status": "running", "command": started, "note": NO_NETWORK_NOTE }),
    )
}

#[cfg(test)]
mod tests;
