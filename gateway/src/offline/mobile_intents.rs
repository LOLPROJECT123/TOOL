#![cfg_attr(not(test), allow(dead_code))]
//! Signed, replay-safe verifier for Mobile OS deep-link, widget, shortcut,
//! share-sheet, and notification-action intents (Refs #141).
//!
//! Only closed navigation and draft-preparation actions are permitted; no
//! destructive or credential-submitting actions exist in `MobileIntentAction`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;

/// Maximum lifetime in seconds for notification-action intents (5 minutes).
pub const MAX_NOTIFICATION_TTL_SECS: i64 = 300;
/// Maximum lifetime in seconds for widget, shortcut, and share-sheet intents (1 hour).
pub const MAX_WIDGET_TTL_SECS: i64 = 3600;
/// Maximum character length allowed in `payload_text`.
pub const MAX_PAYLOAD_CHARS: usize = 2000;
/// Maximum character length allowed in `intent_id` and `target_id`.
pub const MAX_INTENT_ID_CHARS: usize = 128;
/// Default maximum number of spent `intent_id` entries retained for replay detection.
pub const MAX_SPENT_INTENTS: usize = 1024;

const HMAC_BLOCK_BYTES: usize = 64;
const MIN_HMAC_MATERIAL_BYTES: usize = 16;
const TAG_HEX_LEN: usize = 64;

/// Originating Mobile OS surface for an incoming intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentSource {
    Widget,
    Shortcut,
    ShareSheet,
    NotificationAction,
}

impl IntentSource {
    fn as_tag(self) -> &'static str {
        match self {
            Self::Widget => "widget",
            Self::Shortcut => "shortcut",
            Self::ShareSheet => "share_sheet",
            Self::NotificationAction => "notification_action",
        }
    }

    fn max_ttl_secs(self) -> i64 {
        match self {
            Self::NotificationAction => MAX_NOTIFICATION_TTL_SECS,
            Self::Widget | Self::Shortcut | Self::ShareSheet => MAX_WIDGET_TTL_SECS,
        }
    }
}

/// Closed allowlist of navigation and draft-only mobile intent actions.
///
/// `OpenApprovalCard` only navigates to the approval view; it never approves
/// or rejects any pending action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MobileIntentAction {
    OpenChat,
    QuickAsk,
    OpenInbox,
    OpenApprovalCard,
    ShareText,
}

impl MobileIntentAction {
    fn as_tag(self) -> &'static str {
        match self {
            Self::OpenChat => "open_chat",
            Self::QuickAsk => "quick_ask",
            Self::OpenInbox => "open_inbox",
            Self::OpenApprovalCard => "open_approval_card",
            Self::ShareText => "share_text",
        }
    }
}

/// Signed envelope carried by a Mobile OS deep-link, widget, shortcut,
/// share-sheet, or notification action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedMobileIntent {
    pub intent_id: String,
    pub source: IntentSource,
    pub action: MobileIntentAction,
    pub target_id: Option<String>,
    pub payload_text: Option<String>,
    pub issued_at: i64,
    pub expires_at: i64,
    pub tag_hex: String,
}

/// Verification failure reasons returned by [`verify_mobile_intent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentError {
    InvalidIntentId,
    InvalidTargetId,
    InvalidPayload,
    SecretInPayload,
    ClockInvalid,
    Expired,
    TtlTooLong,
    InvalidTagFormat,
    InvalidSignature,
    ReplayRejected,
    CapacityExceeded,
}

