//! Standalone state machine implementing the *"confirm, or it goes back by
//! itself"* rule for remote/phone settings that could cut off a device
//! (TOOL issue #45, comment #11).
//!
//! When a proposed setting change is staged, it becomes effective immediately
//! for the duration of a short confirmation window (`15..=300` seconds). If the
//! caller does not confirm it with the one-time ticket (`change_id`,
//! `confirm_token`, and `proposed_sha256`) before the window expires—or if the
//! clock moves backwards, fails validation, or hits `MAX_CONFIRM_ATTEMPTS`
//! wrong guesses—the pending change is discarded and the previously committed
//! value remains in force.
//!
//! Only the SHA-256 digest of `confirm_token` is retained in memory inside
//! `ConfirmOrRollback`; the raw token is returned once in `ConfirmTicket` and
//! redacted from `Debug` output.
//!
//! Scope note: this is a standalone state machine. Wiring it into live
//! phone-access settings routes is separate future work once phone access
//! ships.

use sha2::{Digest, Sha256};
use std::fmt;

/// Minimum allowed confirmation window in seconds.
pub const MIN_CONFIRM_WINDOW_SECS: i64 = 15;
/// Maximum allowed confirmation window in seconds.
pub const MAX_CONFIRM_WINDOW_SECS: i64 = 300;
/// Maximum failed confirmation attempts before auto-rollback.
pub const MAX_CONFIRM_ATTEMPTS: u8 = 3;

/// Why a pending change was reverted instead of committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackReason {
    /// `now_unix >= deadline_unix` before a valid confirmation arrived.
    WindowExpired,
    /// `now_unix <= 0` or `now_unix < last_unix` while a change was pending.
    ClockRollback,
    /// `MAX_CONFIRM_ATTEMPTS` invalid confirmation attempts were recorded.
    TooManyFailedAttempts,
    /// Caller explicitly rolled back via `rollback_now()`.
    ManualRollback,
}

impl fmt::Display for RollbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowExpired => f.write_str("confirmation window expired"),
            Self::ClockRollback => f.write_str("clock moved backwards"),
            Self::TooManyFailedAttempts => f.write_str("too many failed confirmation attempts"),
            Self::ManualRollback => f.write_str("rolled back manually"),
        }
    }
}

/// Errors returned by `propose` and `confirm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackError {
    ChangeAlreadyPending,
    NoPendingChange,
    InvalidWindow,
    InvalidTimestamp,
    InvalidHash,
    InvalidActor,
    WrongChangeId,
    WrongToken,
    WrongHash,
    AutoRolledBack(RollbackReason),
    RngFailed,
}

impl fmt::Display for RollbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChangeAlreadyPending => f.write_str("a change is already pending confirmation"),
            Self::NoPendingChange => f.write_str("no change is currently pending"),
            Self::InvalidWindow => write!(
                f,
                "confirmation window must be between {MIN_CONFIRM_WINDOW_SECS} and {MAX_CONFIRM_WINDOW_SECS} seconds"
            ),
            Self::InvalidTimestamp => f.write_str("timestamp must be positive and non-decreasing"),
            Self::InvalidHash => f.write_str("proposed_sha256 must be 64 lowercase ASCII hex characters"),
            Self::InvalidActor => f.write_str("proposed_by must be 1..=128 ASCII [A-Za-z0-9_.:-] characters"),
            Self::WrongChangeId => f.write_str("confirmation change_id does not match pending change"),
            Self::WrongToken => f.write_str("confirmation token is invalid"),
            Self::WrongHash => f.write_str("confirmation proposed_sha256 does not match pending change"),
            Self::AutoRolledBack(reason) => write!(f, "pending change was automatically rolled back: {reason}"),
            Self::RngFailed => f.write_str("failed to generate random confirmation ticket"),
        }
    }
}

impl std::error::Error for RollbackError {}

/// One-time ticket returned by `propose`.
///
/// The raw `confirm_token` is never stored inside `ConfirmOrRollback` and is
/// always redacted in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct ConfirmTicket {
    pub change_id: String,
    pub confirm_token: String,
    pub deadline_unix: i64,
}

impl fmt::Debug for ConfirmTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmTicket")
            .field("change_id", &self.change_id)
            .field("confirm_token", &"[REDACTED]")
            .field("deadline_unix", &self.deadline_unix)
            .finish()
    }
}

#[derive(Clone)]
struct PendingChange<T> {
    change_id: String,
    proposed: T,
    proposed_sha256: String,
    proposed_by: String,
    started_at_unix: i64,
    deadline_unix: i64,
    confirm_token_sha256: [u8; 32],
    failed_attempts: u8,
}

