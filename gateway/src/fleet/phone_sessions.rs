//! Headscale phone sessions, owner-approved pairing, scoped device keys, store-and-forward
//! flight approvals, <=60s revocation, Herdr machine registry, MausBot sleep/wake lifecycle,
//! and omp-cloud recipe-hash / branch-only return (issue #45).

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use uuid::Uuid;

pub const MAX_REVOCATION_SLA_SECS: i64 = 60;
const DB_SETTING_KEY: &str = "headscale_phone_devices_v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MachineSleepState {
    Awake,
    Sleeping,
    Waking,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffReceipt {
    pub recipe_sha256: String,
    pub return_branch: String,
    pub recorded_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhoneDeviceRecord {
    pub device_id: String,
    pub display_name: String,
    pub headscale_node_ip: String,
    pub key_hash: String,
    pub scopes: Vec<String>,
    pub issued_at_unix: i64,
    pub expires_at_unix: i64,
    pub revoked_at_unix: Option<i64>,
    /// Revocation cache TTL in seconds (strictly <= 60s; in-process revocation is immediate).
    pub revocation_sla_secs: i64,
    /// MausBot sleep/wake lifecycle state (Herdr machine registry).
    pub sleep_state: MachineSleepState,
    pub last_handoff: Option<HandoffReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhonePairResult {
    pub device: PhoneDeviceRecord,
    /// Returned once at pairing time; only SHA-256(key) is persisted in SQLite.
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

fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    format!("{:x}", h.finalize())
}

fn load_devices(db: &Database) -> Vec<PhoneDeviceRecord> {
    db.get_setting(DB_SETTING_KEY)
        .ok()
        .flatten()
        .and_then(|(v, _)| serde_json::from_value::<Vec<PhoneDeviceRecord>>(v).ok())
        .unwrap_or_default()
}

fn save_devices(db: &Database, devices: &[PhoneDeviceRecord]) -> Result<()> {
    let val = serde_json::to_value(devices)?;
    db.set_setting(DB_SETTING_KEY, &val, true)?;
    Ok(())
}

/// Validate that `ip_str` is a valid Headscale/Tailscale CGNAT (`100.64.0.0/10`) or private LAN IPv4.
pub fn is_valid_headscale_or_lan_ip(ip_str: &str) -> bool {
    let Ok(ip) = ip_str.trim().parse::<Ipv4Addr>() else {
        return false;
    };
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    is_cgnat || ip.is_private() || ip.is_loopback()
}

pub fn pairing_approval_summary(display_name: &str, headscale_node_ip: &str) -> String {
    format!("headscale_pair:{}:{}", display_name.trim(), headscale_node_ip.trim())
}

/// Owner-approved Headscale phone pairing: verifies a bound `pairing_approval_code` via
/// `db.decide_approval`, validates the Headscale/LAN IP, and persists SHA-256(key) in SQLite.
#[allow(clippy::too_many_arguments)]
pub fn register_device_with_pairing_code(
    db: &Database,
    session_id: &str,
    display_name: &str,
    headscale_node_ip: &str,
    scopes: Vec<String>,
    ttl_secs: i64,
    pairing_approval_code: &str,
    approver: &str,
    now_unix: i64,
) -> Result<PhonePairResult> {
    if display_name.trim().is_empty() {
        return Err(anyhow!("display_name is required"));
    }
    if !is_valid_headscale_or_lan_ip(headscale_node_ip) {
        return Err(anyhow!(
            "headscale_node_ip '{}' must be a valid Headscale CGNAT (100.64.0.0/10) or private LAN IPv4.",
            headscale_node_ip
        ));
    }
    let summary = pairing_approval_summary(display_name, headscale_node_ip);
    let binding = ApprovalBinding {
        session_id,
        action_summary: &summary,
    };
    match db.decide_approval(pairing_approval_code, "approved", approver, Some(binding))? {
        ApprovalOutcome::Decided(_) => {}
        ApprovalOutcome::BoundElsewhere(_) => {
            return Err(anyhow!(
                "Pairing approval code is bound to a different device or Headscale IP."
            ));
        }
        ApprovalOutcome::LockedOut { .. } => {
            return Err(anyhow!("Pairing approval code locked out."));
        }
        ApprovalOutcome::NotFound => {
            return Err(anyhow!("Pairing approval code not found or already consumed."));
        }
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
        device_id,
        display_name: display_name.trim().to_string(),
        headscale_node_ip: headscale_node_ip.trim().to_string(),
        key_hash,
        scopes: eff_scopes,
        issued_at_unix: now_unix,
        expires_at_unix: now_unix + ttl_secs.clamp(300, 86_400 * 30),
        revoked_at_unix: None,
        revocation_sla_secs: MAX_REVOCATION_SLA_SECS,
        sleep_state: MachineSleepState::Awake,
        last_handoff: None,
    };
    let mut devices = load_devices(db);
    devices.push(rec.clone());
    save_devices(db, &devices)?;

    Ok(PhonePairResult {
        device: rec,
        scoped_device_key: raw_key,
    })
}

/// Immediately revoke a paired phone device and persist to SQLite (<= 60s SLA).
pub fn revoke_device(db: &Database, device_id: &str, now_unix: i64) -> Result<PhoneDeviceRecord> {
    let mut devices = load_devices(db);
    let rec = devices
        .iter_mut()
        .find(|d| d.device_id == device_id)
        .ok_or_else(|| anyhow!("Phone device '{}' not found", device_id))?;
    rec.revoked_at_unix = Some(now_unix);
    let updated = rec.clone();
    save_devices(db, &devices)?;
    Ok(updated)
}

/// MausBot sleep/wake lifecycle transition on a registered Herdr machine/device.
pub fn set_sleep_state(
    db: &Database,
    device_id: &str,
    state: MachineSleepState,
) -> Result<PhoneDeviceRecord> {
    let mut devices = load_devices(db);
    let rec = devices
        .iter_mut()
        .find(|d| d.device_id == device_id)
        .ok_or_else(|| anyhow!("Device '{}' not found", device_id))?;
    if rec.revoked_at_unix.is_some() {
        return Err(anyhow!("Revoked device '{}' cannot change sleep state", device_id));
    }
    rec.sleep_state = state;
    let updated = rec.clone();
    save_devices(db, &devices)?;
    Ok(updated)
}

/// omp-cloud handoff receipt: requires 64-char hex `recipe_sha256` and branch-only return
/// (rejects direct return to `main` or `master`).
pub fn record_handoff_receipt(
    db: &Database,
    device_id: &str,
    recipe_sha256: &str,
    return_branch: &str,
    now_unix: i64,
) -> Result<PhoneDeviceRecord> {
    let sha = recipe_sha256.trim();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(anyhow!("recipe_sha256 must be a 64-character hex SHA-256"));
    }
    let branch = return_branch.trim();
    if branch.is_empty()
        || branch.eq_ignore_ascii_case("main")
        || branch.eq_ignore_ascii_case("master")
        || branch.contains("..")
    {
        return Err(anyhow!(
            "omp-cloud handoff requires a non-main branch-only return target (got '{}')",
            branch
        ));
    }
    let mut devices = load_devices(db);
    let rec = devices
        .iter_mut()
        .find(|d| d.device_id == device_id)
        .ok_or_else(|| anyhow!("Device '{}' not found", device_id))?;
    rec.last_handoff = Some(HandoffReceipt {
        recipe_sha256: sha.to_string(),
        return_branch: branch.to_string(),
        recorded_at_unix: now_unix,
    });
    let updated = rec.clone();
    save_devices(db, &devices)?;
    Ok(updated)
}

/// Fail-closed device key verification against SQLite state.
pub fn verify_key(
    db: &Database,
    raw_key: &str,
    required_scope: &str,
    now_unix: i64,
) -> Result<PhoneDeviceRecord> {
    let hash = sha256_hex(raw_key);
    let devices = load_devices(db);
    let rec = devices
        .into_iter()
        .find(|d| d.key_hash == hash)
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
    Ok(rec)
}

/// Store-and-forward flight approval redemption: verifies device key + bound approval code.
pub fn submit_flight_approval(
    db: &Database,
    sub: &FlightApprovalSubmission,
    now_unix: i64,
) -> Result<FlightApprovalResult> {
    let dev = verify_key(db, &sub.device_key, "approve_only", now_unix)?;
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

pub fn list_devices(db: &Database) -> Vec<PhoneDeviceRecord> {
    load_devices(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::tempdir;

    #[test]
    fn owner_approved_headscale_pairing_sleep_handoff_flight_approval_and_revocation_persist() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let sess = db
            .create_session("phone", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();
        let expires = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
        let t0 = 1_700_000_000;

        // 1. Public IP rejected; unapproved pairing rejected
        assert!(register_device_with_pairing_code(
            &db,
            &sess.id,
            "Pixel 9",
            "8.8.8.8",
            vec!["approve_only".into()],
            3600,
            "FAKE",
            "owner",
            t0
        )
        .is_err());

        let pair_summary = pairing_approval_summary("Pixel 9", "100.64.0.12");
        let (_rec, pair_code) = db
            .create_pending_approval(&sess.id, &pair_summary, "high", &expires)
            .unwrap();

        let paired = register_device_with_pairing_code(
            &db,
            &sess.id,
            "Pixel 9",
            "100.64.0.12",
            vec!["approve_only".into()],
            3600,
            &pair_code,
            "owner",
            t0,
        )
        .unwrap();
        assert!(paired.device.revocation_sla_secs <= 60);

        // 2. MausBot sleep/wake + omp-cloud branch-only handoff (rejects main!)
        let sleeping = set_sleep_state(&db, &paired.device.device_id, MachineSleepState::Sleeping).unwrap();
        assert_eq!(sleeping.sleep_state, MachineSleepState::Sleeping);
        let recipe = "a".repeat(64);
        assert!(record_handoff_receipt(&db, &paired.device.device_id, &recipe, "main", t0).is_err());
        let handed = record_handoff_receipt(
            &db,
            &paired.device.device_id,
            &recipe,
            "handoff/fix-1",
            t0,
        )
        .unwrap();
        assert_eq!(handed.last_handoff.unwrap().return_branch, "handoff/fix-1");

        // 3. Flight approval succeeds with bound approval code
        let (_a_rec, action_code) = db
            .create_pending_approval(&sess.id, "git push origin handoff/fix-1", "high", &expires)
            .unwrap();
        let res = submit_flight_approval(
            &db,
            &FlightApprovalSubmission {
                device_key: paired.scoped_device_key.clone(),
                approval_code: action_code,
                session_id: sess.id.clone(),
                action_summary: "git push origin handoff/fix-1".into(),
                decision: "approved".into(),
                queued_offline_at_unix: t0 - 120,
            },
            t0 + 2,
        )
        .unwrap();
        assert!(res.accepted);

        // 4. Revocation persists in SQLite and blocks immediately (<= 60s SLA)
        revoke_device(&db, &paired.device.device_id, t0 + 5).unwrap();
        assert!(verify_key(&db, &paired.scoped_device_key, "approve_only", t0 + 5).is_err());
    }
}
