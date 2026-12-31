#![cfg_attr(not(test), allow(dead_code))]

//! Bounded offline approval/question decision queue and structured
//! multi-option question card validator (Issue #54, Addendum 8).

use crate::inbox::InboxCardKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;

pub const MAX_QUEUED_DECISIONS: usize = 128;
pub const MAX_ANSWER_CHARS: usize = 1024;
pub const MAX_ID_CHARS: usize = 128;
pub const MAX_PROMPT_CHARS: usize = 2000;
pub const MAX_DESCRIPTION_CHARS: usize = 500;
pub const MAX_OPTIONS: usize = 12;
pub const MIN_OPTIONS: usize = 2;
pub const MAX_LABEL_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueError {
    SecretsNeverQueued,
    SecretDetectedInAnswer,
    InvalidField(&'static str),
    ExpiredCard(String),
    AlreadyQueued(String),
    CapacityExceeded,
    DigestMismatch(String),
}

impl fmt::Display for QueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueueError::SecretsNeverQueued => write!(f, "secret request cards can never be queued offline"),
            QueueError::SecretDetectedInAnswer => write!(f, "potential secret detected in answer"),
            QueueError::InvalidField(field) => write!(f, "invalid field: {field}"),
            QueueError::ExpiredCard(id) => write!(f, "card has expired: {id}"),
            QueueError::AlreadyQueued(id) => write!(f, "decision already queued for card: {id}"),
            QueueError::CapacityExceeded => write!(f, "offline decision queue capacity exceeded"),
            QueueError::DigestMismatch(id) => write!(f, "entry digest mismatch for card: {id}"),
        }
    }
}

