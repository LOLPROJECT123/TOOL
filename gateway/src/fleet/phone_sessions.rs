//! Headscale phone sessions, scoped device keys, store-and-forward flight approvals,
//! and <=60s revocation (issue #45).

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

pub const MAX_REVOCATION_SLA_SECS: i64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhoneDeviceRecord {
    pub device_id: String,
    pub display_name: String,
    pub headscale_node_ip: String,
    pub scopes: Vec<String>,
    pub issued_at_unix: i64,
    pub expires_at_unix: i64,
    pub revoked_at_unix: Option<i64>,
    /// Revocation cache TTL in seconds (strictly <= 60s; in-process revocation is immediate).
    pub revocation_sla_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhonePairResult {
    pub device: PhoneDeviceRecord,
    /// Returned once at pairing time; only SHA-256(key) is retained.
    pub scoped_device_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlightApprovalSubmission {
    pub device_key: String,
    pub approval_code: String,
    pub session_id: String,
    pub action_summary: String,
    pub decision: String, // approved | denied
    pub queued_offline_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlightApprovalResult {
    pub accepted: bool,
    pub device_id: String,
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Default)]
pub struct PhoneSessionRegistry {
    /// sha256(device_key) -> PhoneDeviceRecord
    devices_by_key_hash: Arc<Mutex<HashMap<String, PhoneDeviceRecord>>>,
    /// device_id -> key_hash
    id_to_hash: Arc<Mutex<HashMap<String, String>>>,
}

static GLOBAL_PHONE_REGISTRY: OnceLock<PhoneSessionRegistry> = OnceLock::new();

pub fn global_phone_registry() -> &'static PhoneSessionRegistry {
    GLOBAL_PHONE_REGISTRY.get_or_init(PhoneSessionRegistry::default)
}

fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    format!("{:x}", h.finalize())
}

