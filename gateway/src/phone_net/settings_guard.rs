//! Confirm-or-rollback guard and HTTP routes for phone-access settings
//! (TOOL issue #45).
//!
//! No phone listener socket is opened yet: every response honestly reports
//! `"phone_access": "not_built"` and `"listener_active": false`. Pending
//! proposals live only in memory inside `ConfirmOrRollback` and are lazily
//! seeded from SQLite so a restart automatically reverts unconfirmed changes.

use crate::api::AppState;
use crate::db::Database;
use crate::offline::confirm_rollback::{ConfirmOrRollback, RollbackError, RollbackReason};
use crate::phone_net::checks;
use crate::principal::{peer_is_loopback, OwnerOnly};
use crate::privacy;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::Mutex;

/// SQLite `settings` table key holding the last committed phone-access config.
pub const SETTINGS_KEY: &str = "phone_access_settings";
/// Default confirmation window when the caller omits `window_secs`.
pub const DEFAULT_WINDOW_SECS: i64 = 60;
/// Maximum accepted JSON request body size in bytes.
const MAX_BODY_BYTES: usize = 4096;

/// Persisted phone-access settings guarded by confirm-or-rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneAccessSettings {
    pub enabled: bool,
    pub interface_name: Option<String>,
    pub bind_address: Option<String>,
    pub prefix: Option<u8>,
    pub port: Option<u16>,
}

impl Default for PhoneAccessSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            interface_name: None,
            bind_address: None,
            prefix: None,
            port: None,
        }
    }
}

impl PhoneAccessSettings {
    /// Deterministic SHA-256 over versioned, field-tagged, length-prefixed
    /// canonical representations of all fields.
    pub fn canonical_sha256(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(b"phone_access_settings_v1");
        hasher.update([u8::from(self.enabled)]);
        hash_opt_str(&mut hasher, b"iface", self.interface_name.as_deref());
        hash_opt_str(&mut hasher, b"bind", self.bind_address.as_deref());
        hash_opt_u8(&mut hasher, b"prefix", self.prefix);
        hash_opt_u16(&mut hasher, b"port", self.port);
        hasher.finalize().into()
    }

    /// Lowercase hex encoding of [`Self::canonical_sha256`].
    pub fn canonical_sha256_hex(&self) -> String {
        hex_lower(&self.canonical_sha256())
    }
}

fn hash_opt_str(hasher: &mut Sha256, tag: &[u8], val: Option<&str>) {
    hasher.update(tag);
    match val {
        None => hasher.update([0u8]),
        Some(s) => {
            hasher.update([1u8]);
            hasher.update((s.len() as u64).to_be_bytes());
            hasher.update(s.as_bytes());
        }
    }
}

fn hash_opt_u8(hasher: &mut Sha256, tag: &[u8], val: Option<u8>) {
    hasher.update(tag);
    match val {
        None => hasher.update([0u8]),
        Some(v) => hasher.update([1u8, v]),
    }
}

