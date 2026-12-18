//! Async subagents + file claims / read-set invalidation + takt admission + Paperclip heartbeats (issue #33).
//!
//! - Non-blocking subagent registry with leaderboard depth/concurrency caps (`MAX_SUBAGENT_DEPTH = 3`,
//!   `MAX_ACTIVE_SUBAGENTS = 8`) and takt inference-slot admission.
//! - State-dependent message delivery (`delivered_now` when idle/waiting; `queued_for_turn_boundary`
//!   when running) plus `list_team`, `send_message`, and `ask_user` coordination primitives.
//! - Paperclip heartbeat tracking: `reap_stale_heartbeats` marks unresponsive agents `stalled`
//!   and releases their file claims and takt slots.
//! - File claims + read-set invalidation: `verify_write_against_read_set` fails closed when a file's
//!   current SHA-256 hash no longer matches what the agent last read (stale-read blocked) or when
//!   another agent holds an active claim.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

pub const MAX_SUBAGENT_DEPTH: u8 = 3;
pub const MAX_ACTIVE_SUBAGENTS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubagentState {
    Idle,
    Running,
    Waiting,
    Stalled,
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentMember {
    pub agent_id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub depth: u8,
    pub state: SubagentState,
    pub takt_slots: u32,
    pub last_heartbeat_unix: i64,
    pub heartbeat_timeout_secs: i64,
    pub inbox_pending: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMessage {
    pub id: String,
    pub from: String,
    pub to: String,
    pub body: String,
    pub delivery: String, // delivered_now | queued_for_turn_boundary
    pub created_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileClaim {
    pub path: String,
    pub owner_agent_id: String,
    pub claimed_at_unix: i64,
    pub expires_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserQuestion {
    pub id: String,
    pub from_agent_id: String,
    pub question: String,
    pub options: Vec<String>,
    pub created_at_unix: i64,
}

#[derive(Default)]
struct HubInner {
    takt_slot_capacity: u32,
    members: HashMap<String, SubagentMember>,
    inboxes: HashMap<String, VecDeque<TeamMessage>>,
    file_claims: HashMap<String, FileClaim>,
    /// `(agent_id, normalized_path) -> sha256_hex`
    read_sets: HashMap<(String, String), String>,
    user_questions: Vec<UserQuestion>,
}

#[derive(Clone)]
pub struct AsyncSubagentHub {
    inner: Arc<Mutex<HubInner>>,
}

static GLOBAL_HUB: OnceLock<AsyncSubagentHub> = OnceLock::new();

pub fn global_async_subagent_hub() -> &'static AsyncSubagentHub {
    GLOBAL_HUB.get_or_init(|| AsyncSubagentHub::new(8))
}

pub fn content_sha256_hex(content: &str) -> String {
    let mut h = Sha256::new();
    h.update(content.as_bytes());
    format!("{:x}", h.finalize())
}

fn normalize_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

impl AsyncSubagentHub {
    pub fn new(takt_slot_capacity: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                takt_slot_capacity: takt_slot_capacity.max(1),
                ..Default::default()
            })),
        }
    }

    /// Spawn an async subagent enforcing depth cap, concurrency cap, and takt slot admission.
    pub fn spawn_subagent(
        &self,
        agent_id: &str,
        parent_id: Option<&str>,
        role: &str,
        takt_slots: u32,
        heartbeat_timeout_secs: i64,
        now_unix: i64,
    ) -> Result<SubagentMember> {
        let mut inner = self.inner.lock().unwrap();
        let active_count = inner
            .members
            .values()
            .filter(|m| matches!(m.state, SubagentState::Idle | SubagentState::Running | SubagentState::Waiting))
            .count();
        if active_count >= MAX_ACTIVE_SUBAGENTS {
            return Err(anyhow!(
                "Subagent concurrency cap ({}) reached",
                MAX_ACTIVE_SUBAGENTS
            ));
        }

        let depth = match parent_id {
            None => 0,
            Some(pid) => {
                let parent = inner
                    .members
                    .get(pid)
                    .ok_or_else(|| anyhow!("Unknown parent agent '{}'", pid))?;
                parent.depth + 1
            }
        };
        if depth > MAX_SUBAGENT_DEPTH {
            return Err(anyhow!(
                "Subagent depth {} exceeds MAX_SUBAGENT_DEPTH ({})",
                depth,
                MAX_SUBAGENT_DEPTH
            ));
        }

        let requested_slots = takt_slots.max(1);
        let used_slots: u32 = inner
            .members
            .values()
            .filter(|m| matches!(m.state, SubagentState::Idle | SubagentState::Running | SubagentState::Waiting))
            .map(|m| m.takt_slots)
            .sum();
        if used_slots + requested_slots > inner.takt_slot_capacity {
            return Err(anyhow!(
                "Takt admission denied: need {} slots, only {} of {} free",
                requested_slots,
                inner.takt_slot_capacity.saturating_sub(used_slots),
                inner.takt_slot_capacity
            ));
        }

        let member = SubagentMember {
            agent_id: agent_id.to_string(),
            parent_id: parent_id.map(str::to_string),
            role: role.to_string(),
            depth,
            state: SubagentState::Running,
            takt_slots: requested_slots,
            last_heartbeat_unix: now_unix,
            heartbeat_timeout_secs: heartbeat_timeout_secs.clamp(5, 3600),
            inbox_pending: 0,
        };
        inner.members.insert(agent_id.to_string(), member.clone());
        Ok(member)
    }

    pub fn set_state(&self, agent_id: &str, state: SubagentState, now_unix: i64) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let m = inner
            .members
            .get_mut(agent_id)
            .ok_or_else(|| anyhow!("Unknown agent '{}'", agent_id))?;
        m.state = state;
        m.last_heartbeat_unix = now_unix;
        Ok(())
    }

    /// Paperclip heartbeat update.
    pub fn heartbeat(&self, agent_id: &str, now_unix: i64) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let m = inner
            .members
            .get_mut(agent_id)
            .ok_or_else(|| anyhow!("Unknown agent '{}'", agent_id))?;
        m.last_heartbeat_unix = now_unix;
        Ok(())
    }

    /// Reap agents whose Paperclip heartbeat expired: mark `Stalled` and release their file claims.
    pub fn reap_stale_heartbeats(&self, now_unix: i64) -> Vec<String> {
        let mut inner = self.inner.lock().unwrap();
        let mut stalled = Vec::new();
        for m in inner.members.values_mut() {
            if matches!(m.state, SubagentState::Running | SubagentState::Waiting)
                && now_unix - m.last_heartbeat_unix > m.heartbeat_timeout_secs
            {
                m.state = SubagentState::Stalled;
                stalled.push(m.agent_id.clone());
            }
        }
        if !stalled.is_empty() {
            inner
                .file_claims
                .retain(|_, c| !stalled.contains(&c.owner_agent_id));
        }
        stalled
    }

    /// State-dependent delivery: deliver immediately if recipient is `Idle`/`Waiting`,
    /// queue for turn boundary if `Running`.
    pub fn send_message(
        &self,
        from: &str,
        to: &str,
        body: &str,
        now_unix: i64,
    ) -> Result<TeamMessage> {
        let mut inner = self.inner.lock().unwrap();
        let target_state = inner
            .members
            .get(to)
            .ok_or_else(|| anyhow!("Unknown recipient agent '{}'", to))?
            .state
            .clone();

        let delivery = match target_state {
            SubagentState::Idle | SubagentState::Waiting => "delivered_now",
            SubagentState::Running => "queued_for_turn_boundary",
            SubagentState::Stalled | SubagentState::Finished => {
                return Err(anyhow!(
                    "Cannot deliver message to agent '{}' in state {:?}",
                    to,
                    target_state
                ));
            }
        };

        let msg = TeamMessage {
            id: Uuid::new_v4().to_string(),
            from: from.to_string(),
            to: to.to_string(),
            body: body.to_string(),
            delivery: delivery.into(),
            created_at_unix: now_unix,
        };
        let q = inner.inboxes.entry(to.to_string()).or_default();
        q.push_back(msg.clone());
        let pending = q.len();
        if let Some(m) = inner.members.get_mut(to) {
            m.inbox_pending = pending;
        }
        Ok(msg)
    }

    pub fn list_team(&self) -> Vec<SubagentMember> {
        let inner = self.inner.lock().unwrap();
        inner.members.values().cloned().collect()
    }

    pub fn ask_user(
        &self,
        from_agent_id: &str,
        question: &str,
        options: Vec<String>,
        now_unix: i64,
    ) -> UserQuestion {
        let q = UserQuestion {
            id: Uuid::new_v4().to_string(),
            from_agent_id: from_agent_id.to_string(),
            question: question.to_string(),
            options,
            created_at_unix: now_unix,
        };
        self.inner.lock().unwrap().user_questions.push(q.clone());
        q
    }

    /// Record the SHA-256 hash of `path` when `agent_id` reads it.
    pub fn record_read(&self, agent_id: &str, path: &str, content: &str) -> String {
        let hash = content_sha256_hex(content);
        let norm = normalize_path(path);
        self.inner
            .lock()
            .unwrap()
            .read_sets
            .insert((agent_id.to_string(), norm), hash.clone());
        hash
    }

    /// Acquire an exclusive write claim on `path` for `agent_id`.
    pub fn claim_file(
        &self,
        agent_id: &str,
        path: &str,
        ttl_secs: i64,
        now_unix: i64,
    ) -> Result<FileClaim> {
        let norm = normalize_path(path);
        let mut inner = self.inner.lock().unwrap();
        if let Some(existing) = inner.file_claims.get(&norm) {
            if now_unix < existing.expires_at_unix && existing.owner_agent_id != agent_id {
                return Err(anyhow!(
                    "File '{}' is already claimed by agent '{}' until unix {}",
                    norm,
                    existing.owner_agent_id,
                    existing.expires_at_unix
                ));
            }
        }
        let claim = FileClaim {
            path: norm.clone(),
            owner_agent_id: agent_id.to_string(),
            claimed_at_unix: now_unix,
            expires_at_unix: now_unix + ttl_secs.clamp(10, 3600),
        };
        inner.file_claims.insert(norm, claim.clone());
        Ok(claim)
    }

    /// Fail-closed write guard: verifies no other agent holds an active claim on `path` AND
    /// that `current_content` still matches the hash in `agent_id`'s read-set (blocks stale reads).
    /// On success, updates `agent_id`'s read-set to `new_content`.
    pub fn verify_write_against_read_set(
        &self,
        agent_id: &str,
        path: &str,
        current_content: &str,
        new_content: &str,
        now_unix: i64,
    ) -> Result<String> {
        let norm = normalize_path(path);
        let mut inner = self.inner.lock().unwrap();

        if let Some(claim) = inner.file_claims.get(&norm) {
            if now_unix < claim.expires_at_unix && claim.owner_agent_id != agent_id {
                return Err(anyhow!(
                    "Write blocked: file '{}' is claimed by '{}'",
                    norm,
                    claim.owner_agent_id
                ));
            }
        }

        let expected_hash = inner
            .read_sets
            .get(&(agent_id.to_string(), norm.clone()))
            .ok_or_else(|| {
                anyhow!(
                    "Stale read blocked: agent '{}' has not read '{}' before writing",
                    agent_id,
                    norm
                )
            })?;

        let actual_hash = content_sha256_hex(current_content);
        if &actual_hash != expected_hash {
            return Err(anyhow!(
                "Stale read blocked: '{}' changed on disk since agent '{}' last read it (re-read required)",
                norm,
                agent_id
            ));
        }

        let new_hash = content_sha256_hex(new_content);
        inner
            .read_sets
            .insert((agent_id.to_string(), norm), new_hash.clone());
        Ok(new_hash)
    }

    pub fn list_claims(&self, now_unix: i64) -> Vec<FileClaim> {
        self.inner
            .lock()
            .unwrap()
            .file_claims
            .values()
            .filter(|c| now_unix < c.expires_at_unix)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_read_blocked_and_file_claims_enforce_exclusivity() {
        let hub = AsyncSubagentHub::new(8);
        let t0 = 1_700_000_000;
        hub.spawn_subagent("a1", None, "worker", 1, 60, t0).unwrap();
        hub.spawn_subagent("a2", None, "worker", 1, 60, t0).unwrap();

        // Both read v1
        hub.record_read("a1", "src/lib.rs", "fn main() { /* v1 */ }");
        hub.record_read("a2", "src/lib.rs", "fn main() { /* v1 */ }");

        // a1 claims file and writes v2
        hub.claim_file("a1", "src/lib.rs", 120, t0).unwrap();
        assert!(hub.claim_file("a2", "src/lib.rs", 120, t0 + 1).is_err());

        hub.verify_write_against_read_set(
            "a1",
            "src/lib.rs",
            "fn main() { /* v1 */ }",
            "fn main() { /* v2 */ }",
            t0 + 2,
        )
        .expect("a1 write against fresh read succeeds");

        // After a1's claim expires, a2 attempts to write based on stale v1 read -> BLOCKED
        let err = hub
            .verify_write_against_read_set(
                "a2",
                "src/lib.rs",
                "fn main() { /* v2 */ }",
                "fn main() { /* a2 overwrite */ }",
                t0 + 200,
            )
            .unwrap_err();
        assert!(err.to_string().contains("Stale read blocked"));
    }

    #[test]
    fn depth_caps_takt_admission_heartbeats_and_state_dependent_delivery() {
        let hub = AsyncSubagentHub::new(4);
        let t0 = 1_700_000_000;

        hub.spawn_subagent("root", None, "coord", 1, 30, t0).unwrap();
        hub.spawn_subagent("d1", Some("root"), "worker", 1, 30, t0).unwrap();
        hub.spawn_subagent("d2", Some("d1"), "worker", 1, 30, t0).unwrap();
        hub.spawn_subagent("d3", Some("d2"), "worker", 1, 30, t0).unwrap();

        // Depth 4 exceeds MAX_SUBAGENT_DEPTH (3) -> rejected
        assert!(hub.spawn_subagent("d4", Some("d3"), "worker", 1, 30, t0).is_err());
        // Takt capacity (4) exhausted -> rejected
        assert!(hub.spawn_subagent("extra", None, "worker", 1, 30, t0).is_err());

        // State-dependent delivery: running -> queued, idle -> delivered_now
        let m1 = hub.send_message("root", "d1", "ping while running", t0).unwrap();
        assert_eq!(m1.delivery, "queued_for_turn_boundary");

        hub.set_state("d1", SubagentState::Idle, t0 + 1).unwrap();
        let m2 = hub.send_message("root", "d1", "ping while idle", t0 + 2).unwrap();
        assert_eq!(m2.delivery, "delivered_now");

        // Heartbeat timeout reaps stalled agents and releases their file claims
        hub.claim_file("d2", "src/a.rs", 300, t0).unwrap();
        let stalled = hub.reap_stale_heartbeats(t0 + 40);
        assert!(stalled.contains(&"d2".to_string()));
        assert!(hub.list_claims(t0 + 40).is_empty());
    }
}