impl fmt::Display for IntentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIntentId => f.write_str("intent_id is missing, oversized, or invalid"),
            Self::InvalidTargetId => f.write_str("target_id is invalid"),
            Self::InvalidPayload => f.write_str("payload_text is oversized or contains invalid characters"),
            Self::SecretInPayload => f.write_str("payload_text contains sensitive material"),
            Self::ClockInvalid => f.write_str("intent issued_at is in the future"),
            Self::Expired => f.write_str("intent has expired"),
            Self::TtlTooLong => f.write_str("intent TTL exceeds maximum allowed for its source"),
            Self::InvalidTagFormat => f.write_str("tag_hex must be 64 lowercase ASCII hex characters"),
            Self::InvalidSignature => f.write_str("intent authentication tag is invalid"),
            Self::ReplayRejected => f.write_str("intent_id has already been consumed"),
            Self::CapacityExceeded => f.write_str("replay guard capacity exceeded"),
        }
    }
}

impl std::error::Error for IntentError {}

/// Bounded in-memory replay guard tracking consumed `intent_id` values and their
/// expiry timestamps.
#[derive(Debug, Clone)]
pub struct IntentReplayGuard {
    spent: HashMap<String, i64>,
    max_entries: usize,
}

impl Default for IntentReplayGuard {
    fn default() -> Self {
        Self {
            spent: HashMap::new(),
            max_entries: MAX_SPENT_INTENTS,
        }
    }
}

impl IntentReplayGuard {
    /// Creates a replay guard with a custom entry cap for testing.
    #[cfg(test)]
    pub(crate) fn with_limit(max_entries: usize) -> Self {
        Self {
            spent: HashMap::new(),
            max_entries,
        }
    }

    /// Removes all entries whose expiry timestamp is at or before `now_epoch_secs`.
    pub fn prune_expired(&mut self, now_epoch_secs: i64) {
        self.spent.retain(|_, exp| *exp > now_epoch_secs);
    }
}

/// Computes the canonical length-prefixed HMAC-SHA256 tag (RFC 2104 over
/// `sha2::Sha256`) for `intent`, returned as 64 lowercase ASCII hex chars.
pub fn compute_intent_tag_hex(intent: &SignedMobileIntent, hmac_material: &[u8]) -> String {
    let mut canonical: Vec<u8> = Vec::new();
    push_lp_str(&mut canonical, "mobile-intent-v1");
    push_lp_str(&mut canonical, &intent.intent_id);
    push_lp_str(&mut canonical, intent.source.as_tag());
    push_lp_str(&mut canonical, intent.action.as_tag());
    push_lp_opt_str(&mut canonical, intent.target_id.as_deref());
    push_lp_opt_str(&mut canonical, intent.payload_text.as_deref());
    canonical.extend_from_slice(&intent.issued_at.to_be_bytes());
    canonical.extend_from_slice(&intent.expires_at.to_be_bytes());

    let digest = hmac_sha256(hmac_material, &canonical);
    to_lower_hex(&digest)
}

/// Verifies a [`SignedMobileIntent`] and records its `intent_id` in `guard` to
/// prevent replay attacks.
pub fn verify_mobile_intent(
    intent: &SignedMobileIntent,
    hmac_material: &[u8],
    now_epoch_secs: i64,
    guard: &mut IntentReplayGuard,
) -> Result<(), IntentError> {
    if hmac_material.len() < MIN_HMAC_MATERIAL_BYTES {
        return Err(IntentError::InvalidSignature);
    }

    if !is_valid_intent_id(&intent.intent_id) {
        return Err(IntentError::InvalidIntentId);
    }

    if let Some(target_id) = intent.target_id.as_deref() {
        if !is_valid_target_id(target_id) {
            return Err(IntentError::InvalidTargetId);
        }
    }

    if let Some(payload_text) = intent.payload_text.as_deref() {
        if payload_text.chars().count() > MAX_PAYLOAD_CHARS
            || payload_text.chars().any(is_control_or_hidden)
        {
            return Err(IntentError::InvalidPayload);
        }
        if crate::sandbox::redact_persisted(payload_text) != payload_text
            || crate::images::redact_delimited_secrets(payload_text) != payload_text
        {
            return Err(IntentError::SecretInPayload);
        }
    }

    if intent.issued_at > now_epoch_secs {
        return Err(IntentError::ClockInvalid);
    }
    if intent.expires_at <= now_epoch_secs {
        return Err(IntentError::Expired);
    }
    let ttl = intent
        .expires_at
        .checked_sub(intent.issued_at)
        .ok_or(IntentError::TtlTooLong)?;
    if ttl <= 0 || ttl > intent.source.max_ttl_secs() {
        return Err(IntentError::TtlTooLong);
    }

    if !is_lower_hex_tag(&intent.tag_hex) {
        return Err(IntentError::InvalidTagFormat);
    }

    let expected_tag = compute_intent_tag_hex(intent, hmac_material);
    if !ct_eq_bytes(intent.tag_hex.as_bytes(), expected_tag.as_bytes()) {
        return Err(IntentError::InvalidSignature);
    }

    if guard.spent.contains_key(&intent.intent_id) {
        return Err(IntentError::ReplayRejected);
    }

    if guard.spent.len() >= guard.max_entries {
        guard.prune_expired(now_epoch_secs);
        if guard.spent.len() >= guard.max_entries {
            return Err(IntentError::CapacityExceeded);
        }
    }

    guard
        .spent
        .insert(intent.intent_id.clone(), intent.expires_at);
    Ok(())
}