fn hash_opt_u16(hasher: &mut Sha256, tag: &[u8], val: Option<u16>) {
    hasher.update(tag);
    match val {
        None => hasher.update([0u8]),
        Some(v) => {
            hasher.update([1u8]);
            hasher.update(v.to_be_bytes());
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn is_lower_hex_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn now_unix() -> i64 {
    Utc::now().timestamp()
}

fn guard_error(status: StatusCode, msg: &str) -> Response {
    (
        status,
        Json(json!({
            "error": msg,
            "phone_access": "not_built",
            "listener_active": false,
        })),
    )
        .into_response()
}

fn not_here() -> Response {
    guard_error(
        StatusCode::FORBIDDEN,
        "Phone access settings can be changed only on the computer running TOOL.",
    )
}

fn audit_settings(db: &Database, actor: &str, outcome: &str, reason: &str) {
    if let Err(e) = db.record_audit(
        "phone-access",
        actor,
        "phone_access",
        SETTINGS_KEY,
        "none",
        None,
        None,
        outcome,
        reason,
    ) {
        tracing::warn!(cause = %e, "A phone access settings audit entry could not be written.");
    }
}

fn load_committed(db: &Database) -> anyhow::Result<PhoneAccessSettings> {
    let raw: Option<String> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT value_json FROM settings WHERE key = ?1",
            params![SETTINGS_KEY],
            |row| row.get(0),
        )
        .optional()?)
    })?;
    let Some(json_str) = raw else {
        return Ok(PhoneAccessSettings::default());
    };
    let parsed: PhoneAccessSettings = match serde_json::from_str(&json_str) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(cause = %e, "Stored phone_access_settings JSON is corrupt; failing closed to disabled.");
            return Ok(PhoneAccessSettings::default());
        }
    };
    match validate_fields(parsed) {
        Ok(valid) => Ok(valid),
        Err((_, msg)) => {
            tracing::error!(reason = %msg, "Stored phone_access_settings failed validation; failing closed to disabled.");
            Ok(PhoneAccessSettings::default())
        }
    }
}

fn persist_committed(db: &Database, settings: &PhoneAccessSettings) -> anyhow::Result<()> {
    let val = serde_json::to_value(settings)?;
    db.set_setting(SETTINGS_KEY, &val, false)
}

fn ensure_guard<'a>(
    slot: &'a mut Option<ConfirmOrRollback<PhoneAccessSettings>>,
    db: &Database,
) -> anyhow::Result<&'a mut ConfirmOrRollback<PhoneAccessSettings>> {
    if slot.is_none() {
        let committed = load_committed(db)?;
        *slot = Some(ConfirmOrRollback::new(committed));
    }
    Ok(slot.as_mut().expect("populated above"))
}

fn lock_guard(
    mutex: &Mutex<Option<ConfirmOrRollback<PhoneAccessSettings>>>,
) -> std::sync::MutexGuard<'_, Option<ConfirmOrRollback<PhoneAccessSettings>>> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn validate_fields(
    mut proposed: PhoneAccessSettings,
) -> Result<PhoneAccessSettings, (StatusCode, String)> {
    if !proposed.enabled {
        // A-4: clear optional fields when disabling so stored state is canonical.
        proposed.interface_name = None;
        proposed.bind_address = None;
        proposed.prefix = None;
        proposed.port = None;
        return Ok(proposed);
    }

    let raw_iface = proposed.interface_name.take().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "interface_name is required when enabling phone access.".into(),
        )
    })?;
    let iface = raw_iface.trim();
    if iface.is_empty() || iface.chars().count() > 128 || iface.chars().any(|c| c.is_control()) {
        return Err((
            StatusCode::BAD_REQUEST,
            "interface_name must be 1..=128 characters with no control characters.".into(),
        ));
    }
    proposed.interface_name = Some(iface.to_string());

    let raw_addr = proposed.bind_address.take().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "bind_address is required when enabling phone access.".into(),
        )
    })?;
    let ip: IpAddr = raw_addr.trim().parse().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "bind_address must be a valid IPv4 or IPv6 address.".into(),
        )
    })?;
    if let Err(why) = checks::private_address(ip) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("bind_address must be a private address (rejected: {why})."),
        ));
    }
    proposed.bind_address = Some(ip.to_string());

    let prefix = proposed.prefix.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "prefix is required when enabling phone access.".into(),
        )
    })?;
    let max_prefix = match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    if prefix == 0 || prefix > max_prefix {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("prefix must be between 1 and {max_prefix} for this address family."),
        ));
    }

    let port = proposed.port.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "port is required when enabling phone access.".into(),
        )
    })?;
    if port < 1024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "port must be between 1024 and 65535.".into(),
        ));
    }

    Ok(proposed)
}

