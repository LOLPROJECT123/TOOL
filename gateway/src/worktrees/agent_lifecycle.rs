//! Worktree-per-agent lifecycle + scoped expiring session-fork tokens + device claims (issue #32).
//!
//! - Creates an isolated native `git worktree` per agent session (Cloudflare Artifacts
//!   fork-per-session pattern on local git) so parallel agents never collide on the same tree.
//! - Issues a scoped, expiring bearer token bound to `(agent_id, session_id, worktree_path, scopes)`,
//!   stored only as a SHA-256 hash (raw secret returned once at fork creation, never logged).
//! - Detects optional Worktrunk CLI (`wt --version`) honestly without fabricating availability.
//! - Provides exclusive `agent-device` claims with TTL expiry so parallel agents never fight
//!   over the same GPU, simulator, emulator, or display.

use crate::worktrees::{create_worktree, remove_worktree, sanitize_task_id, WorktreeInfo};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktrunkProbe {
    pub available: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopedWorktreeLease {
    pub token_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub task_id: String,
    pub worktree_path: String,
    pub branch: String,
    pub scopes: Vec<String>,
    pub issued_at_unix: i64,
    pub expires_at_unix: i64,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkSessionResult {
    pub worktree: WorktreeInfo,
    pub lease: ScopedWorktreeLease,
    /// Returned once at creation time; gateway stores only SHA-256(token).
    pub scoped_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceClaim {
    pub device_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub claimed_at_unix: i64,
    pub expires_at_unix: i64,
}

#[derive(Clone, Default)]
pub struct AgentWorktreeManager {
    /// token_hash_hex -> ScopedWorktreeLease
    leases: Arc<Mutex<HashMap<String, ScopedWorktreeLease>>>,
    /// device_id -> DeviceClaim
    devices: Arc<Mutex<HashMap<String, DeviceClaim>>>,
}

static GLOBAL_MANAGER: OnceLock<AgentWorktreeManager> = OnceLock::new();

pub fn global_agent_worktree_manager() -> &'static AgentWorktreeManager {
    GLOBAL_MANAGER.get_or_init(AgentWorktreeManager::default)
}

fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    format!("{:x}", h.finalize())
}

/// Honestly detect whether the optional Worktrunk CLI (`wt`) is installed.
pub fn detect_worktrunk() -> WorktrunkProbe {
    match crate::sandbox::scrubbed_host_command("wt")
        .arg("--version")
        .output()
    {
        Ok(out) if out.status.success() => WorktrunkProbe {
            available: true,
            version: Some(String::from_utf8_lossy(&out.stdout).trim().to_string()),
        },
        _ => WorktrunkProbe {
            available: false,
            version: None,
        },
    }
}

impl AgentWorktreeManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fork a dedicated git worktree for `(agent_id, session_id)` and issue a scoped, expiring token.
    pub fn fork_for_session(
        &self,
        repo_path: &Path,
        agent_id: &str,
        session_id: &str,
        base_ref: Option<&str>,
        scopes: Vec<String>,
        ttl_secs: i64,
    ) -> Result<ForkSessionResult> {
        let safe_agent = sanitize_task_id(agent_id)?;
        let safe_sess = sanitize_task_id(session_id)?;
        let task_id = sanitize_task_id(&format!("{}-{}", safe_agent, safe_sess))?;

        let wt = create_worktree(repo_path, &task_id, base_ref)?;
        let now = Utc::now().timestamp();
        let clamped_ttl = ttl_secs.clamp(60, 86_400);
        let raw_token = format!("wtk_{}_{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let token_hash = sha256_hex(&raw_token);
        let effective_scopes = if scopes.is_empty() {
            vec!["read".into(), "write".into(), "commit".into()]
        } else {
            scopes
        };

        let lease = ScopedWorktreeLease {
            token_id: Uuid::new_v4().to_string(),
            agent_id: safe_agent,
            session_id: safe_sess,
            task_id,
            worktree_path: wt.path.clone(),
            branch: wt.branch.clone(),
            scopes: effective_scopes,
            issued_at_unix: now,
            expires_at_unix: now + clamped_ttl,
            revoked: false,
        };

        self.leases.lock().unwrap().insert(token_hash, lease.clone());
        Ok(ForkSessionResult {
            worktree: wt,
            lease,
            scoped_token: raw_token,
        })
    }

    /// Fail-closed verification of a scoped worktree token against target path, scope, and current time.
    pub fn verify_token(
        &self,
        raw_token: &str,
        target_worktree_path: &Path,
        required_scope: &str,
        now_unix: i64,
    ) -> Result<ScopedWorktreeLease> {
        let hash = sha256_hex(raw_token);
        let map = self.leases.lock().unwrap();
        let lease = map
            .get(&hash)
            .ok_or_else(|| anyhow!("Unknown or invalid worktree token"))?;
        if lease.revoked {
            return Err(anyhow!("Worktree token has been revoked"));
        }
        if now_unix >= lease.expires_at_unix {
            return Err(anyhow!("Worktree token expired"));
        }
        if target_worktree_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(anyhow!(
                "Worktree token verification rejects path containing '..'"
            ));
        }
        let canon_lease = std::fs::canonicalize(&lease.worktree_path)
            .map_err(|_| anyhow!("Worktree root '{}' no longer exists", lease.worktree_path))?;
        let canon_target = std::fs::canonicalize(target_worktree_path).map_err(|_| {
            anyhow!(
                "Target path '{}' could not be canonicalized inside worktree",
                target_worktree_path.display()
            )
        })?;
        if !canon_target.starts_with(&canon_lease) {
            return Err(anyhow!(
                "Worktree token is scoped to '{}' and cannot access '{}'",
                lease.worktree_path,
                target_worktree_path.display()
            ));
        }
        if !lease.scopes.iter().any(|s| s == required_scope) {
            return Err(anyhow!(
                "Worktree token lacks required scope '{}'",
                required_scope
            ));
        }
        Ok(lease.clone())
    }

    /// Remove a session worktree and revoke any leases bound to `task_id`.
    pub fn cleanup_session_worktree(
        &self,
        repo_path: &Path,
        task_id: &str,
        force: bool,
    ) -> Result<()> {
        {
            let mut map = self.leases.lock().unwrap();
            for lease in map.values_mut() {
                if lease.task_id == task_id {
                    lease.revoked = true;
                }
            }
        }
        remove_worktree(repo_path, task_id, force)
    }

    pub fn list_leases(&self) -> Vec<ScopedWorktreeLease> {
        self.leases.lock().unwrap().values().cloned().collect()
    }

    /// Exclusively claim a device (`gpu:0`, `ios-sim-1`, `display:0`, etc.) for an agent session.
    /// Fails closed if another agent holds an active unexpired claim.
    pub fn claim_device(
        &self,
        device_id: &str,
        agent_id: &str,
        session_id: &str,
        ttl_secs: i64,
        now_unix: i64,
    ) -> Result<DeviceClaim> {
        let dev = device_id.trim();
        if dev.is_empty() {
            return Err(anyhow!("device_id must not be empty"));
        }
        let mut map = self.devices.lock().unwrap();
        if let Some(existing) = map.get(dev) {
            if now_unix < existing.expires_at_unix && existing.agent_id != agent_id {
                return Err(anyhow!(
                    "Device '{}' is already claimed by agent '{}' until unix {}",
                    dev,
                    existing.agent_id,
                    existing.expires_at_unix
                ));
            }
        }
        let claim = DeviceClaim {
            device_id: dev.to_string(),
            agent_id: agent_id.to_string(),
            session_id: session_id.to_string(),
            claimed_at_unix: now_unix,
            expires_at_unix: now_unix + ttl_secs.clamp(10, 3600),
        };
        map.insert(dev.to_string(), claim.clone());
        Ok(claim)
    }

    pub fn release_device(&self, device_id: &str, agent_id: &str) -> Result<bool> {
        let mut map = self.devices.lock().unwrap();
        if let Some(existing) = map.get(device_id) {
            if existing.agent_id != agent_id {
                return Err(anyhow!(
                    "Agent '{}' cannot release device '{}' owned by '{}'",
                    agent_id,
                    device_id,
                    existing.agent_id
                ));
            }
            map.remove(device_id);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn list_device_claims(&self, now_unix: i64) -> Vec<DeviceClaim> {
        self.devices
            .lock()
            .unwrap()
            .values()
            .filter(|c| now_unix < c.expires_at_unix)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn init_temp_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let out = crate::sandbox::scrubbed_host_command("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git installed");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init"]);
        run(&["config", "user.email", "test@local"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("shared.txt"), "base\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "initial"]);
    }

    #[test]
    fn two_parallel_agents_worktrees_have_zero_collisions_and_enforce_scoped_tokens() {
        let tmp = tempdir().unwrap();
        init_temp_git_repo(tmp.path());
        let mgr = AgentWorktreeManager::new();
        let now = Utc::now().timestamp();

        let fork_a = mgr
            .fork_for_session(
                tmp.path(),
                "agent-alpha",
                "s1",
                None,
                vec!["read".into(), "write".into()],
                300,
            )
            .expect("fork A succeeds");
        let fork_b = mgr
            .fork_for_session(
                tmp.path(),
                "agent-beta",
                "s2",
                None,
                vec!["read".into(), "write".into()],
                300,
            )
            .expect("fork B succeeds");

        assert_ne!(fork_a.worktree.path, fork_b.worktree.path);
        assert_ne!(fork_a.worktree.branch, fork_b.worktree.branch);

        // Both agents edit the same filename concurrently with zero collision
        let file_a = PathBuf::from(&fork_a.worktree.path).join("shared.txt");
        let file_b = PathBuf::from(&fork_b.worktree.path).join("shared.txt");
        std::fs::write(&file_a, "alpha change\n").unwrap();
        std::fs::write(&file_b, "beta change\n").unwrap();
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), "alpha change\n");
        assert_eq!(std::fs::read_to_string(&file_b).unwrap(), "beta change\n");

        // Scoped token enforcement: A's token works on A's path, rejected on B's path, rejected when expired
        assert!(mgr
            .verify_token(&fork_a.scoped_token, &file_a, "write", now)
            .is_ok());
        assert!(mgr
            .verify_token(&fork_a.scoped_token, &file_b, "write", now)
            .is_err());
        assert!(mgr
            .verify_token(&fork_a.scoped_token, &file_a, "commit", now)
            .is_err());
        assert!(mgr
            .verify_token(&fork_a.scoped_token, &file_a, "write", now + 400)
            .is_err());

        // Cleanup revokes token and removes worktree
        mgr.cleanup_session_worktree(tmp.path(), &fork_a.lease.task_id, true)
            .unwrap();
        assert!(mgr
            .verify_token(&fork_a.scoped_token, &file_a, "write", now)
            .is_err());
        mgr.cleanup_session_worktree(tmp.path(), &fork_b.lease.task_id, true)
            .unwrap();
    }

    #[test]
    fn device_claims_prevent_parallel_agent_collisions_and_honor_expiry() {
        let mgr = AgentWorktreeManager::new();
        let t0 = 1_700_000_000;
        mgr.claim_device("gpu:0", "agent-a", "s1", 60, t0).unwrap();

        // Second agent cannot steal active device claim
        assert!(mgr.claim_device("gpu:0", "agent-b", "s2", 60, t0 + 10).is_err());
        // Wrong agent cannot release another agent's claim
        assert!(mgr.release_device("gpu:0", "agent-b").is_err());
        // After expiry, second agent can claim cleanly
        assert!(mgr.claim_device("gpu:0", "agent-b", "s2", 60, t0 + 61).is_ok());
        assert_eq!(mgr.list_device_claims(t0 + 70).len(), 1);
    }
}
