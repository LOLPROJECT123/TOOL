#![cfg_attr(not(test), allow(dead_code))]
//! Fail-closed parity policy matrix for `sandbox-runtime` (srt) and native OS
//! sandbox backends (Refs #56).
//!
//! Enforces that no command runs without OS-level confinement, that
//! `SrtBridge` never operates standalone without an OS-confined host, that
//! unconfined override flags are always refused, and that paths exposed to
//! the srt bridge reject traversal, reserved Windows device names, alternate
//! data streams, control/hidden characters, and git metadata names.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxBackend {
    WindowsAppContainer,
    LinuxBubblewrap,
    MacosSeatbelt,
    SrtBridge,
    Unconfined,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParityBlocker {
    NoOsConfinement,
    UnconfinedOverrideRefused,
    SrtMissingOsHost,
    NetworkNotIsolated,
    FilesystemNotConfined,
    EnvNotScrubbed,
    HooksNotBlocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityCheck {
    pub backend: SandboxBackend,
    pub underlying_os_confined: bool,
    pub network_isolated: bool,
    pub filesystem_confined: bool,
    pub env_scrubbed: bool,
    pub hooks_blocked: bool,
    pub allow_unconfined_override: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityVerdict {
    pub parity_ok: bool,
    pub blockers: Vec<ParityBlocker>,
}

pub const MAX_PATH_BYTES: usize = 4096;

/// Evaluates whether a sandbox configuration satisfies fail-closed parity
/// requirements. Unconfined override requests are always refused.
pub fn evaluate_parity(check: &ParityCheck) -> ParityVerdict {
    let mut blockers = Vec::new();
    if check.allow_unconfined_override {
        blockers.push(ParityBlocker::UnconfinedOverrideRefused);
    }
    if check.backend == SandboxBackend::Unconfined
        || (check.backend != SandboxBackend::SrtBridge && !check.underlying_os_confined)
    {
        blockers.push(ParityBlocker::NoOsConfinement);
    }
    if check.backend == SandboxBackend::SrtBridge && !check.underlying_os_confined {
        blockers.push(ParityBlocker::SrtMissingOsHost);
    }
    if !check.network_isolated {
        blockers.push(ParityBlocker::NetworkNotIsolated);
    }
    if !check.filesystem_confined {
        blockers.push(ParityBlocker::FilesystemNotConfined);
    }
    if !check.env_scrubbed {
        blockers.push(ParityBlocker::EnvNotScrubbed);
    }
    if !check.hooks_blocked {
        blockers.push(ParityBlocker::HooksNotBlocked);
    }
    ParityVerdict {
        parity_ok: blockers.is_empty(),
        blockers,
    }
}

fn is_win32_reserved_device_stem(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or("").trim_end_matches(' ');
    if stem.is_empty() {
        return false;
    }
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CLOCK$"
            | "CONIN$"
            | "CONOUT$"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "COM\u{00B9}"
            | "COM\u{00B2}"
            | "COM\u{00B3}"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT\u{00B9}"
            | "LPT\u{00B2}"
            | "LPT\u{00B3}"
    )
}

/// Validates a relative path before exposing it to the `sandbox-runtime`
/// bridge. Fails closed on empty/whitespace-padded paths, absolute or
/// drive-qualified paths, alternate data streams (`:`), control or hidden
/// characters, traversal or empty/dot segments, Win32 reserved DOS device
/// stems, and git metadata names.
pub fn is_path_allowed_for_srt(rel_path: &str) -> bool {
    if rel_path.is_empty()
        || rel_path.len() > MAX_PATH_BYTES
        || rel_path.trim() != rel_path
        || rel_path.starts_with('~')
    {
        return false;
    }
    if rel_path.starts_with('/')
        || rel_path.starts_with('\\')
        || rel_path.ends_with('/')
        || rel_path.ends_with('\\')
    {
        return false;
    }
    if rel_path.contains(':') {
        return false;
    }
    if rel_path.chars().any(|c| {
        c.is_control()
            || crate::pr_feedback::classify::is_hidden(c)
            || (c.is_whitespace() && c != ' ')
            || matches!(c, '"' | '\'' | '<' | '>' | '|' | '*' | '?')
    }) {
        return false;
    }

    for seg in rel_path.split(['/', '\\']) {
        if seg.is_empty()
            || seg == "."
            || seg.starts_with(' ')
            || seg.ends_with(' ')
            || seg.ends_with('.')
        {
            return false;
        }
        let trimmed = seg.trim_end_matches(['.', ' ']);
        if trimmed.is_empty() || trimmed == ".." {
            return false;
        }
        if is_win32_reserved_device_stem(trimmed) {
            return false;
        }
        if super::git_guard::is_git_name(seg) {
            return false;
        }
    }
    true
}
