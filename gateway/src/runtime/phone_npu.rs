//! Deterministic offline phone-NPU lane policy (refs #69).
//!
//! Enforces thermal and battery caps on top of `SmallWindowProfile` and verifies
//! airplane-mode requests only route to local providers.

#![cfg_attr(not(test), allow(dead_code))]

use crate::runtime::small_window::{is_local_provider, SmallWindowProfile};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ThermalState {
    Nominal,
    Fair,
    Serious,
    Critical,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatteryState {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PhoneNpuError {
    InvalidBatteryPercent(u8),
    ZeroContextWindow,
}

impl fmt::Display for PhoneNpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBatteryPercent(percent) => {
                write!(f, "invalid battery percent {percent}: expected 0..=100")
            }
            Self::ZeroContextWindow => {
                write!(f, "requested context window must be greater than 0 tokens")
            }
        }
    }
}

impl std::error::Error for PhoneNpuError {}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ThrottleReason {
    None,
    ThermalFair,
    ThermalSerious,
    ThermalCritical,
    BatteryLow,
    BatteryVeryLow,
    BatteryCritical,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhoneNpuDecision {
    pub admitted: bool,
    pub effective_window_tokens: usize,
    pub max_output_tokens: usize,
    pub max_concurrent_jobs: usize,
    pub background_dreaming_allowed: bool,
    pub airplane_mode: bool,
    pub cloud_fallback_allowed: bool,
    pub throttle_reason: ThrottleReason,
    pub profile: Option<SmallWindowProfile>,
}

const MIN_WINDOW_TOKENS: usize = 1024;
const SERIOUS_CAP_TOKENS: usize = 8192;
const FAIR_CAP_TOKENS: usize = 16384;
const NOMINAL_CAP_TOKENS: usize = 32768;

fn rejected(airplane_mode: bool, cloud_fallback_allowed: bool, reason: ThrottleReason) -> PhoneNpuDecision {
    PhoneNpuDecision {
        admitted: false,
        effective_window_tokens: 0,
        max_output_tokens: 0,
        max_concurrent_jobs: 0,
        background_dreaming_allowed: false,
        airplane_mode,
        cloud_fallback_allowed,
        throttle_reason: reason,
        profile: None,
    }
}

/// Evaluate deterministic phone-NPU admission and resource caps.
pub fn evaluate_phone_npu_budget(
    thermal: ThermalState,
    battery: BatteryState,
    requested_window_tokens: usize,
    airplane_mode: bool,
    allow_cloud_fallback: bool,
) -> Result<PhoneNpuDecision, PhoneNpuError> {
    if battery.percent > 100 {
        return Err(PhoneNpuError::InvalidBatteryPercent(battery.percent));
    }
    if requested_window_tokens == 0 {
        return Err(PhoneNpuError::ZeroContextWindow);
    }

    let cloud_fallback_allowed = if airplane_mode {
        false
    } else {
        allow_cloud_fallback
    };

    if thermal == ThermalState::Critical {
        return Ok(rejected(
            airplane_mode,
            cloud_fallback_allowed,
            ThrottleReason::ThermalCritical,
        ));
    }

    if battery.percent <= 10 && !battery.charging {
        return Ok(rejected(
            airplane_mode,
            cloud_fallback_allowed,
            ThrottleReason::BatteryCritical,
        ));
    }

    let (cap, max_output_tokens, background_dreaming_allowed, throttle_reason) =
        if thermal == ThermalState::Serious || (battery.percent <= 20 && !battery.charging) {
            let reason = if thermal == ThermalState::Serious {
                ThrottleReason::ThermalSerious
            } else {
                ThrottleReason::BatteryVeryLow
            };
            (SERIOUS_CAP_TOKENS, 256, false, reason)
        } else if thermal == ThermalState::Fair || (battery.percent <= 35 && !battery.charging) {
            let reason = if thermal == ThermalState::Fair {
                ThrottleReason::ThermalFair
            } else {
                ThrottleReason::BatteryLow
            };
            (FAIR_CAP_TOKENS, 512, false, reason)
        } else {
            (
                NOMINAL_CAP_TOKENS,
                1024,
                battery.charging,
                ThrottleReason::None,
            )
        };

    let effective_window_tokens = requested_window_tokens.clamp(MIN_WINDOW_TOKENS, cap);
    let profile = Some(SmallWindowProfile::for_context_limit(effective_window_tokens));

    Ok(PhoneNpuDecision {
        admitted: true,
        effective_window_tokens,
        max_output_tokens,
        max_concurrent_jobs: 1,
        background_dreaming_allowed,
        airplane_mode,
        cloud_fallback_allowed,
        throttle_reason,
        profile,
    })
}

/// Verify that a request can be accepted under the decision's admission and airplane-mode rules.
///
/// Callers must still pass `(provider, endpoint)` through `providers::privacy_refusal` to ensure
/// HTTP local-engine labels (`ollama`, `llamacpp`, `lmstudio`, `vllm`, `basalt`, `magnitude`)
/// point to loopback endpoints.
pub fn check_airplane_acceptance(
    decision: &PhoneNpuDecision,
    provider: &str,
) -> Result<(), String> {
    if !decision.admitted || decision.effective_window_tokens == 0 {
        return Err(
            "phone-NPU lane rejected the request under current thermal or battery limits".into(),
        );
    }

    let normalized = provider.trim().to_ascii_lowercase();
    if normalized.is_empty() || provider.chars().any(char::is_control) {
        return Err("provider must be a non-empty valid identifier".into());
    }

    if (decision.airplane_mode || !decision.cloud_fallback_allowed)
        && !is_local_provider(&normalized)
    {
        let safe: String = normalized.chars().take(64).collect();
        return Err(format!(
            "offline policy only allows local providers; rejected '{safe}'"
        ));
    }

    Ok(())
}

#[cfg(test)]
#[path = "phone_npu_tests.rs"]
mod tests;
