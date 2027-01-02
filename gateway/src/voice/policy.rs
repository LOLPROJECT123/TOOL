#![cfg_attr(not(test), allow(dead_code))]

//! Fail-closed voice provider license & offline policy gate (refs #46). It is a
//! report only: nothing here stops an engine from running.

use super::{VoiceProviderInfo, VoiceRole, VoiceSettings};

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

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