impl std::error::Error for QueueError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueuedDecisionRequest {
    pub card_id: String,
    pub kind: InboxCardKind,
    pub payload_hash: String,
    pub expires_at: String,
    pub choice: String,
    pub note: Option<String>,
    pub queued_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueuedDecision {
    pub card_id: String,
    pub kind: InboxCardKind,
    pub payload_hash: String,
    pub expires_at: String,
    pub choice: String,
    pub note: Option<String>,
    pub queued_at: String,
    pub entry_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DrainResult {
    pub valid: Vec<QueuedDecision>,
    pub expired_card_ids: Vec<String>,
    pub tampered_card_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OfflineDecisionQueue {
    entries: Vec<QueuedDecision>,
    max_entries: usize,
}

impl Default for OfflineDecisionQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl OfflineDecisionQueue {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            max_entries: MAX_QUEUED_DECISIONS,
        }
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_entries,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn enqueue(
        &mut self,
        req: QueuedDecisionRequest,
        now_rfc3339: &str,
    ) -> Result<QueuedDecision, QueueError> {
        if req.kind == InboxCardKind::SecretRequest {
            return Err(QueueError::SecretsNeverQueued);
        }

        let card_id = req.card_id.trim();
        if !is_valid_card_id(card_id) {
            return Err(QueueError::InvalidField("card_id"));
        }
        if contains_secret(card_id) {
            return Err(QueueError::SecretDetectedInAnswer);
        }

        let payload_hash = req.payload_hash.trim();
        if !is_lowercase_sha256_hex(payload_hash) {
            return Err(QueueError::InvalidField("payload_hash"));
        }

        let now = parse_rfc3339(now_rfc3339).ok_or(QueueError::InvalidField("now_rfc3339"))?;
        let expires_at_str = req.expires_at.trim();
        let expires_at =
            parse_rfc3339(expires_at_str).ok_or(QueueError::InvalidField("expires_at"))?;
        let queued_at_str = req.queued_at.trim();
        let queued_at =
            parse_rfc3339(queued_at_str).ok_or(QueueError::InvalidField("queued_at"))?;

        if queued_at > now {
            return Err(QueueError::InvalidField("queued_at"));
        }

        if expires_at <= now {
            return Err(QueueError::ExpiredCard(card_id.to_string()));
        }

        let choice = req.choice.trim();
        if !is_valid_choice(req.kind, choice) {
            return Err(QueueError::InvalidField("choice"));
        }

        let note = match req.note {
            Some(n) => {
                if n.chars().count() > MAX_ANSWER_CHARS || has_forbidden_chars(&n) {
                    return Err(QueueError::InvalidField("note"));
                }
                if contains_secret(&n) {
                    return Err(QueueError::SecretDetectedInAnswer);
                }
                Some(n)
            }
            None => None,
        };

        if self.entries.iter().any(|e| e.card_id == card_id) {
            return Err(QueueError::AlreadyQueued(card_id.to_string()));
        }

        if self.entries.len() >= self.max_entries {
            return Err(QueueError::CapacityExceeded);
        }

        let mut entry = QueuedDecision {
            card_id: card_id.to_string(),
            kind: req.kind,
            payload_hash: payload_hash.to_string(),
            expires_at: expires_at_str.to_string(),
            choice: choice.to_string(),
            note,
            queued_at: queued_at_str.to_string(),
            entry_digest: String::new(),
        };
        entry.entry_digest = compute_entry_digest(&entry);
        self.entries.push(entry.clone());
        Ok(entry)
    }

    pub fn drain_valid(&mut self, now_rfc3339: &str) -> Result<DrainResult, QueueError> {
        let now = parse_rfc3339(now_rfc3339).ok_or(QueueError::InvalidField("now_rfc3339"))?;
        let drained = std::mem::take(&mut self.entries);

        let mut valid = Vec::new();
        let mut expired_card_ids = Vec::new();
        let mut tampered_card_ids = Vec::new();

        for entry in drained {
            if verify_entry_digest(&entry).is_err() || !is_entry_policy_valid(&entry) {
                tampered_card_ids.push(entry.card_id);
                continue;
            }
            match parse_rfc3339(&entry.expires_at) {
                Some(exp) if exp > now => valid.push(entry),
                _ => expired_card_ids.push(entry.card_id),
            }
        }

        Ok(DrainResult {
            valid,
            expired_card_ids,
            tampered_card_ids,
        })
    }

    #[cfg(test)]
    pub(crate) fn entries_mut(&mut self) -> &mut [QueuedDecision] {
        &mut self.entries
    }
}

pub fn compute_entry_digest(entry: &QueuedDecision) -> String {
    let mut h = Sha256::new();
    h.update(b"offline_decision_v1\0");
    update_len_prefixed(&mut h, entry.card_id.as_bytes());
    let kind_str = match entry.kind {
        InboxCardKind::Approval => "approval",
        InboxCardKind::Question => "question",
        InboxCardKind::SecretRequest => "secret_request",
    };
    update_len_prefixed(&mut h, kind_str.as_bytes());
    update_len_prefixed(&mut h, entry.payload_hash.as_bytes());
    update_len_prefixed(&mut h, entry.expires_at.as_bytes());
    update_len_prefixed(&mut h, entry.choice.as_bytes());
    match entry.note.as_deref() {
        Some(n) => {
            h.update([1u8]);
            update_len_prefixed(&mut h, n.as_bytes());
        }
        None => {
            h.update([0u8]);
        }
    }
    update_len_prefixed(&mut h, entry.queued_at.as_bytes());
    let digest = h.finalize();
    let mut hex = String::new();
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn verify_entry_digest(entry: &QueuedDecision) -> Result<(), QueueError> {
    let expected = compute_entry_digest(entry);
    if constant_time_eq(expected.as_bytes(), entry.entry_digest.as_bytes()) {
        Ok(())
    } else {
        Err(QueueError::DigestMismatch(entry.card_id.clone()))
    }
}

fn is_valid_card_id(card_id: &str) -> bool {
    !card_id.is_empty() && card_id.chars().count() <= MAX_ID_CHARS && !has_forbidden_chars(card_id)
}

fn is_valid_choice(kind: InboxCardKind, choice: &str) -> bool {
    match kind {
        InboxCardKind::Approval => matches!(choice, "approved" | "denied"),
        InboxCardKind::Question => choice == "answered",
        InboxCardKind::SecretRequest => false,
    }
}

fn is_entry_policy_valid(entry: &QueuedDecision) -> bool {
    if entry.kind == InboxCardKind::SecretRequest {
        return false;
    }
    if !is_valid_card_id(&entry.card_id)
        || entry.card_id.trim() != entry.card_id
        || contains_secret(&entry.card_id)
    {
        return false;
    }
    if !is_lowercase_sha256_hex(&entry.payload_hash) {
        return false;
    }
    if !is_valid_choice(entry.kind, &entry.choice) {
        return false;
    }
    if let Some(n) = entry.note.as_deref() {
        if n.chars().count() > MAX_ANSWER_CHARS || has_forbidden_chars(n) || contains_secret(n) {
            return false;
        }
    }
    true
}

fn contains_secret(s: &str) -> bool {
    crate::sandbox::redact_persisted(s) != s || crate::images::redact_delimited_secrets(s) != s
}

fn update_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn is_lowercase_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn has_forbidden_chars(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || crate::pr_feedback::classify::is_hidden(c)
            || matches!(c, '\u{180E}' | '\u{2028}' | '\u{2029}')
    })
}

// --- Addendum 8: Structured multi-option question card validator ---

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StructuredQuestion {
    pub prompt: String,
    pub options: Vec<QuestionOption>,
    pub allow_freeform: bool,
    pub multi_select: bool,
    pub max_selections: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ValidatedAnswer {
    pub selected_ids: Vec<String>,
    pub freeform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionError {
    InvalidQuestion(&'static str),
    UnknownOption(String),
    DuplicateSelection(String),
    SelectionCountInvalid,
    FreeformNotAllowed,
    FreeformTooLong,
    InvalidCharacters,
    SecretDetectedInAnswer,
}

impl fmt::Display for QuestionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuestionError::InvalidQuestion(msg) => write!(f, "invalid question: {msg}"),
            QuestionError::UnknownOption(id) => write!(f, "unknown option id: {id}"),
            QuestionError::DuplicateSelection(id) => write!(f, "duplicate option selection: {id}"),
            QuestionError::SelectionCountInvalid => write!(f, "selection count is invalid"),
            QuestionError::FreeformNotAllowed => write!(f, "freeform answer is not allowed"),
            QuestionError::FreeformTooLong => write!(f, "freeform answer exceeds maximum length"),
            QuestionError::InvalidCharacters => write!(f, "invalid control or hidden characters"),
            QuestionError::SecretDetectedInAnswer => write!(f, "potential secret detected in answer"),
        }
    }
}

impl std::error::Error for QuestionError {}

pub fn validate_question(q: &StructuredQuestion) -> Result<(), QuestionError> {
    let prompt = q.prompt.trim();
    if prompt.is_empty()
        || prompt.chars().count() > MAX_PROMPT_CHARS
        || has_forbidden_chars(prompt)
    {
        return Err(QuestionError::InvalidQuestion("prompt"));
    }
    if contains_secret(prompt) {
        return Err(QuestionError::SecretDetectedInAnswer);
    }

    if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&q.options.len()) {
        return Err(QuestionError::InvalidQuestion("options"));
    }

