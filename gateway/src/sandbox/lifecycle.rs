//! Shell timeout & background process lifecycle manager (issue #66, Oppi/OpenHands pattern).
//!
//! Tracks long-running background commands (e.g., local dev servers or watchers) so they
//! survive across tool turns, enforces explicit timeout deadlines, guarantees cleanup on
//! stop/shutdown, strips secrets via `env_clear()`, and journals every lifecycle transition
//! (`bg_shell_spawn`, `bg_shell_timeout`, `bg_shell_stop`) in GateLog (`effect_journal`).

use crate::db::Database;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BgLifecycleState {
    Running,
    Exited,
    TimedOut,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgProcessSnapshot {
    pub id: String,
    pub run_id: String,
    pub pid: u32,
    pub state: BgLifecycleState,
    pub exit_code: Option<i32>,
    pub elapsed_ms: u64,
    pub timeout_ms: u64,
    pub gatelog_spawn_step: i64,
}

struct ManagedBgProcess {
    id: String,
    run_id: String,
    command_hash: String,
    gatelog_spawn_step: i64,
    pid: u32,
    child: Child,
    started_at: Instant,
    max_lifetime: Duration,
    state: BgLifecycleState,
    exit_code: Option<i32>,
}

fn hash_bg_command(program: &str, args: &[&str], workspace_dir: &Path) -> String {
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

fn sanitized_bg_command(program: &str, args: &[&str], workspace_dir: &Path) -> Command {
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

    /// Spawn a tracked background process with `env_clear()`, explicit timeout ceiling,
    /// and GateLog intent/finish journaling.
    pub fn spawn_background(
        &self,
        db: &Database,
        run_id: &str,
        workspace_dir: &Path,
        program: &str,
        args: &[&str],
        max_lifetime: Duration,
        approval_id: Option<&str>,
    ) -> Result<BgProcessSnapshot> {
        let cmd_hash = hash_bg_command(program, args, workspace_dir);
        let step = db.journal_intent(run_id, None, "bg_shell_spawn", &cmd_hash, approval_id)?;

        let mut cmd = sanitized_bg_command(program, args, workspace_dir);
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = db.journal_finish(
                    run_id,
                    step,
                    "failed",
                    &serde_json::json!({ "error": e.to_string() }).to_string(),
                );
                return Err(anyhow!("Failed to spawn background process '{}': {}", program, e));
            }
        };

        let pid = child.id();
        let id = Uuid::new_v4().to_string();
        let timeout_ms = max_lifetime.as_millis() as u64;
        let _ = db.journal_finish(
            run_id,
            step,
            "done",
            &serde_json::json!({
                "bg_id": id,
                "pid": pid,
                "timeout_ms": timeout_ms,
                "state": "running"
            })
            .to_string(),
        );

        let entry = ManagedBgProcess {
            id: id.clone(),
            run_id: run_id.to_string(),
            command_hash: cmd_hash,
            gatelog_spawn_step: step,
            pid,
            child,
            started_at: Instant::now(),
            max_lifetime,
            state: BgLifecycleState::Running,
            exit_code: None,
        };
        let snap = Self::snapshot_of(&entry);
        self.procs.lock().unwrap().insert(id, entry);
        Ok(snap)
    }

    fn snapshot_of(p: &ManagedBgProcess) -> BgProcessSnapshot {
        BgProcessSnapshot {
            id: p.id.clone(),
            run_id: p.run_id.clone(),
            pid: p.pid,
            state: p.state.clone(),
            exit_code: p.exit_code,
            elapsed_ms: p.started_at.elapsed().as_millis() as u64,
            timeout_ms: p.max_lifetime.as_millis() as u64,
            gatelog_spawn_step: p.gatelog_spawn_step,
        }
    }

    /// Poll a background process; automatically enforces its timeout ceiling and journals
    /// `bg_shell_timeout` in GateLog if killed due to timeout.
    pub fn poll_status(&self, db: &Database, id: &str) -> Result<BgProcessSnapshot> {
        let mut map = self.procs.lock().unwrap();
        let p = map
            .get_mut(id)
            .ok_or_else(|| anyhow!("Background process '{}' not found.", id))?;
        Self::refresh_one(db, p);
        Ok(Self::snapshot_of(p))
    }

    fn refresh_one(db: &Database, p: &mut ManagedBgProcess) {
        if p.state != BgLifecycleState::Running {
            return;
        }
        if let Ok(Some(status)) = p.child.try_wait() {
            p.state = BgLifecycleState::Exited;
            p.exit_code = status.code();
            return;
        }
        if p.started_at.elapsed() >= p.max_lifetime {
            let step = db
                .journal_intent(&p.run_id, None, "bg_shell_timeout", &p.command_hash, None)
                .ok();
            let _ = p.child.kill();
            let _ = p.child.wait();
            p.state = BgLifecycleState::TimedOut;
            p.exit_code = None;
            if let Some(s) = step {
                let _ = db.journal_finish(
                    &p.run_id,
                    s,
                    "done",
                    &serde_json::json!({
                        "bg_id": p.id,
                        "pid": p.pid,
                        "state": "timed_out"
                    })
                    .to_string(),
                );
            }
        }
    }

    /// Explicitly stop a running background process and journal `bg_shell_stop` in GateLog.
    pub fn stop(&self, db: &Database, id: &str) -> Result<BgProcessSnapshot> {
        let mut map = self.procs.lock().unwrap();
        let p = map
            .get_mut(id)
            .ok_or_else(|| anyhow!("Background process '{}' not found.", id))?;
        Self::refresh_one(db, p);
        if p.state == BgLifecycleState::Running {
            let step = db.journal_intent(&p.run_id, None, "bg_shell_stop", &p.command_hash, None)?;
            let _ = p.child.kill();
            let _ = p.child.wait();
            p.state = BgLifecycleState::Stopped;
            p.exit_code = None;
            let _ = db.journal_finish(
                &p.run_id,
                step,
                "done",
                &serde_json::json!({ "bg_id": p.id, "pid": p.pid, "state": "stopped" }).to_string(),
            );
        }
        Ok(Self::snapshot_of(p))
    }

    /// Reap all expired background processes whose timeout deadline has passed.
    pub fn reap_expired(&self, db: &Database) -> Vec<BgProcessSnapshot> {
        let mut map = self.procs.lock().unwrap();
        let mut out = Vec::new();
        for p in map.values_mut() {
            Self::refresh_one(db, p);
            out.push(Self::snapshot_of(p));
        }
        out
    }

    /// Stop and clean up every tracked background process (used on session end / daemon shutdown).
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
                        let _ = p.child.kill();
                        let _ = p.child.wait();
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
    use tempfile::tempdir;

    fn sleep_cmd() -> (&'static str, Vec<&'static str>) {
        #[cfg(target_os = "windows")]
        {
            // `ping -n 8 127.0.0.1` runs for ~7 seconds with zero external tools
            ("ping.exe", vec!["-n", "8", "127.0.0.1"])
        }
        #[cfg(not(target_os = "windows"))]
        {
            ("sleep", vec!["8"])
        }
    }

    #[test]
    fn bg_process_survives_across_polls_stops_cleanly_and_journals_gatelog() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bg.db")).unwrap();
        let mgr = BgProcessManager::new();
        let (prog, args) = sleep_cmd();

        let spawned = mgr
            .spawn_background(&db, "run_bg_1", dir.path(), prog, &args, Duration::from_secs(15), None)
            .unwrap();
        assert_eq!(spawned.state, BgLifecycleState::Running);
        assert_eq!(mgr.active_count(), 1);

        // Survives across subsequent poll
        std::thread::sleep(Duration::from_millis(120));
        let polled = mgr.poll_status(&db, &spawned.id).unwrap();
        assert_eq!(polled.state, BgLifecycleState::Running);

        // Explicit stop kills process and journals bg_shell_stop in GateLog
        let stopped = mgr.stop(&db, &spawned.id).unwrap();
        assert_eq!(stopped.state, BgLifecycleState::Stopped);
        assert_eq!(mgr.active_count(), 0);

        let journal = db.list_journal().unwrap();
        assert!(journal.iter().any(|j| j["tool"] == "bg_shell_spawn" && j["state"] == "done"));
        assert!(journal.iter().any(|j| j["tool"] == "bg_shell_stop" && j["state"] == "done"));
    }

    #[test]
    fn bg_process_timeout_kills_and_journals_gatelog() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bg_to.db")).unwrap();
        let mgr = BgProcessManager::new();
        let (prog, args) = sleep_cmd();

        let spawned = mgr
            .spawn_background(&db, "run_bg_2", dir.path(), prog, &args, Duration::from_millis(120), None)
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let snaps = mgr.reap_expired(&db);
        let entry = snaps.iter().find(|s| s.id == spawned.id).unwrap();
        assert_eq!(entry.state, BgLifecycleState::TimedOut);
        assert_eq!(mgr.active_count(), 0);

        let journal = db.list_journal().unwrap();
        assert!(journal.iter().any(|j| j["tool"] == "bg_shell_timeout" && j["state"] == "done"));
    }

    #[test]
    fn cleanup_all_terminates_all_background_processes() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("bg_clean.db")).unwrap();
        let mgr = BgProcessManager::new();
        let (prog, args) = sleep_cmd();

        mgr.spawn_background(&db, "run_c", dir.path(), prog, &args, Duration::from_secs(15), None).unwrap();
        mgr.spawn_background(&db, "run_c", dir.path(), prog, &args, Duration::from_secs(15), None).unwrap();
        assert_eq!(mgr.active_count(), 2);

        let cleaned = mgr.cleanup_all(&db);
        assert_eq!(cleaned, 2);
        assert_eq!(mgr.active_count(), 0);
    }
}