fn push_lp_str(buf: &mut Vec<u8>, value: &str) {
    buf.extend_from_slice(&(value.len() as u64).to_be_bytes());
    buf.extend_from_slice(value.as_bytes());
}

fn push_lp_opt_str(buf: &mut Vec<u8>, value: Option<&str>) {
    match value {
        None => buf.push(0u8),
        Some(text) => {
            buf.push(1u8);
            push_lp_str(buf, text);
        }
    }
}

fn hmac_sha256(hmac_material: &[u8], message: &[u8]) -> [u8; 32] {
    let mut padded_block = [0u8; HMAC_BLOCK_BYTES];
    if hmac_material.len() > HMAC_BLOCK_BYTES {
        let hashed = Sha256::digest(hmac_material);
        padded_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        padded_block[..hmac_material.len()].copy_from_slice(hmac_material);
    }

    let mut ipad = [0u8; HMAC_BLOCK_BYTES];
    let mut opad = [0u8; HMAC_BLOCK_BYTES];
    for idx in 0..HMAC_BLOCK_BYTES {
        ipad[idx] = padded_block[idx] ^ 0x36;
        opad[idx] = padded_block[idx] ^ 0x5c;
    }

    let mut inner_hasher = Sha256::new();
    inner_hasher.update(ipad);
    inner_hasher.update(message);
    let inner_digest = inner_hasher.finalize();

    let mut outer_hasher = Sha256::new();
    outer_hasher.update(opad);
    outer_hasher.update(inner_digest);
    outer_hasher.finalize().into()
}

fn to_lower_hex(bytes: &[u8]) -> String {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    let mut out: Vec<u8> = Vec::new();
    for &byte in bytes {
        out.push(HEX_CHARS[(byte >> 4) as usize]);
        out.push(HEX_CHARS[(byte & 0x0f) as usize]);
    }
    String::from_utf8(out).expect("hex bytes are always valid UTF-8")
}

fn ct_eq_bytes(presented: &[u8], expected: &[u8]) -> bool {
    let mut diff = presented.len() ^ expected.len();
    for (idx, &exp) in expected.iter().enumerate() {
        let got = std::hint::black_box(presented.get(idx).copied().unwrap_or(0));
        diff |= usize::from(got ^ exp);
    }
    std::hint::black_box(diff) == 0
}

fn is_lower_hex_tag(value: &str) -> bool {
    value.len() == TAG_HEX_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_control_or_hidden(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

fn is_valid_intent_id(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= MAX_INTENT_ID_CHARS
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || is_control_or_hidden(ch))
}

fn is_valid_target_id(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= MAX_INTENT_ID_CHARS
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
