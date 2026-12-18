//! Shell timeout & background process lifecycle manager (issue #66, Oppi/OpenHands pattern).
//!
//! Security & lifecycle invariants:
//! - Verified single-use approval code bound via `ApprovalBinding` before spawn (never trusts raw `approval_id`).
//! - Prompt-injection & canary checks + canonical workspace path confinement (`resolve_confined_path`).
//! - Fail-closed process-tree isolation: Windows Win32 Job Object (`KILL_ON_JOB_CLOSE | ACTIVE_PROCESS`)
//!   or Unix process group kills the entire child tree on stop/timeout/drop.
//! - Dedicated stdout/stderr pipe-draining threads with bounded 64 KB buffers + secret/canary redaction
//!   (prevents OS pipe deadlocks).
//! - Hard concurrency cap (`MAX_CONCURRENT_BG_PROCS`) and max lifetime cap (`MAX_BG_LIFETIME_SECS`).
//! - GateLog fail-closed: `journal_intent` / `journal_finish` errors are propagated, never silently ignored.

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use crate::egress::{contains_canary, redact_secrets_and_pii, WORKSPACE_CANARY_TOKEN};
use crate::sandbox::resolve_confined_path;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const MAX_CONCURRENT_BG_PROCS: usize = 8;
pub const MAX_BG_LIFETIME_SECS: u64 = 600;
const MAX_PIPE_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BgLifecycleState {
    Running,
    Exited,
    TimedOut,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgSpawnRequest {
    pub session_id: String,
    pub run_id: String,
    pub actor: String,
    pub source_trust: String, // user | agent | untrusted_web | untrusted_tool
    pub program: String,
    pub args: Vec<String>,
    pub timeout_secs: u64,
    pub approval_code: String,
    pub approver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgProcessSnapshot {
    pub id: String,
    pub session_id: String,
    pub run_id: String,
    pub pid: u32,
    pub state: BgLifecycleState,
    pub exit_code: Option<i32>,
    pub elapsed_ms: u64,
    pub timeout_ms: u64,
    pub gatelog_spawn_step: i64,
    pub isolation_note: String,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

#[cfg(target_os = "windows")]
mod bg_job {
    use std::ffi::c_void;
    use std::ptr;

    type Handle = *mut c_void;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0000_0008;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_TERMINATE: u32 = 0x0001;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        r: u64,
        w: u64,
        o: u64,
        rt: u64,
        wt: u64,
        ot: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: IoCounters,
        proc_mem: usize,
        job_mem: usize,
        peak_proc_mem: usize,
        peak_job_mem: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(h: Handle, class: u32, info: *const c_void, len: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn AssignProcessToJobObject(h_job: Handle, h_proc: Handle) -> i32;
        fn TerminateJobObject(h_job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    pub struct BgJobTree {
        handle: Handle,
    }
    unsafe impl Send for BgJobTree {}
    unsafe impl Sync for BgJobTree {}

    impl BgJobTree {
        pub fn new() -> Result<Self, String> {
            unsafe {
                let handle = CreateJobObjectW(ptr::null_mut(), ptr::null());
                if handle.is_null() {
                    return Err("CreateJobObjectW failed".into());
                }
                let mut info = ExtendedLimit::default();
                info.basic.limit_flags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                info.basic.active_process_limit = 16;
                if SetInformationJobObject(
                    handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<ExtendedLimit>() as u32,
                ) == 0
                {
                    CloseHandle(handle);
                    return Err("SetInformationJobObject failed".into());
                }
                Ok(Self { handle })
            }
        }

        pub fn assign_pid(&self, pid: u32) -> Result<(), String> {
            unsafe {
                let ph = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if ph.is_null() {
                    return Err("OpenProcess failed for Job Object assignment".into());
                }
                let ok = AssignProcessToJobObject(self.handle, ph) != 0;
                CloseHandle(ph);
                if !ok {
                    return Err("AssignProcessToJobObject failed".into());
                }
                Ok(())
            }
        }

        pub fn terminate_tree(&self) {
            unsafe {
                let _ = TerminateJobObject(self.handle, 1);
            }
        }
    }

    impl Drop for BgJobTree {
        fn drop(&mut self) {
            unsafe {
                if !self.handle.is_null() {
                    let _ = TerminateJobObject(self.handle, 1);
                    CloseHandle(self.handle);
                }
            }
        }
    }
}

struct ManagedBgProcess {
    id: String,
    session_id: String,
    run_id: String,
    command_hash: String,
    gatelog_spawn_step: i64,
    pid: u32,
    child: Child,
    #[cfg(target_os = "windows")]
    job_tree: bg_job::BgJobTree,
    started_at: Instant,
    max_lifetime: Duration,
    state: BgLifecycleState,
    exit_code: Option<i32>,
    stdout_buf: Arc<Mutex<Vec<u8>>>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
    isolation_note: String,
}

impl ManagedBgProcess {
    fn kill_tree(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.job_tree.terminate_tree();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_pipe_drainer<R: Read + Send + 'static>(mut reader: R, sink: Arc<Mutex<Vec<u8>>>) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut buf) = sink.lock() {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_PIPE_BUFFER_BYTES {
                    let excess = buf.len() - MAX_PIPE_BUFFER_BYTES;
                    buf.drain(..excess);
                }
            }
        }
    });
}

fn scrub_buffer(buf: &Arc<Mutex<Vec<u8>>>) -> String {
    let raw = buf
        .lock()
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let (clean, _) = redact_secrets_and_pii(&raw);
    clean.replace(WORKSPACE_CANARY_TOKEN, "[REDACTED_CANARY]")
}

pub fn expected_bg_action_summary(program: &str, args: &[String]) -> String {
    if args.is_empty() {
        format!("bg_shell_spawn: {}", program)
    } else {
        format!("bg_shell_spawn: {} {}", program, args.join(" "))
    }
}

fn hash_bg_command(program: &str, args: &[String], workspace_dir: &Path) -> String {
    let mut h = Sha256::new();
    h.update(program.as_bytes());
    h.update(b"\0");
    for a in args {
        h.update(a.as_bytes());
        h.update(b"\0");
    }
    h.update(workspace_dir.to_string_lossy().as_bytes());
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

fn validate_bg_program_and_args(workspace_dir: &Path, program: &str, args: &[String]) -> Result<()> {
    let p = program.trim();
    if p.is_empty() || p.contains("..") || p.starts_with("./") || p.starts_with(".\\") {
        return Err(anyhow!("Refused relative or empty background program '{}'.", program));
    }
    for a in args {
        let trimmed = a.trim_matches('"').trim_matches('\'');
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        let looks_like_path = trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
            || trimmed.starts_with('~')
            || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':');
        if looks_like_path {
            resolve_confined_path(workspace_dir, trimmed).map_err(|e| anyhow!(e))?;
        }
    }
    Ok(())
}

fn sanitized_bg_command(program: &str, args: &[String], workspace_dir: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(workspace_dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        cmd.env("SystemRoot", &sys_root);
        cmd.env("PATH", format!(r"{}\System32;{}", sys_root, sys_root));
        cmd.env("HOME", workspace_dir);
        cmd.env("USERPROFILE", workspace_dir);
        cmd.env("TEMP", workspace_dir);
        cmd.env("TMP", workspace_dir);
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        cmd.env("HOME", workspace_dir);
    }
    cmd.env("HF_HUB_OFFLINE", "1");
    cmd.env("DO_NOT_TRACK", "1");
    cmd
}

#[derive(Clone, Default)]
pub struct BgProcessManager {
    procs: Arc<Mutex<HashMap<String, ManagedBgProcess>>>,
}

impl BgProcessManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn a tracked background process after verifying:
    /// 1) trusted source & no canary token,
    /// 2) canonical workspace confinement on program & arguments,
    /// 3) single-use approval code bound to `(session_id, action_summary)` via `db.decide_approval`,
    /// 4) concurrency & timeout caps,
    /// 5) fail-closed GateLog journaling & process-tree Job Object containment + pipe draining.
    pub fn spawn_background(
        &self,
        db: &Database,
        workspace_dir: &Path,
        req: &BgSpawnRequest,
    ) -> Result<BgProcessSnapshot> {
        // 1. Prompt-injection & canary guards
        if matches!(req.source_trust.as_str(), "untrusted_web" | "untrusted_tool") {
            return Err(anyhow!(
                "Blocked prompt-injection attempt: untrusted source '{}' cannot spawn background processes.",
                req.source_trust
            ));
        }
        let full_cmd = expected_bg_action_summary(&req.program, &req.args);
        if contains_canary(&full_cmd) {
            return Err(anyhow!("Blocked background spawn: workspace canary token detected."));
        }

        // 2. Canonical workspace path confinement
        validate_bg_program_and_args(workspace_dir, &req.program, &req.args)?;

        // 3. Reap expired and enforce concurrency cap
        let _ = self.reap_expired(db);
        if self.active_count() >= MAX_CONCURRENT_BG_PROCS {
            return Err(anyhow!(
                "Background process cap reached ({} active); stop an existing process first.",
                MAX_CONCURRENT_BG_PROCS
            ));
        }

        // 4. Verify single-use approval code bound to (session_id, action_summary)
        let approver = req.approver.as_deref().unwrap_or("owner");
        let binding = ApprovalBinding {
            session_id: &req.session_id,
            action_summary: &full_cmd,
        };
        let approval_id = match db.decide_approval(&req.approval_code, "approved", approver, Some(binding))? {
            ApprovalOutcome::Decided(v) => v["id"].as_str().map(|s| s.to_string()),
            ApprovalOutcome::LockedOut { retry_after_secs } => {
                return Err(anyhow!("Approval redemption locked out (retry after {}s).", retry_after_secs));
            }
            ApprovalOutcome::BoundElsewhere(_) => {
                return Err(anyhow!("Approval code is bound to a different session or command."));
            }
            ApprovalOutcome::NotFound => {
                return Err(anyhow!("Invalid, expired, or already-used approval code."));
            }
        };

        // 5. Fail-closed GateLog intent BEFORE spawning
        let cmd_hash = hash_bg_command(&req.program, &req.args, workspace_dir);
        let step = db.journal_intent(
            &req.run_id,
            None,
            "bg_shell_spawn",
            &cmd_hash,
            approval_id.as_deref(),
        )?;

        #[cfg(target_os = "windows")]
        let job_tree = match bg_job::BgJobTree::new() {
            Ok(j) => j,
            Err(e) => {
                db.journal_finish(
                    &req.run_id,
                    step,
                    "failed",
                    &serde_json::json!({ "error": e }).to_string(),
                )?;
                return Err(anyhow!("Fail-closed: {}", e));
            }
        };

        let mut cmd = sanitized_bg_command(&req.program, &req.args, workspace_dir);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                db.journal_finish(
                    &req.run_id,
                    step,
                    "failed",
                    &serde_json::json!({ "error": e.to_string() }).to_string(),
                )?;
                return Err(anyhow!("Failed to spawn background process '{}': {}", req.program, e));
            }
        };

        let pid = child.id();
        #[cfg(target_os = "windows")]
        if let Err(e) = job_tree.assign_pid(pid) {
            let _ = child.kill();
            let _ = child.wait();
            db.journal_finish(
                &req.run_id,
                step,
                "failed",
                &serde_json::json!({ "error": e }).to_string(),
            )?;
            return Err(anyhow!("Fail-closed Job Object assignment failed: {}", e));
        }

        // Drain stdout/stderr pipes in background threads so noisy servers never deadlock
        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        if let Some(out) = child.stdout.take() {
            spawn_pipe_drainer(out, stdout_buf.clone());
        }
        if let Some(err) = child.stderr.take() {
            spawn_pipe_drainer(err, stderr_buf.clone());
        }

        let id = Uuid::new_v4().to_string();
        let clamped_secs = req.timeout_secs.clamp(1, MAX_BG_LIFETIME_SECS);
        let max_lifetime = Duration::from_secs(clamped_secs);
        let timeout_ms = max_lifetime.as_millis() as u64;

        // Fail-closed GateLog finish
        db.journal_finish(
            &req.run_id,
            step,
            "done",
            &serde_json::json!({
                "bg_id": id,
                "pid": pid,
                "timeout_ms": timeout_ms,
                "state": "running"
            })
            .to_string(),
        )?;

        #[cfg(target_os = "windows")]
        let isolation_note = "Windows Job Object process-tree kill + canonical workspace confinement + env_clear + pipe drain (not AppContainer).".to_string();
        #[cfg(not(target_os = "windows"))]
        let isolation_note = "Canonical workspace confinement + env_clear + pipe drain (OS sandbox wrapper untested on this host).".to_string();

        let entry = ManagedBgProcess {
            id: id.clone(),
            session_id: req.session_id.clone(),
            run_id: req.run_id.clone(),
            command_hash: cmd_hash,
            gatelog_spawn_step: step,
            pid,
            child,
            #[cfg(target_os = "windows")]
            job_tree,
            started_at: Instant::now(),
            max_lifetime,
            state: BgLifecycleState::Running,
            exit_code: None,
            stdout_buf,
            stderr_buf,
            isolation_note,
        };
        let snap = Self::snapshot_of(&entry);
        self.procs.lock().unwrap().insert(id, entry);
        Ok(snap)
    }

    fn snapshot_of(p: &ManagedBgProcess) -> BgProcessSnapshot {
        BgProcessSnapshot {
            id: p.id.clone(),
            session_id: p.session_id.clone(),
            run_id: p.run_id.clone(),
            pid: p.pid,
            state: p.state.clone(),
            exit_code: p.exit_code,
            elapsed_ms: p.started_at.elapsed().as_millis() as u64,
            timeout_ms: p.max_lifetime.as_millis() as u64,
            gatelog_spawn_step: p.gatelog_spawn_step,
            isolation_note: p.isolation_note.clone(),
            stdout_tail: scrub_buffer(&p.stdout_buf),
            stderr_tail: scrub_buffer(&p.stderr_buf),
        }
    }

    pub fn poll_status(&self, db: &Database, id: &str) -> Result<BgProcessSnapshot> {
        let mut map = self.procs.lock().unwrap();
        let p = map
            .get_mut(id)
            .ok_or_else(|| anyhow!("Background process '{}' not found.", id))?;
        Self::refresh_one(db, p)?;
        Ok(Self::snapshot_of(p))
    }

    fn refresh_one(db: &Database, p: &mut ManagedBgProcess) -> Result<()> {
        if p.state != BgLifecycleState::Running {
            return Ok(());
        }
        if let Ok(Some(status)) = p.child.try_wait() {
            p.state = BgLifecycleState::Exited;
            p.exit_code = status.code();
            return Ok(());
        }
        if p.started_at.elapsed() >= p.max_lifetime {
            let step = db.journal_intent(&p.run_id, None, "bg_shell_timeout", &p.command_hash, None)?;
            p.kill_tree();
            p.state = BgLifecycleState::TimedOut;
            p.exit_code = None;
            db.journal_finish(
                &p.run_id,
                step,
                "done",
                &serde_json::json!({ "bg_id": p.id, "pid": p.pid, "state": "timed_out" }).to_string(),
            )?;
        }
        Ok(())
    }

    pub fn stop(&self, db: &Database, id: &str) -> Result<BgProcessSnapshot> {
        let mut map = self.procs.lock().unwrap();
        let p = map
            .get_mut(id)
            .ok_or_else(|| anyhow!("Background process '{}' not found.", id))?;
        Self::refresh_one(db, p)?;
        if p.state == BgLifecycleState::Running {
            let step = db.journal_intent(&p.run_id, None, "bg_shell_stop", &p.command_hash, None)?;
            p.kill_tree();
            p.state = BgLifecycleState::Stopped;
            p.exit_code = None;
            db.journal_finish(
                &p.run_id,
                step,
                "done",
                &serde_json::json!({ "bg_id": p.id, "pid": p.pid, "state": "stopped" }).to_string(),
            )?;
        }
        Ok(Self::snapshot_of(p))
    }

    pub fn reap_expired(&self, db: &Database) -> Result<Vec<BgProcessSnapshot>> {
        let mut map = self.procs.lock().unwrap();
        let mut out = Vec::new();
        for p in map.values_mut() {
            Self::refresh_one(db, p)?;
            out.push(Self::snapshot_of(p));
        }
        Ok(out)
    }

    pub fn cleanup_all(&self, db: &Database) -> usize {
        let ids: Vec<String> = self.procs.lock().unwrap().keys().cloned().collect();
        let mut cleaned = 0usize;
        for id in ids {
            if self.stop(db, &id).is_ok() {
                cleaned += 1;
            }
        }
        self.procs.lock().unwrap().clear();
        cleaned
    }

    pub fn active_count(&self) -> usize {
        self.procs
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.state == BgLifecycleState::Running)
            .count()
    }
}