    let mut seen_ids: HashSet<&str> = HashSet::new();
    for opt in &q.options {
        let id = opt.id.trim();
        if id.is_empty() || id.chars().count() > MAX_ID_CHARS || has_forbidden_chars(id) {
            return Err(QuestionError::InvalidQuestion("option.id"));
        }
        if contains_secret(id) {
            return Err(QuestionError::SecretDetectedInAnswer);
        }
        if !seen_ids.insert(id) {
            return Err(QuestionError::InvalidQuestion("duplicate option.id"));
        }

        let label = opt.label.trim();
        if label.is_empty()
            || label.chars().count() > MAX_LABEL_CHARS
            || has_forbidden_chars(label)
        {
            return Err(QuestionError::InvalidQuestion("option.label"));
        }
        if contains_secret(label) {
            return Err(QuestionError::SecretDetectedInAnswer);
        }

        if let Some(desc) = opt.description.as_deref() {
            if desc.chars().count() > MAX_DESCRIPTION_CHARS || has_forbidden_chars(desc) {
                return Err(QuestionError::InvalidQuestion("description"));
            }
            if contains_secret(desc) {
                return Err(QuestionError::SecretDetectedInAnswer);
            }
        }
    }

    if q.multi_select {
        if q.max_selections < 1 || q.max_selections > q.options.len() {
            return Err(QuestionError::InvalidQuestion("max_selections"));
        }
    } else if q.max_selections != 1 {
        return Err(QuestionError::InvalidQuestion("max_selections"));
    }

    Ok(())
}

pub fn validate_structured_answer(
    q: &StructuredQuestion,
    selected_ids: &[String],
    freeform: Option<&str>,
) -> Result<ValidatedAnswer, QuestionError> {
    validate_question(q)?;

    let normalized_freeform = match freeform {
        Some(raw) => {
            if has_forbidden_chars(raw) {
                return Err(QuestionError::InvalidCharacters);
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                if !q.allow_freeform {
                    return Err(QuestionError::FreeformNotAllowed);
                }
                if trimmed.chars().count() > MAX_ANSWER_CHARS {
                    return Err(QuestionError::FreeformTooLong);
                }
                if contains_secret(trimmed) {
                    return Err(QuestionError::SecretDetectedInAnswer);
                }
                Some(trimmed.to_string())
            }
        }
        None => None,
    };

    let allowed: HashSet<&str> = q.options.iter().map(|o| o.id.trim()).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut validated_ids: Vec<String> = Vec::new();

    for raw_id in selected_ids {
        if has_forbidden_chars(raw_id) {
            return Err(QuestionError::InvalidCharacters);
        }
        if raw_id.chars().count() > MAX_ID_CHARS {
            return Err(QuestionError::InvalidQuestion("option.id"));
        }
        let id = raw_id.trim();
        if contains_secret(id) {
            return Err(QuestionError::SecretDetectedInAnswer);
        }
        if id.is_empty() || !allowed.contains(id) {
            return Err(QuestionError::UnknownOption(id.to_string()));
        }
        if !seen.insert(id) {
            return Err(QuestionError::DuplicateSelection(id.to_string()));
        }
        validated_ids.push(id.to_string());
    }

    let has_freeform = normalized_freeform.is_some();
    let count = validated_ids.len();
    let count_ok = if q.multi_select {
        (1..=q.max_selections).contains(&count) || (count == 0 && has_freeform)
    } else {
        count == 1 || (count == 0 && has_freeform)
    };
    if !count_ok {
        return Err(QuestionError::SelectionCountInvalid);
    }

    Ok(ValidatedAnswer {
        selected_ids: validated_ids,
        freeform: normalized_freeform,
    })
}

#[cfg(test)]
#[path = "offline_queue_tests.rs"]
mod tests;
