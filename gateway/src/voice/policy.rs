#![cfg_attr(not(test), allow(dead_code))]

//! Fail-closed voice provider license & offline policy gate, plus bounded
//! cross-tab dictation draft buffer (refs #46).

use std::fmt;

use super::{VoiceProviderInfo, VoiceRole, VoiceSettings};

/// Maximum number of characters allowed in a single dictation draft.
pub const MAX_DICTATION_CHARS: usize = 8000;

/// Maximum number of segments allowed in a single dictation draft.
pub const MAX_SEGMENTS: usize = 128;

/// Maximum number of characters allowed in a session identifier.
pub const MAX_SESSION_ID_CHARS: usize = 128;

const ALLOWED_LICENSES: &[&str] = &[
    "mit",
    "apache-2.0",
    "bsd-2-clause",
    "bsd-3-clause",
    "isc",
    "os built-in",
    "os-builtin",
    "os builtin",
];

const RESTRICTED_KEYWORDS: &[&str] = &[
    "nc",
    "non-commercial",
    "noncommercial",
    "source-available",
    "research-only",
    "agpl",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseStatus {
    Allowed,
    Restricted,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceGateBlocker {
    VoiceDisabled,
    NotInstalled,
    WrongSelection,
    OfflineRequired,
    LicenseUnknown,
    LicenseRestricted,
    ProprietaryBlocked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceGateVerdict {
    pub allowed: bool,
    pub license_status: LicenseStatus,
    pub blockers: Vec<VoiceGateBlocker>,
}

fn contains_keyword_boundary(haystack: &str, keyword: &str) -> bool {
    let bytes = haystack.as_bytes();
    let klen = keyword.len();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(keyword) {
        let idx = start + rel;
        let end = idx + klen;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn has_unnegated_proprietary(haystack: &str) -> bool {
    let bytes = haystack.as_bytes();
    let keyword = "proprietary";
    let klen = keyword.len();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(keyword) {
        let idx = start + rel;
        let end = idx + klen;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            let prefix = &haystack[..idx];
            if !prefix.ends_with("non-") && !prefix.ends_with("non ") {
                return true;
            }
        }
        start = idx + 1;
    }
    false
}

/// Classify a voice provider license string fail-closed.
///
/// - Non-ASCII, control, or hidden characters yield `LicenseStatus::Unknown`.
/// - Exact lowercase matches against the OSI / OS built-in allowlist yield `Allowed`.
/// - Word-boundary matches against restriction keywords or unnegated `"proprietary"` yield `Restricted`.
/// - Everything else (including empty strings) yields `Unknown`.
pub fn classify_voice_license(raw: &str) -> LicenseStatus {
    if !raw.is_ascii() {
        return LicenseStatus::Unknown;
    }
    if raw
        .chars()
        .any(|c| c.is_control() || crate::pr_feedback::classify::is_hidden(c))
    {
        return LicenseStatus::Unknown;
    }
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return LicenseStatus::Unknown;
    }
    if ALLOWED_LICENSES.contains(&lower.as_str()) {
        return LicenseStatus::Allowed;
    }
    if has_unnegated_proprietary(&lower)
        || RESTRICTED_KEYWORDS
            .iter()
            .any(|kw| contains_keyword_boundary(&lower, kw))
    {
        return LicenseStatus::Restricted;
    }
    LicenseStatus::Unknown
}

/// Evaluate whether a voice provider may run under the current settings and locks.
pub fn evaluate_voice_provider_gate(
    info: &VoiceProviderInfo,
    settings: &VoiceSettings,
    local_only_lock: bool,
    allow_non_commercial: bool,
) -> VoiceGateVerdict {
    let mut blockers = Vec::new();

    if !settings.enabled {
        blockers.push(VoiceGateBlocker::VoiceDisabled);
    }
    if !info.installed {
        blockers.push(VoiceGateBlocker::NotInstalled);
    }
    let selected_id = match info.role {
        VoiceRole::Stt => settings.stt_provider_id.as_str(),
        VoiceRole::Tts => settings.tts_provider_id.as_str(),
    };
    if info.id.trim().is_empty() || info.id != selected_id {
        blockers.push(VoiceGateBlocker::WrongSelection);
    }
    if (local_only_lock || settings.offline_only) && !info.offline_capable {
        blockers.push(VoiceGateBlocker::OfflineRequired);
    }

    let license_status = classify_voice_license(&info.license);
    match license_status {
        LicenseStatus::Allowed => {}
        LicenseStatus::Unknown => blockers.push(VoiceGateBlocker::LicenseUnknown),
        LicenseStatus::Restricted => {
            if has_unnegated_proprietary(&info.license.to_ascii_lowercase()) {
                blockers.push(VoiceGateBlocker::ProprietaryBlocked);
            } else if !allow_non_commercial {
                blockers.push(VoiceGateBlocker::LicenseRestricted);
            }
        }
    }

    let allowed = blockers.is_empty();
    VoiceGateVerdict {
        allowed,
        license_status,
        blockers,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftError {
    TemporaryChatRefused,
    EmptySessionId,
    TooManySegments,
    DraftTooLong,
}

impl fmt::Display for DraftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DraftError::TemporaryChatRefused => {
                write!(f, "dictation draft refused for temporary chat")
            }
            DraftError::EmptySessionId => write!(f, "session id must not be empty or contain hidden/control chars"),
            DraftError::TooManySegments => write!(f, "dictation draft exceeded maximum segment count ({MAX_SEGMENTS})"),
            DraftError::DraftTooLong => write!(f, "dictation draft exceeded maximum length ({MAX_DICTATION_CHARS} chars)"),
        }
    }
}

impl std::error::Error for DraftError {}

/// Bounded cross-tab dictation draft buffer.
#[derive(Debug, Clone)]
pub struct DictationDraft {
    session_id: String,
    segments: Vec<String>,
    total_chars: usize,
}

impl DictationDraft {
    pub fn new(session_id: &str, is_temporary: bool) -> Result<Self, DraftError> {
        if session_id
            .chars()
            .any(|c| c.is_control() || crate::pr_feedback::classify::is_hidden(c))
        {
            return Err(DraftError::EmptySessionId);
        }
        let trimmed = session_id.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_SESSION_ID_CHARS {
            return Err(DraftError::EmptySessionId);
        }
        let normalized = crate::pr_feedback::classify::normalize_for_match(trimmed);
        if is_temporary || normalized == crate::temp_chat::LABEL {
            return Err(DraftError::TemporaryChatRefused);
        }
        Ok(Self {
            session_id: trimmed.to_string(),
            segments: Vec::new(),
            total_chars: 0,
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn append_segment(&mut self, text: &str) -> Result<usize, DraftError> {
        let sep = if self.segments.is_empty() { 0 } else { 1 };
        let remaining = MAX_DICTATION_CHARS.saturating_sub(self.total_chars.saturating_add(sep));
        let mut cleaned = String::new();
        let mut cleaned_chars = 0usize;
        let mut pending_space = false;

        for c in text.chars() {
            if crate::pr_feedback::classify::is_hidden(c) {
                continue;
            }
            if c.is_whitespace() {
                if !cleaned.is_empty() {
                    pending_space = true;
                }
                continue;
            }
            if c.is_control() {
                continue;
            }
            let add = if pending_space { 2 } else { 1 };
            if cleaned_chars.saturating_add(add) > remaining {
                return Err(DraftError::DraftTooLong);
            }
            if pending_space {
                cleaned.push(' ');
                cleaned_chars += 1;
                pending_space = false;
            }
            cleaned.push(c);
            cleaned_chars += 1;
        }

        if cleaned.is_empty() {
            return Ok(self.char_count());
        }
        if self.segments.len() >= MAX_SEGMENTS {
            return Err(DraftError::TooManySegments);
        }
        let next_total = self.total_chars.saturating_add(sep).saturating_add(cleaned_chars);
        if next_total > MAX_DICTATION_CHARS {
            return Err(DraftError::DraftTooLong);
        }
        self.segments.push(cleaned);
        self.total_chars = next_total;
        Ok(self.total_chars)
    }

    pub fn redacted_export(&self) -> String {
        let joined = self.segments.join(" ");
        crate::images::redact_delimited_secrets(&joined)
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn char_count(&self) -> usize {
        self.total_chars
    }

    pub fn clear(&mut self) {
        self.segments.clear();
        self.total_chars = 0;
    }
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