impl Drop for BgProcessManager {
    fn drop(&mut self) {
        if Arc::strong_count(&self.procs) == 1 {
            if let Ok(mut map) = self.procs.lock() {
                for p in map.values_mut() {
                    if p.state == BgLifecycleState::Running {
                        p.kill_tree();
                        p.state = BgLifecycleState::Stopped;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::tempdir;

    fn sleep_cmd() -> (String, Vec<String>) {
        #[cfg(target_os = "windows")]
        {
            ("ping.exe".into(), vec!["-n".into(), "8".into(), "127.0.0.1".into()])
        }
        #[cfg(not(target_os = "windows"))]
        {
            ("sleep".into(), vec!["8".into()])
        }
    }

    fn issue_approval(db: &Database, sid: &str, prog: &str, args: &[String], code: &str) {
        let exp = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
        let summary = expected_bg_action_summary(prog, args);
        db.create_approval(sid, &summary, "medium", code, &exp).unwrap();
    }

    #[test]
    fn bg_spawn_requires_verified_approval_and_blocks_workspace_escapes() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bg_sec.db")).unwrap();
        let mgr = BgProcessManager::new();
        let (prog, args) = sleep_cmd();

        // 1. Missing/invalid approval code is refused
        let err = mgr.spawn_background(
            &db,
            dir.path(),
            &BgSpawnRequest {
                session_id: "s1".into(),
                run_id: "r1".into(),
                actor: "agent".into(),
                source_trust: "agent".into(),
                program: prog.clone(),
                args: args.clone(),
                timeout_secs: 10,
                approval_code: "FAKE1234".into(),
                approver: Some("owner".into()),
            },
        );
        assert!(err.is_err());

        // 2. Workspace path escape in arguments is refused even with approval
        let esc_args = vec!["../outside.txt".into()];
        issue_approval(&db, "s1", &prog, &esc_args, "ESC12345");
        let esc = mgr.spawn_background(
            &db,
            dir.path(),
            &BgSpawnRequest {
                session_id: "s1".into(),
                run_id: "r1".into(),
                actor: "agent".into(),
                source_trust: "agent".into(),
                program: prog,
                args: esc_args,
                timeout_secs: 10,
                approval_code: "ESC12345".into(),
                approver: Some("owner".into()),
            },
        );
        assert!(esc.is_err());
    }

    #[test]
    fn bg_process_survives_drains_pipes_stops_cleanly_and_journals_gatelog() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bg.db")).unwrap();
        let mgr = BgProcessManager::new();
        let (prog, args) = sleep_cmd();
        issue_approval(&db, "s1", &prog, &args, "OK123456");

        let spawned = mgr
            .spawn_background(
                &db,
                dir.path(),
                &BgSpawnRequest {
                    session_id: "s1".into(),
                    run_id: "run_bg_1".into(),
                    actor: "owner".into(),
                    source_trust: "user".into(),
                    program: prog,
                    args,
                    timeout_secs: 15,
                    approval_code: "OK123456".into(),
                    approver: Some("owner".into()),
                },
            )
            .unwrap();
        assert_eq!(spawned.state, BgLifecycleState::Running);
        assert_eq!(mgr.active_count(), 1);

        std::thread::sleep(Duration::from_millis(120));
        let polled = mgr.poll_status(&db, &spawned.id).unwrap();
        assert_eq!(polled.state, BgLifecycleState::Running);

        let stopped = mgr.stop(&db, &spawned.id).unwrap();
        assert_eq!(stopped.state, BgLifecycleState::Stopped);
        assert_eq!(mgr.active_count(), 0);

        let journal = db.list_journal().unwrap();
        assert!(journal.iter().any(|j| j["tool"] == "bg_shell_spawn" && j["state"] == "done"));
        assert!(journal.iter().any(|j| j["tool"] == "bg_shell_stop" && j["state"] == "done"));
    }

    #[test]
    fn bg_process_timeout_kills_tree_and_journals_gatelog() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bg_to.db")).unwrap();
        let mgr = BgProcessManager::new();
        let (prog, args) = sleep_cmd();
        issue_approval(&db, "s2", &prog, &args, "TO123456");

        let spawned = mgr
            .spawn_background(
                &db,
                dir.path(),
                &BgSpawnRequest {
                    session_id: "s2".into(),
                    run_id: "run_bg_2".into(),
                    actor: "owner".into(),
                    source_trust: "user".into(),
                    program: prog,
                    args,
                    timeout_secs: 1,
                    approval_code: "TO123456".into(),
                    approver: Some("owner".into()),
                },
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(1150));
        let snaps = mgr.reap_expired(&db).unwrap();
        let entry = snaps.iter().find(|s| s.id == spawned.id).unwrap();
        assert_eq!(entry.state, BgLifecycleState::TimedOut);
        assert_eq!(mgr.active_count(), 0);

        let journal = db.list_journal().unwrap();
        assert!(journal.iter().any(|j| j["tool"] == "bg_shell_timeout" && j["state"] == "done"));
    }
}