impl PhoneSessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pair a phone over Headscale/WireGuard with a scoped, expiring device key.
    pub fn register_device(
        &self,
        display_name: &str,
        headscale_node_ip: &str,
        scopes: Vec<String>,
        ttl_secs: i64,
        now_unix: i64,
    ) -> Result<PhonePairResult> {
        if display_name.trim().is_empty() || headscale_node_ip.trim().is_empty() {
            return Err(anyhow!("display_name and headscale_node_ip are required"));
        }
        let device_id = format!("phone-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let raw_key = format!("hsdk_{}_{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let key_hash = sha256_hex(&raw_key);
        let eff_scopes = if scopes.is_empty() {
            vec!["approve_only".into(), "read_sessions".into()]
        } else {
            scopes
        };
        let rec = PhoneDeviceRecord {
            device_id: device_id.clone(),
            display_name: display_name.trim().to_string(),
            headscale_node_ip: headscale_node_ip.trim().to_string(),
            scopes: eff_scopes,
            issued_at_unix: now_unix,
            expires_at_unix: now_unix + ttl_secs.clamp(300, 86_400 * 30),
            revoked_at_unix: None,
            revocation_sla_secs: MAX_REVOCATION_SLA_SECS,
        };
        self.devices_by_key_hash
            .lock()
            .unwrap()
            .insert(key_hash.clone(), rec.clone());
        self.id_to_hash.lock().unwrap().insert(device_id, key_hash);
        Ok(PhonePairResult {
            device: rec,
            scoped_device_key: raw_key,
        })
    }

    /// Immediately revoke a paired phone device (effective immediately, well within <=60s SLA).
    pub fn revoke_device(&self, device_id: &str, now_unix: i64) -> Result<PhoneDeviceRecord> {
        let key_hash = self
            .id_to_hash
            .lock()
            .unwrap()
            .get(device_id)
            .cloned()
            .ok_or_else(|| anyhow!("Phone device '{}' not found", device_id))?;
        let mut map = self.devices_by_key_hash.lock().unwrap();
        let rec = map
            .get_mut(&key_hash)
            .ok_or_else(|| anyhow!("Phone device '{}' not found", device_id))?;
        rec.revoked_at_unix = Some(now_unix);
        Ok(rec.clone())
    }

    /// Verify a scoped device key (fail-closed on unknown, revoked, expired, or missing scope).
    pub fn verify_key(
        &self,
        raw_key: &str,
        required_scope: &str,
        now_unix: i64,
    ) -> Result<PhoneDeviceRecord> {
        let hash = sha256_hex(raw_key);
        let map = self.devices_by_key_hash.lock().unwrap();
        let rec = map
            .get(&hash)
            .ok_or_else(|| anyhow!("Invalid phone device key"))?;
        if rec.revoked_at_unix.is_some() {
            return Err(anyhow!("Phone device '{}' has been revoked", rec.device_id));
        }
        if now_unix >= rec.expires_at_unix {
            return Err(anyhow!("Phone device '{}' key expired", rec.device_id));
        }
        if !rec.scopes.iter().any(|s| s == required_scope) {
            return Err(anyhow!(
                "Phone device '{}' lacks scope '{}'",
                rec.device_id,
                required_scope
            ));
        }
        Ok(rec.clone())
    }

    /// Store-and-forward flight approval redemption: verifies device key + command-bound approval code.
    pub fn submit_flight_approval(
        &self,
        db: &Database,
        sub: &FlightApprovalSubmission,
        now_unix: i64,
    ) -> Result<FlightApprovalResult> {
        let dev = self.verify_key(&sub.device_key, "approve_only", now_unix)?;
        let decision = match sub.decision.as_str() {
            "approved" | "denied" => sub.decision.as_str(),
            other => return Err(anyhow!("Invalid decision '{}': expected approved|denied", other)),
        };

        let binding = ApprovalBinding {
            session_id: &sub.session_id,
            action_summary: &sub.action_summary,
        };
        let decided_by = format!("phone:{}", dev.device_id);
        match db.decide_approval(&sub.approval_code, decision, &decided_by, Some(binding))? {
            ApprovalOutcome::Decided(_) => Ok(FlightApprovalResult {
                accepted: true,
                device_id: dev.device_id,
                status: decision.into(),
                detail: format!(
                    "Flight approval (queued at unix {}) applied via bound approval code.",
                    sub.queued_offline_at_unix
                ),
            }),
            ApprovalOutcome::BoundElsewhere(_) => Err(anyhow!(
                "Approval code is bound to a different session or action"
            )),
            ApprovalOutcome::LockedOut { .. } => Err(anyhow!("Approval code locked out")),
            ApprovalOutcome::NotFound => Err(anyhow!("Approval code not found or already decided")),
        }
    }

    pub fn list_devices(&self) -> Vec<PhoneDeviceRecord> {
        self.devices_by_key_hash
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::tempdir;

    #[test]
    fn scoped_phone_key_flight_approval_and_immediate_revocation_work() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let sess = db
            .create_session("phone", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();
        let expires = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
        let (_rec, code) = db
            .create_pending_approval(&sess.id, "git push origin main", "high", &expires)
            .unwrap();

        let reg = PhoneSessionRegistry::new();
        let t0 = 1_700_000_000;
        let paired = reg
            .register_device("Pixel 9", "100.64.0.12", vec!["approve_only".into()], 3600, t0)
            .unwrap();
        assert!(paired.device.revocation_sla_secs <= 60);

        // Wrong scope fails closed
        assert!(reg.verify_key(&paired.scoped_device_key, "send_message", t0 + 1).is_err());

        // Flight approval succeeds with exact bound approval code
        let res = reg
            .submit_flight_approval(
                &db,
                &FlightApprovalSubmission {
                    device_key: paired.scoped_device_key.clone(),
                    approval_code: code,
                    session_id: sess.id.clone(),
                    action_summary: "git push origin main".into(),
                    decision: "approved".into(),
                    queued_offline_at_unix: t0 - 120,
                },
                t0 + 2,
            )
            .unwrap();
        assert!(res.accepted);

        // Revocation takes effect immediately (<= 60s SLA)
        reg.revoke_device(&paired.device.device_id, t0 + 5).unwrap();
        assert!(reg.verify_key(&paired.scoped_device_key, "approve_only", t0 + 5).is_err());
    }
}