fn validate_proposed(
    db: &Database,
    proposed: PhoneAccessSettings,
) -> Result<PhoneAccessSettings, (StatusCode, String)> {
    if proposed.enabled {
        if let Some(cause) = privacy::airplane_cause(db) {
            return Err((
                StatusCode::FORBIDDEN,
                privacy::sentence(
                    cause,
                    "phone access cannot be enabled",
                    "enable phone access",
                ),
            ));
        }
    }
    validate_fields(proposed)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeRequest {
    enabled: bool,
    interface_name: Option<String>,
    bind_address: Option<String>,
    prefix: Option<u8>,
    port: Option<u16>,
    window_secs: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmRequest {
    change_id: String,
    confirm_token: String,
    proposed_sha256: String,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/phone-access/settings", get(get_settings_handler))
        .route("/phone-access/settings/propose", post(propose_handler))
        .route("/phone-access/settings/confirm", post(confirm_handler))
        .route("/phone-access/settings/rollback", post(rollback_handler))
}

async fn read_json_body<T: for<'de> Deserialize<'de>>(request: Request) -> Result<T, Response> {
    let bytes = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| {
            guard_error(
                StatusCode::BAD_REQUEST,
                "Request body is invalid or exceeds the maximum allowed size.",
            )
        })?;
    serde_json::from_slice::<T>(&bytes).map_err(|_| {
        guard_error(
            StatusCode::BAD_REQUEST,
            "Request body must be valid JSON with no unknown fields.",
        )
    })
}

fn reason_str(reason: RollbackReason) -> &'static str {
    match reason {
        RollbackReason::WindowExpired => "window_expired",
        RollbackReason::ClockRollback => "clock_rollback",
        RollbackReason::TooManyFailedAttempts => "too_many_failed_attempts",
        RollbackReason::ManualRollback => "manual_rollback",
    }
}

fn get_settings_locked(
    state: &AppState,
    actor: &str,
    now_override: Option<i64>,
) -> anyhow::Result<Value> {
    let (committed, effective, pending, expired_reason, last_reason) = {
        let mut slot = lock_guard(&state.offline.phone_settings);
        let guard = ensure_guard(&mut slot, &state.db)?;
        let now = now_override.unwrap_or_else(now_unix);
        let expired = guard.tick(now);
        let effective = guard.effective(now).clone();
        let committed = guard.committed().clone();
        let pending = guard.pending_metadata();
        let last_reason = guard.last_rollback_reason().map(reason_str);
        (committed, effective, pending, expired, last_reason)
    };
    if let Some(reason) = expired_reason {
        audit_settings(
            &state.db,
            actor,
            "settings_rolled_back",
            &format!("pending phone access settings rolled back: {reason}"),
        );
    }
    Ok(json!({
        "phone_access": "not_built",
        "listener_active": false,
        "committed": committed,
        "effective": effective,
        "pending": pending,
        "last_rollback_reason": last_reason,
    }))
}

#[cfg(test)]
pub(crate) fn get_settings_at(state: &AppState, actor: &str, now: i64) -> Value {
    get_settings_locked(state, actor, Some(now)).expect("load phone_access_settings")
}

fn rollback_locked(
    state: &AppState,
    actor: &str,
    now_override: Option<i64>,
) -> anyhow::Result<Value> {
    let (rolled_back, reason, committed, effective) = {
        let mut slot = lock_guard(&state.offline.phone_settings);
        let guard = ensure_guard(&mut slot, &state.db)?;
        let now = now_override.unwrap_or_else(now_unix);
        let expired = guard.tick(now);
        let manual = if expired.is_none() {
            guard.rollback_now()
        } else {
            false
        };
        let rolled_back = expired.is_some() || manual;
        let reason = expired.or_else(|| manual.then_some(RollbackReason::ManualRollback));
        let committed = guard.committed().clone();
        let effective = guard.effective(now).clone();
        (rolled_back, reason, committed, effective)
    };
    if let Some(r) = reason {
        audit_settings(
            &state.db,
            actor,
            "settings_rolled_back",
            &format!("phone access settings rolled back: {r}"),
        );
    }
    Ok(json!({
        "phone_access": "not_built",
        "listener_active": false,
        "rolled_back": rolled_back,
        "committed": committed,
        "effective": effective,
    }))
}

