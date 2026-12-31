#![cfg_attr(not(test), allow(dead_code))]
//! Availability-only registry catalog for external coding-agent adapters (issue #31).
//!
//! TOOL does not launch external coding agents from this registry. Every entry
//! has `runnable: false` and `requires_brokered_model_channel: true` until a
//! brokered model channel exists that enforces host privacy policy and issues a
//! scoped credential. This module performs no process spawning, no network
//! access, and no credential handling.

use crate::agents::external::{PI_BINARY, PI_NPM_PACKAGE};
use crate::pr_feedback::classify::is_hidden;
use crate::sandbox::SandboxTierInfo;
use serde::Serialize;

const MAX_ADAPTER_ID_LEN: usize = 64;

/// Static metadata for a known external coding-agent adapter candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExternalAdapterEntry {
    pub id: &'static str,
    pub display_name: &'static str,
    pub package_ref: &'static str,
    pub binary: &'static str,
    pub supports_tree_context: bool,
    pub supports_masking: bool,
    /// Always `false`: no external adapter can be launched yet.
    pub runnable: bool,
    /// Always `true`: external adapters require a brokered model channel.
    pub requires_brokered_model_channel: bool,
}

/// Static catalog of known external coding-agent adapters.
pub static ADAPTER_CATALOG: &[ExternalAdapterEntry] = &[
    ExternalAdapterEntry {
        id: "pi",
        display_name: "Pi coding agent",
        package_ref: PI_NPM_PACKAGE,
        binary: PI_BINARY,
        supports_tree_context: false,
        supports_masking: false,
        runnable: false,
        requires_brokered_model_channel: true,
    },
    ExternalAdapterEntry {
        id: "zaly",
        display_name: "Zaly coding agent",
        package_ref: "zaly (candidate — package unverified)",
        binary: "zaly",
        supports_tree_context: true,
        supports_masking: true,
        runnable: false,
        requires_brokered_model_channel: true,
    },
];

/// Availability evaluation for a single external adapter on the current host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdapterAvailability {
    pub entry: ExternalAdapterEntry,
    /// Always `false`: no external adapter can be launched yet.
    pub runnable: bool,
    pub reasons: Vec<String>,
}

/// Return all cataloged adapters in deterministic order sorted by `id`.
pub fn list_adapters() -> Vec<ExternalAdapterEntry> {
    let mut entries: Vec<ExternalAdapterEntry> = ADAPTER_CATALOG.to_vec();
    entries.sort_by(|a, b| a.id.cmp(b.id));
    entries
}

/// Look up an adapter by ASCII id (case-insensitive).
///
/// Rejects empty strings, leading or trailing whitespace, values longer than
/// 64 bytes, non-ASCII text, control characters, and hidden characters.
pub fn find_adapter(raw_id: &str) -> Option<ExternalAdapterEntry> {
    if raw_id.is_empty()
        || raw_id.len() > MAX_ADAPTER_ID_LEN
        || raw_id.trim() != raw_id
        || !raw_id.is_ascii()
        || raw_id.chars().any(|c| c.is_control() || is_hidden(c))
    {
        return None;
    }
    ADAPTER_CATALOG
        .iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(raw_id))
        .cloned()
}

/// Evaluate whether an adapter can run on the host described by `tier`.
///
/// Always returns `runnable: false` with plain-language reasons why it cannot
/// run yet, or `None` if `raw_id` is invalid or unknown.
pub fn evaluate_adapter_availability(
    raw_id: &str,
    tier: &SandboxTierInfo,
) -> Option<AdapterAvailability> {
    let entry = find_adapter(raw_id)?;
    let mut reasons = vec![
        format!(
            "TOOL does not start {} yet: there is no brokered model channel enforcing the host privacy policy and issuing a scoped credential.",
            entry.display_name
        ),
        "Every OS sandbox TOOL uses blocks all network, including loopback addresses, so a confined external agent cannot reach a model directly."
            .to_string(),
        "TOOL never hands the gateway token, any other token, or a provider key to a child process."
            .to_string(),
    ];
    if cfg!(target_os = "windows") && entry.id == "pi" {
        reasons.push(
            "On Windows, a per-user npm install of Pi cannot load inside the AppContainer sandbox."
                .to_string(),
        );
    }
    if !tier.filesystem_confined {
        reasons.push(
            "This host has no OS sandbox for commands, so TOOL refuses to start external agents here."
                .to_string(),
        );
    }
    if !tier.network_isolated {
        reasons.push(
            "This host's sandbox does not isolate network access, so TOOL refuses to start external agents here."
                .to_string(),
        );
    }
    Some(AdapterAvailability {
        entry,
        runnable: false,
        reasons,
    })
}