/// Non-secret metadata describing the currently pending change.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PendingMetadata {
    pub change_id: String,
    pub proposed_sha256: String,
    pub proposed_by: String,
    pub started_at_unix: i64,
    pub deadline_unix: i64,
    pub attempts_remaining: u8,
}

impl<T: fmt::Debug> fmt::Debug for PendingChange<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingChange")
            .field("change_id", &self.change_id)
            .field("proposed_by", &self.proposed_by)
            .field("started_at_unix", &self.started_at_unix)
            .field("deadline_unix", &self.deadline_unix)
            .field("failed_attempts", &self.failed_attempts)
            .finish_non_exhaustive()
    }
}

/// Manages a committed setting and at most one pending change awaiting
/// confirmation before automatic rollback.
#[derive(Clone)]
pub struct ConfirmOrRollback<T: Clone> {
    committed: T,
    pending: Option<PendingChange<T>>,
    last_unix: i64,
    last_rollback_reason: Option<RollbackReason>,
}

impl<T: Clone + fmt::Debug> fmt::Debug for ConfirmOrRollback<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmOrRollback")
            .field("committed", &self.committed)
            .field("pending", &self.pending)
            .field("last_unix", &self.last_unix)
            .field("last_rollback_reason", &self.last_rollback_reason)
            .finish()
    }
}

impl<T: Clone> ConfirmOrRollback<T> {
    /// Creates a new state machine with `committed` as the baseline value.
    pub fn new(committed: T) -> Self {
        Self {
            committed,
            pending: None,
            last_unix: 0,
            last_rollback_reason: None,
        }
    }

    /// Returns the last committed value (unaffected by unconfirmed proposals).
    pub fn committed(&self) -> &T {
        &self.committed
    }

    /// Returns the reason for the most recent rollback, if any.
    pub fn last_rollback_reason(&self) -> Option<RollbackReason> {
        self.last_rollback_reason
    }

    /// Returns `true` if a proposal is currently stored as pending.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns non-secret metadata for the currently pending change, if any.
    pub fn pending_metadata(&self) -> Option<PendingMetadata> {
        self.pending.as_ref().map(|p| PendingMetadata {
            change_id: p.change_id.clone(),
            proposed_sha256: p.proposed_sha256.clone(),
            proposed_by: p.proposed_by.clone(),
            started_at_unix: p.started_at_unix,
            deadline_unix: p.deadline_unix,
            attempts_remaining: MAX_CONFIRM_ATTEMPTS.saturating_sub(p.failed_attempts),
        })
    }

    /// Advances internal clock state and auto-reverts any expired or
    /// clock-rolled-back pending change.
    pub fn tick(&mut self, now_unix: i64) -> Option<RollbackReason> {
        if let Some(pending) = self.pending.as_ref() {
            if now_unix <= 0 || now_unix < self.last_unix {
                self.pending = None;
                self.last_rollback_reason = Some(RollbackReason::ClockRollback);
                return Some(RollbackReason::ClockRollback);
            }
            if now_unix >= pending.deadline_unix {
                self.pending = None;
                self.last_rollback_reason = Some(RollbackReason::WindowExpired);
                self.last_unix = now_unix;
                return Some(RollbackReason::WindowExpired);
            }
        }
        if now_unix > 0 && now_unix >= self.last_unix {
            self.last_unix = now_unix;
        }
        None
    }

    /// Advances the clock and returns the currently effective value (the
    /// pending value if still within its confirmation window, otherwise the
    /// committed value).
    pub fn effective(&mut self, now_unix: i64) -> &T {
        self.tick(now_unix);
        self.pending
            .as_ref()
            .map(|p| &p.proposed)
            .unwrap_or(&self.committed)
    }