#[cfg(test)]
pub(crate) fn rollback_at(state: &AppState, actor: &str, now: i64) -> Value {
    rollback_locked(state, actor, Some(now)).expect("load phone_access_settings")
}

async fn get_settings_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    request: Request,
) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    match get_settings_locked(&state, &owner.label(), None) {
        Ok(val) => Json(val).into_response(),
        Err(e) => {
            tracing::error!(cause = %e, "Failed to read phone access settings from database.");
            guard_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Phone access settings could not be read from the database.",
            )
        }
    }
}

async fn propose_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    request: Request,
) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    let req: ProposeRequest = match read_json_body(request).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let proposed = PhoneAccessSettings {
        enabled: req.enabled,
        interface_name: req.interface_name,
        bind_address: req.bind_address,
        prefix: req.prefix,
        port: req.port,
    };
    let proposed = match validate_proposed(&state.db, proposed) {
        Ok(p) => p,
        Err((status, msg)) => return guard_error(status, &msg),
    };
    let proposed_sha256 = proposed.canonical_sha256_hex();
    let window_secs = req.window_secs.unwrap_or(DEFAULT_WINDOW_SECS);
    let actor = owner.label();

    let result = {
        let mut slot = lock_guard(&state.offline.phone_settings);
        let guard = match ensure_guard(&mut slot, &state.db) {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(cause = %e, "Failed to read phone access settings from database.");
                return guard_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Phone access settings could not be read from the database.",
                );
            }
        };
        let now = now_unix();
        match guard.propose(proposed, &proposed_sha256, &actor, window_secs, now) {
            Ok(ticket) => Ok((
                ticket,
                guard.committed().clone(),
                guard.effective(now).clone(),
            )),
            Err(err) => Err(err),
        }
    };

    match result {
        Ok((ticket, committed, effective)) => {
            audit_settings(
                &state.db,
                &actor,
                "settings_proposed",
                &format!("change_id={} enabled={}", ticket.change_id, effective.enabled),
            );
            (
                StatusCode::CREATED,
                Json(json!({
                    "phone_access": "not_built",
                    "listener_active": false,
                    "change_id": ticket.change_id,
                    "confirm_token": ticket.confirm_token,
                    "proposed_sha256": proposed_sha256,
                    "deadline_unix": ticket.deadline_unix,
                    "committed": committed,
                    "effective": effective,
                })),
            )
                .into_response()
        }
        Err(RollbackError::ChangeAlreadyPending) => guard_error(
            StatusCode::CONFLICT,
            "A phone access settings change is already pending confirmation.",
        ),
        Err(RollbackError::AutoRolledBack(reason)) => {
            audit_settings(
                &state.db,
                &actor,
                "settings_rolled_back",
                &format!("pending phone access settings rolled back: {reason}"),
            );
            guard_error(
                StatusCode::CONFLICT,
                &format!("Pending change was automatically rolled back: {reason}."),
            )
        }
        Err(err) => guard_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

async fn confirm_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    request: Request,
) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    let req: ConfirmRequest = match read_json_body(request).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if req.change_id.trim().is_empty()
        || req.confirm_token.is_empty()
        || !is_lower_hex_sha256(&req.proposed_sha256)
    {
        return guard_error(
            StatusCode::BAD_REQUEST,
            "change_id, confirm_token, and a 64-character lowercase hex proposed_sha256 are required.",
        );
    }

    let actor = owner.label();

    enum ConfirmOutcome {
        Confirmed(PhoneAccessSettings),
        AirplaneBlocked(privacy::Cause),
        PersistFailed,
        Err(RollbackError, Option<u8>),
    }

    let outcome = {
        let mut slot = lock_guard(&state.offline.phone_settings);
        let guard = match ensure_guard(&mut slot, &state.db) {
            Ok(g) => g,
            Err(e) => {
                tracing::error!(cause = %e, "Failed to read phone access settings from database.");
                return guard_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Phone access settings could not be read from the database.",
                );
            }
        };
        let now = now_unix();
        // Snapshot before confirm so a SQLite failure restores the exact
        // previous in-memory state instead of claiming committed.
        let snapshot = guard.clone();
        match guard.confirm(
            &req.change_id,
            &req.confirm_token,
            &req.proposed_sha256,
            now,
        ) {
            Ok(()) => {
                let committed = guard.committed().clone();
                if committed.enabled {
                    if let Some(cause) = privacy::airplane_cause(&state.db) {
                        *guard = snapshot;
                        guard.rollback_now();
                        ConfirmOutcome::AirplaneBlocked(cause)
                    } else if let Err(e) = persist_committed(&state.db, &committed) {
                        tracing::error!(cause = %e, "Failed to persist committed phone access settings; restoring prior state.");
                        *guard = snapshot;
                        ConfirmOutcome::PersistFailed
                    } else {
                        ConfirmOutcome::Confirmed(committed)
                    }
                } else if let Err(e) = persist_committed(&state.db, &committed) {
                    tracing::error!(cause = %e, "Failed to persist committed phone access settings; restoring prior state.");
                    *guard = snapshot;
                    ConfirmOutcome::PersistFailed
                } else {
                    ConfirmOutcome::Confirmed(committed)
                }
            }
            Err(err) => {
                let attempts_remaining = guard.pending_metadata().map(|m| m.attempts_remaining);
                ConfirmOutcome::Err(err, attempts_remaining)
            }
        }
    };

    match outcome {
        ConfirmOutcome::Confirmed(committed) => {
            audit_settings(
                &state.db,
                &actor,
                "settings_confirmed",
                &format!("change_id={} enabled={}", req.change_id, committed.enabled),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "phone_access": "not_built",
                    "listener_active": false,
                    "confirmed": true,
                    "committed": committed,
                    "effective": committed,
                })),
            )
                .into_response()
        }
        ConfirmOutcome::AirplaneBlocked(cause) => {
            audit_settings(
                &state.db,
                &actor,
                "settings_rolled_back",
                "pending phone access settings rolled back: airplane mode enabled before confirm",
            );
            guard_error(
                StatusCode::FORBIDDEN,
                &privacy::sentence(
                    cause,
                    "phone access cannot be enabled",
                    "enable phone access",
                ),
            )
        }
        ConfirmOutcome::PersistFailed => guard_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Phone access settings could not be saved; previous state was restored.",
        ),
        ConfirmOutcome::Err(RollbackError::AutoRolledBack(reason), _) => {
            audit_settings(
                &state.db,
                &actor,
                "settings_rolled_back",
                &format!("pending phone access settings rolled back: {reason}"),
            );
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": format!("Pending change was automatically rolled back: {reason}."),
                    "reason": reason_str(reason),
                    "phone_access": "not_built",
                    "listener_active": false,
                })),
            )
                .into_response()
        }
        ConfirmOutcome::Err(RollbackError::NoPendingChange, _) => guard_error(
            StatusCode::CONFLICT,
            "No phone access settings change is currently pending.",
        ),
        ConfirmOutcome::Err(
            err @ (RollbackError::WrongChangeId
            | RollbackError::WrongToken
            | RollbackError::WrongHash),
            attempts_remaining,
        ) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": err.to_string(),
                "attempts_remaining": attempts_remaining,
                "phone_access": "not_built",
                "listener_active": false,
            })),
        )
            .into_response(),
        ConfirmOutcome::Err(err, _) => guard_error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

async fn rollback_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    request: Request,
) -> Response {
    if !peer_is_loopback(&request) {
        return not_here();
    }
    match rollback_locked(&state, &owner.label(), None) {
        Ok(val) => Json(val).into_response(),
        Err(e) => {
            tracing::error!(cause = %e, "Failed to read phone access settings from database.");
            guard_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Phone access settings could not be read from the database.",
            )
        }
    }
}
