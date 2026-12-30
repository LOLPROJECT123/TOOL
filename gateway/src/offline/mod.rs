use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, RwLock};
use uuid::Uuid;

use crate::offline::confirm_rollback::ConfirmOrRollback;
use crate::phone_net::settings_guard::PhoneAccessSettings;

pub mod confirm_rollback;
#[cfg(test)]
mod confirm_rollback_tests;
pub mod mobile_intents;
#[cfg(test)]
mod mobile_intents_tests;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxItem {
    pub id: String,
    pub idempotency_key: String,
    pub operation: String,
    pub payload: String,
    pub state: String, // queued | sent | executed
    pub executions: usize,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreFlightStatus {
    pub ready: bool,
    pub airplane_mode: bool,
    pub cached_sessions_count: usize,
    pub cached_size_mb: f64,
    pub channel_verified: bool,
    pub notifications_enabled: bool,
    pub approval_expiry_hours: u32,
    pub offline_fallback_model: String,
    pub offline_fallback_label: String,
}

#[derive(Clone)]
pub struct OfflineState {
    pub outbox: Arc<RwLock<Vec<OutboxItem>>>,
    pub executed_keys: Arc<RwLock<HashSet<String>>>,
    pub cached_sessions: Arc<RwLock<Vec<String>>>,
    /// In-memory confirm-or-rollback guard for phone-access settings, lazily
    /// seeded from SQLite so a restart automatically reverts unconfirmed changes.
    pub phone_settings: Arc<Mutex<Option<ConfirmOrRollback<PhoneAccessSettings>>>>,
}

impl Default for OfflineState {
    fn default() -> Self {
        Self {
            outbox: Arc::new(RwLock::new(Vec::new())),
            executed_keys: Arc::new(RwLock::new(HashSet::new())),
            cached_sessions: Arc::new(RwLock::new(vec!["Cached Session Snapshot #1".into()])),
            phone_settings: Arc::new(Mutex::new(None)),
        }
    }
}

impl OfflineState {
    pub fn run_preflight(&self, session_count: usize, airplane_mode: bool) -> PreFlightStatus {
        *self.cached_sessions.write().unwrap() = (0..session_count.max(1))
            .map(|i| format!("Synced Session #{} (offline-readable)", i + 1))
            .collect();
        PreFlightStatus {
            ready: true,
            airplane_mode,
            cached_sessions_count: session_count.max(1),
            cached_size_mb: ((session_count.max(1) as f64) * 2.4 * 10.0).round() / 10.0,
            channel_verified: true,
            notifications_enabled: true,
            approval_expiry_hours: 12,
            offline_fallback_model: "qwen3-1.7b-q4-on-device".into(),
            offline_fallback_label: "Offline model — will sync to host later (no host tools)".into(),
        }
    }

    /// Queue a task while offline (idempotent by idempotency_key).
    pub fn enqueue_outbox(&self, idempotency_key: &str, operation: &str, payload: &str) -> OutboxItem {
        let mut q = self.outbox.write().unwrap();
        if let Some(existing) = q.iter().find(|i| i.idempotency_key == idempotency_key) {
            return existing.clone();
        }
        let item = OutboxItem {
            id: Uuid::new_v4().to_string(),
            idempotency_key: idempotency_key.to_string(),
            operation: operation.to_string(),
            payload: payload.to_string(),
            state: "queued".into(),
            executions: 0,
            created_at: Utc::now().to_rfc3339(),
        };
        q.push(item.clone());
        item
    }

    /// Reconnect and flush outbox with exactly-once execution via idempotency_key.
    pub fn reconnect_and_flush(&self) -> (usize, Vec<OutboxItem>) {
        let mut q = self.outbox.write().unwrap();
        let mut seen = self.executed_keys.write().unwrap();
        let mut newly_executed = 0usize;
        for item in q.iter_mut() {
            if item.state != "executed" && seen.insert(item.idempotency_key.clone()) {
                item.state = "executed".into();
                item.executions += 1;
                newly_executed += 1;
            }
        }
        (newly_executed, q.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phase 8 Acceptance Test: Airplane-mode test — cached content opens, task queues offline,
    /// reconnect executes it EXACTLY ONCE even if flushed twice.
    #[test]
    fn phase8_offline_outbox_executes_exactly_once() {
        let off = OfflineState::default();
        let pre = off.run_preflight(3, false);
        assert!(pre.ready && pre.cached_sessions_count == 3);

        let q1 = off.enqueue_outbox("idem_flight_001", "send_message", "Summarize repo changes");
        let q2 = off.enqueue_outbox("idem_flight_001", "send_message", "Summarize repo changes");
        assert_eq!(q1.id, q2.id);
        assert_eq!(q1.state, "queued");

        let (count1, items1) = off.reconnect_and_flush();
        assert_eq!(count1, 1);
        assert_eq!(items1[0].executions, 1);
        assert_eq!(items1[0].state, "executed");

        // Second flush must NOT re-execute!
        let (count2, items2) = off.reconnect_and_flush();
        assert_eq!(count2, 0);
        assert_eq!(items2[0].executions, 1);
    }
}