    /// Stages a proposed value for confirmation within `window_secs`.
    pub fn propose(
        &mut self,
        proposed: T,
        proposed_sha256: &str,
        proposed_by: &str,
        window_secs: i64,
        now_unix: i64,
    ) -> Result<ConfirmTicket, RollbackError> {
        // Reject overflow-prone timestamps before mutating any state.
        if now_unix > i64::MAX - MAX_CONFIRM_WINDOW_SECS {
            return Err(RollbackError::InvalidTimestamp);
        }

        // Only advance the clock here when a pending change exists, so a
        // rejected proposal when idle never mutates `last_unix`.
        if self.pending.is_some() {
            if let Some(RollbackReason::ClockRollback) = self.tick(now_unix) {
                return Err(RollbackError::AutoRolledBack(RollbackReason::ClockRollback));
            }
        }

        if self.pending.is_some() {
            return Err(RollbackError::ChangeAlreadyPending);
        }
        if !(MIN_CONFIRM_WINDOW_SECS..=MAX_CONFIRM_WINDOW_SECS).contains(&window_secs) {
            return Err(RollbackError::InvalidWindow);
        }
        if now_unix <= 0 || now_unix < self.last_unix {
            return Err(RollbackError::InvalidTimestamp);
        }
        if !is_lower_hex_sha256(proposed_sha256) {
            return Err(RollbackError::InvalidHash);
        }
        if !is_valid_actor(proposed_by) {
            return Err(RollbackError::InvalidActor);
        }

        let deadline_unix = now_unix
            .checked_add(window_secs)
            .ok_or(RollbackError::InvalidTimestamp)?;
        let confirm_token = generate_confirm_token()?;
        let change_id = generate_change_id()?;
        let confirm_token_sha256 = sha256_bytes(confirm_token.as_bytes());

        self.pending = Some(PendingChange {
            change_id: change_id.clone(),
            proposed,
            proposed_sha256: proposed_sha256.to_owned(),
            proposed_by: proposed_by.to_owned(),
            started_at_unix: now_unix,
            deadline_unix,
            confirm_token_sha256,
            failed_attempts: 0,
        });
        self.last_unix = now_unix;

        Ok(ConfirmTicket {
            change_id,
            confirm_token,
            deadline_unix,
        })
    }

    /// Confirms the pending change using the one-time ticket and hash.
    pub fn confirm(
        &mut self,
        change_id: &str,
        confirm_token: &str,
        proposed_sha256: &str,
        now_unix: i64,
    ) -> Result<(), RollbackError> {
        if self.pending.is_none() {
            if now_unix > 0 && now_unix >= self.last_unix {
                self.last_unix = now_unix;
            }
            return Err(RollbackError::NoPendingChange);
        }

        if let Some(reason) = self.tick(now_unix) {
            return Err(RollbackError::AutoRolledBack(reason));
        }

        let presented_token_hash = sha256_bytes(confirm_token.as_bytes());

        let mismatch = {
            let pending = self.pending.as_ref().expect("checked above");
            if !ct_eq_bytes(change_id.as_bytes(), pending.change_id.as_bytes()) {
                Some(RollbackError::WrongChangeId)
            } else if !ct_eq_bytes(&presented_token_hash, &pending.confirm_token_sha256) {
                Some(RollbackError::WrongToken)
            } else if !ct_eq_bytes(
                proposed_sha256.as_bytes(),
                pending.proposed_sha256.as_bytes(),
            ) {
                Some(RollbackError::WrongHash)
            } else {
                None
            }
        };

        if let Some(err) = mismatch {
            let pending = self.pending.as_mut().expect("checked above");
            pending.failed_attempts = pending.failed_attempts.saturating_add(1);
            if pending.failed_attempts >= MAX_CONFIRM_ATTEMPTS {
                self.pending = None;
                self.last_rollback_reason = Some(RollbackReason::TooManyFailedAttempts);
                return Err(RollbackError::AutoRolledBack(
                    RollbackReason::TooManyFailedAttempts,
                ));
            }
            return Err(err);
        }

        let pending = self.pending.take().expect("checked above");
        self.committed = pending.proposed;
        self.last_rollback_reason = None;
        Ok(())
    }

    /// Manually rolls back any pending change immediately.
    ///
    /// Returns `true` if a pending change was discarded, `false` otherwise.
    pub fn rollback_now(&mut self) -> bool {
        if self.pending.take().is_some() {
            self.last_rollback_reason = Some(RollbackReason::ManualRollback);
            true
        } else {
            false
        }
    }
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    Sha256::digest(input).into()
}

fn ct_eq_bytes(presented: &[u8], expected: &[u8]) -> bool {
    let mut diff = presented.len() ^ expected.len();
    for (i, &exp) in expected.iter().enumerate() {
        let got = std::hint::black_box(presented.get(i).copied().unwrap_or(0));
        diff |= usize::from(got ^ exp);
    }
    std::hint::black_box(diff) == 0
}

fn is_lower_hex_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_actor(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// 32-byte (64 lowercase hex chars, 244 random bits from two UUIDv4 OS CSPRNG
/// values, matching `crate::principal::random_hex`).
fn generate_confirm_token() -> Result<String, RollbackError> {
    std::panic::catch_unwind(|| {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    })
    .map_err(|_| RollbackError::RngFailed)
}

fn generate_change_id() -> Result<String, RollbackError> {
    std::panic::catch_unwind(|| uuid::Uuid::new_v4().to_string())
        .map_err(|_| RollbackError::RngFailed)
}
