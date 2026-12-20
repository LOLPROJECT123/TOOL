//! Shell timeout & background process lifecycle (GateLog journaled) (issue #66).
//!
//! Security & confinement invariants (fail-closed):
//! - **Real OS sandbox confinement**: Every background command executes inside
//!   `crate::sandbox::run_isolated` (`WindowsAppContainer` with zero network capabilities &
//!   kill-on-close Job Object on Windows, `bwrap --unshare-all` on Linux, `sandbox-exec` on macOS).
//!   Fails closed if no OS sandbox tier is available (`SandboxTier::PolicyOnlyFallback`).
//! - **Verified command-bound approval**: Requires a valid `approval_code` verified via
//!   `db.decide_approval(..., Some(ApprovalBinding { session_id, action_summary }))`.
//! - **Strict argument & prompt-injection validation**: Rejects `untrusted_web`/`untrusted_tool`,
//!   workspace canary tokens, NUL/newlines, `..` traversal, and paths escaping `workspace_dir`.
//! - **Fail-closed GateLog with RAII drop guard**: `journal_intent` is written before launch;
//!   `GateLogFinishGuard` guarantees a matching `journal_finish` on exit, timeout, cancel, or panic.
//! - **Session ownership & reaper**: `stop` enforces matching `owner_session_id`; reaper enforces
//!   `MAX_CONCURRENT_BG_PROCS = 8` and `MAX_BG_LIFETIME_SECS = 600`.

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use crate::egress::{contains_canary, redact_secrets_and_pii};
use crate::sandbox::{
    active_sandbox_tier, resolve_confined_path, run_isolated, SandboxMode, SandboxTier,
    SandboxTierInfo,
};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub const MAX_CONCURRENT_BG_PROCS: usize = 8;
pub const MAX_BG_LIFETIME_SECS: u64 = 600;
pub const MAX_CAPTURED_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgSpawnRequest {
    pub session_id: String,
    pub actor: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub source_trust: String, // user | agent | untrusted_web | untrusted_tool
    pub approval_code: String,
    pub approver: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BgProcState {
    Running,
    Exited,
    TimedOut,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgProcSnapshot {
    pub id: String,
    pub session_id: String,
    pub program: String,
    pub args: Vec<String>,
    pub state: BgProcState,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub timeout_secs: u64,
    pub sandbox_tier: SandboxTierInfo,
}

struct BgJobEntry {
    snapshot: BgProcSnapshot,
    started_instant: Instant,
    handle: Option<JoinHandle<()>>,
}

/// RAII GateLog guard ensuring every `journal_intent` ALWAYS records a `journal_finish`
/// even on cancellation, timeout, error, or panic (zero GateLog leak holes).
struct GateLogFinishGuard {
    db: Database,
    session_id: String,
    job_id: String,
    actor: String,
    action_summary: String,
    final_status: Option<String>,
}

impl GateLogFinishGuard {
    fn new(db: Database, session_id: String, job_id: String, actor: String, action_summary: String) -> Self {
        Self {
            db,
            session_id,
            job_id,
            actor,
            action_summary,
            final_status: None,
        }
    }

    fn mark_finished(&mut self, status: &str) {
        self.final_status = Some(status.to_string());
    }
}

impl Drop for GateLogFinishGuard {
    fn drop(&mut self) {
        let status = self
            .final_status
            .as_deref()
            .unwrap_or("aborted_or_stopped");
        let _ = self.db.record_audit(
            &self.session_id,
            &self.actor,
            "bg_shell_finish",
            &format!("job={} {} -> {}", self.job_id, self.action_summary, status),
            "workspace_write",
            None,
            None,
            status,
            &format!("gatelog finish for job {}", self.job_id),
        );
    }
}

fn validate_program_and_args(workspace_dir: &Path, program: &str, args: &[String]) -> Result<()> {
    let prog = program.trim();
    if prog.is_empty()
        || prog.contains('\0')
        || prog.contains('\n')
        || prog.contains('\r')
        || prog.contains("..")
    {
        return Err(anyhow!("Invalid program name '{}'", program));
    }
    if Path::new(prog).is_absolute() {
        resolve_confined_path(workspace_dir, prog)
            .map_err(|e| anyhow!("Program path '{}' rejected by workspace confinement: {}", prog, e))?;
    }
    for arg in args {
        if arg.contains('\0') || arg.contains('\n') || arg.contains('\r') {
            return Err(anyhow!("Argument contains disallowed NUL or newline character"));
        }
        if contains_canary(arg) {
            return Err(anyhow!("Argument contains workspace canary token; blocked."));
        }
        if arg.contains("..") || Path::new(arg).is_absolute() {
            resolve_confined_path(workspace_dir, arg)
                .map_err(|e| anyhow!("Argument path '{}' rejected by workspace confinement: {}", arg, e))?;
        }
    }
    Ok(())
}

fn cap_and_redact(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let (clean, _) = redact_secrets_and_pii(&raw);
    if clean.len() <= MAX_CAPTURED_OUTPUT_BYTES {
        return clean;
    }
    let mut end = MAX_CAPTURED_OUTPUT_BYTES;
    while end > 0 && !clean.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated at 64KB]", &clean[..end])
}

#[derive(Clone, Default)]
pub struct BgProcessManager {
    jobs: Arc<Mutex<HashMap<String, BgJobEntry>>>,
}

impl BgProcessManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn a background command strictly inside the real OS sandbox (`run_isolated`),
    /// gated by verified command-bound approval, workspace confinement, and fail-closed GateLog.
    pub fn spawn_background(
        &self,
        db: &Database,
        workspace_dir: &Path,
        req: &BgSpawnRequest,
    ) -> Result<BgProcSnapshot> {
        // 1. Fail-closed OS sandbox availability check
        let tier_info = active_sandbox_tier();
        if tier_info.tier == SandboxTier::PolicyOnlyFallback {
            return Err(anyhow!(
                "Refusing to spawn background process without OS sandbox isolation ({}).",
                tier_info.notes
            ));
        }

        // 2. Prompt-injection, canary, and strict arg validation
        if matches!(req.source_trust.as_str(), "untrusted_web" | "untrusted_tool") {
            return Err(anyhow!(
                "Background shell spawn refused from untrusted source '{}'.",
                req.source_trust
            ));
        }
        if contains_canary(&req.program) {
            return Err(anyhow!("Program contains workspace canary token; blocked."));
        }
        validate_program_and_args(workspace_dir, &req.program, &req.args)?;

        // 3. Reap expired/stale entries & enforce concurrency cap
        let _ = self.reap_expired(db);
        {
            let guard = self.jobs.lock().unwrap();
            let active = guard
                .values()
                .filter(|j| j.snapshot.state == BgProcState::Running)
                .count();
            if active >= MAX_CONCURRENT_BG_PROCS {
                return Err(anyhow!(
                    "Background process concurrency cap ({}) reached.",
                    MAX_CONCURRENT_BG_PROCS
                ));
            }
        }

        // 4. Verified command-bound approval
        let action_summary = if req.args.is_empty() {
            format!("bg:{}", req.program)
        } else {
            format!("bg:{} {}", req.program, req.args.join(" "))
        };
        let binding = ApprovalBinding {
            session_id: &req.session_id,
            action_summary: &action_summary,
        };
        match db.decide_approval(
            &req.approval_code,
            "approved",
            req.approver.as_deref().unwrap_or("user"),
            Some(binding),
        )? {
            ApprovalOutcome::Decided(_) => {}
            ApprovalOutcome::BoundElsewhere(_) => {
                return Err(anyhow!(
                    "Approval code is bound to a different session or background command."
                ));
            }
            ApprovalOutcome::LockedOut { .. } => {
                return Err(anyhow!("Approval code locked out."));
            }
            ApprovalOutcome::NotFound => {
                return Err(anyhow!("Approval code not found or already consumed."));
            }
        }

        // 5. Fail-closed GateLog intent BEFORE launch
        let job_id = format!("bg-{}", &Uuid::new_v4().simple().to_string()[..12]);
        db.record_audit(
            &req.session_id,
            &req.actor,
            "bg_shell_intent",
            &format!("job={} {}", job_id, action_summary),
            "workspace_write",
            None,
            req.approver.as_deref(),
            "started",
            &format!("gatelog intent for {:?} sandbox", tier_info.tier),
        )?;

        let timeout_secs = req
            .timeout_secs
            .unwrap_or(60)
            .clamp(1, MAX_BG_LIFETIME_SECS);
        let snap = BgProcSnapshot {
            id: job_id.clone(),
            session_id: req.session_id.clone(),
            program: req.program.clone(),
            args: req.args.clone(),
            state: BgProcState::Running,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            timeout_secs,
            sandbox_tier: tier_info.clone(),
        };

        let jobs_arc = self.jobs.clone();
        let ws_owned = workspace_dir.to_path_buf();
        let tier = tier_info.tier.clone();
        let prog_owned = req.program.clone();
        let args_owned = req.args.clone();
        let jid_task = job_id.clone();
        let mut gatelog_guard = GateLogFinishGuard::new(
            db.clone(),
            req.session_id.clone(),
            job_id.clone(),
            req.actor.clone(),
            action_summary,
        );

        let handle = tokio::spawn(async move {
            let mut owned_parts = Vec::with_capacity(1 + args_owned.len());
            owned_parts.push(prog_owned);
            owned_parts.extend(args_owned);
            let part_refs: Vec<&str> = owned_parts.iter().map(String::as_str).collect();

            let res = run_isolated(
                &tier,
                &SandboxMode::WorkspaceWrite,
                &ws_owned,
                &part_refs,
                Duration::from_secs(timeout_secs),
            )
            .await;

            let mut map = jobs_arc.lock().unwrap();
            if let Some(entry) = map.get_mut(&jid_task) {
                if entry.snapshot.state == BgProcState::Stopped {
                    gatelog_guard.mark_finished("stopped");
                    return;
                }
                entry.snapshot.finished_at = Some(Utc::now().to_rfc3339());
                match res {
                    Ok(out) => {
                        entry.snapshot.stdout = cap_and_redact(&out.stdout);
                        entry.snapshot.stderr = cap_and_redact(&out.stderr);
                        entry.snapshot.exit_code = out.exit_code;
                        if out.timed_out {
                            entry.snapshot.state = BgProcState::TimedOut;
                            gatelog_guard.mark_finished("timed_out");
                        } else {
                            entry.snapshot.state = BgProcState::Exited;
                            gatelog_guard.mark_finished("exited");
                        }
                    }
                    Err(e) => {
                        entry.snapshot.state = BgProcState::Failed;
                        entry.snapshot.stderr = cap_and_redact(e.as_bytes());
                        gatelog_guard.mark_finished("failed");
                    }
                }
            }
        });

        self.jobs.lock().unwrap().insert(
            job_id,
            BgJobEntry {
                snapshot: snap.clone(),
                started_instant: Instant::now(),
                handle: Some(handle),
            },
        );
        Ok(snap)
    }

    /// Stop a background job; enforces server-side session ownership.
    pub fn stop(
        &self,
        _db: &Database,
        job_id: &str,
        caller_session_id: &str,
    ) -> Result<BgProcSnapshot> {
        let mut map = self.jobs.lock().unwrap();
        let entry = map
            .get_mut(job_id)
            .ok_or_else(|| anyhow!("Background job '{}' not found", job_id))?;
        if entry.snapshot.session_id != caller_session_id {
            return Err(anyhow!(
                "Session '{}' does not own background job '{}'.",
                caller_session_id,
                job_id
            ));
        }
        if let Some(h) = entry.handle.take() {
            h.abort();
        }
        entry.snapshot.state = BgProcState::Stopped;
        entry.snapshot.finished_at = Some(Utc::now().to_rfc3339());
        Ok(entry.snapshot.clone())
    }

    /// Reap jobs that exceeded `MAX_BG_LIFETIME_SECS` and return current snapshots.
    pub fn reap_expired(&self, _db: &Database) -> Result<Vec<BgProcSnapshot>> {
        let mut map = self.jobs.lock().unwrap();
        let max_life = Duration::from_secs(MAX_BG_LIFETIME_SECS);
        for entry in map.values_mut() {
            if entry.snapshot.state == BgProcState::Running
                && entry.started_instant.elapsed() > max_life
            {
                if let Some(h) = entry.handle.take() {
                    h.abort();
                }
                entry.snapshot.state = BgProcState::TimedOut;
                entry.snapshot.finished_at = Some(Utc::now().to_rfc3339());
            }
        }
        Ok(map.values().map(|e| e.snapshot.clone()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use tempfile::tempdir;

    #[tokio::test]
    async fn bg_spawn_runs_inside_real_os_sandbox_enforces_approval_and_ownership() {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let sess = db
            .create_session("bg", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();
        let mgr = BgProcessManager::new();

        #[cfg(target_os = "windows")]
        let (prog, args) = ("cmd", vec!["/C".into(), "echo".into(), "bg_appcontainer_ok".into()]);
        #[cfg(not(target_os = "windows"))]
        let (prog, args) = ("echo", vec!["bg_appcontainer_ok".into()]);

        let summary = format!("bg:{} {}", prog, args.join(" "));
        let expires = (Utc::now() + ChronoDuration::minutes(5)).to_rfc3339();
        let (_rec, code) = db
            .create_pending_approval(&sess.id, &summary, "high", &expires)
            .unwrap();

        // 1. Untrusted source blocked
        assert!(mgr
            .spawn_background(
                &db,
                &ws,
                &BgSpawnRequest {
                    session_id: sess.id.clone(),
                    actor: "agent".into(),
                    program: prog.into(),
                    args: args.clone(),
                    source_trust: "untrusted_web".into(),
                    approval_code: code.clone(),
                    approver: Some("user".into()),
                    timeout_secs: Some(10),
                }
            )
            .is_err());

        // 2. Traversal arg blocked
        assert!(mgr
            .spawn_background(
                &db,
                &ws,
                &BgSpawnRequest {
                    session_id: sess.id.clone(),
                    actor: "agent".into(),
                    program: prog.into(),
                    args: vec!["../secret.txt".into()],
                    source_trust: "user".into(),
                    approval_code: code.clone(),
                    approver: Some("user".into()),
                    timeout_secs: Some(10),
                }
            )
            .is_err());

        // 3. Valid spawn executes inside real OS sandbox (WindowsAppContainer on Windows)
        if active_sandbox_tier().tier == SandboxTier::PolicyOnlyFallback {
            return;
        }
        let snap = mgr
            .spawn_background(
                &db,
                &ws,
                &BgSpawnRequest {
                    session_id: sess.id.clone(),
                    actor: "agent".into(),
                    program: prog.into(),
                    args,
                    source_trust: "user".into(),
                    approval_code: code,
                    approver: Some("user".into()),
                    timeout_secs: Some(10),
                },
            )
            .expect("OS-sandboxed bg spawn succeeds");

        // Wrong session cannot stop another session's job
        assert!(mgr.stop(&db, &snap.id, "other-session").is_err());

        // Wait briefly for completion and verify sandboxed output
        for _ in 0..50 {
            let list = mgr.reap_expired(&db).unwrap();
            if let Some(j) = list.into_iter().find(|x| x.id == snap.id) {
                if j.state != BgProcState::Running {
                    assert_eq!(j.state, BgProcState::Exited);
                    assert!(j.stdout.contains("bg_appcontainer_ok"));
                    assert!(j.sandbox_tier.network_isolated);
                    assert!(j.sandbox_tier.filesystem_confined);
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("background sandboxed job did not finish in time");
    }
}
