//! Speculative-decoding drafter pairs: MTP/DFlash2 Apache-2.0/MIT only, acceptance metrics,
//! and greedy-decoding equality verification (issue #43).
//!
//! - **Fail-closed license gate**: ONLY permissive `Apache-2.0` or `MIT` drafters are allowed;
//!   non-commercial (`CC-BY-NC-*`, `NC`), custom, or unknown licenses are hard-rejected.
//! - **Honest acceptance metrics**: reports `measured` only when real positive token counts and
//!   timings are provided (`unmeasured` otherwise — never fabricates speedups).
//! - **Greedy equality check**: verifies token-for-token equivalence between baseline target
//!   decoding and speculative decoding.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DrafterArchitecture {
    Mtp,
    DFlash2,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeculativeDrafterPair {
    pub id: String,
    pub target_model_id: String,
    pub drafter_model_id: String,
    pub architecture: DrafterArchitecture,
    pub drafter_license_spdx: String,
    pub draft_tokens_k: usize,
    pub engine_flags: Vec<String>,
    /// Vendor-reported or unmeasured until locally benchmarked.
    pub speedup_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GreedyEqualityReport {
    pub greedy_equal: bool,
    pub tokens_compared: usize,
    pub first_mismatch_index: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecAcceptanceMetrics {
    pub drafted_tokens: usize,
    pub accepted_tokens: usize,
    pub acceptance_rate: Option<f64>,
    pub measured_speedup: Option<f64>,
    pub metric_source: String, // "measured" | "unmeasured"
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Fail-closed permissive license check for speculative drafters (Apache-2.0 / MIT only).
pub fn is_permissive_drafter_license(spdx: &str) -> bool {
    matches!(
        spdx.trim().to_ascii_lowercase().as_str(),
        "apache-2.0" | "mit"
    )
}

pub fn validate_drafter_pair(pair: &SpeculativeDrafterPair) -> Result<()> {
    if !is_permissive_drafter_license(&pair.drafter_license_spdx) {
        return Err(anyhow!(
            "Drafter '{}' rejected by license gate: '{}' is not an allowed permissive license (Apache-2.0 or MIT only; NC/Custom/Proprietary blocked).",
            pair.drafter_model_id,
            pair.drafter_license_spdx
        ));
    }
    if pair.draft_tokens_k == 0 || pair.draft_tokens_k > 16 {
        return Err(anyhow!(
            "draft_tokens_k must be in 1..=16 (got {})",
            pair.draft_tokens_k
        ));
    }
    Ok(())
}

pub fn curated_spec_pairs() -> Vec<SpeculativeDrafterPair> {
    vec![
        SpeculativeDrafterPair {
            id: "qwen3-32b-dflash2".into(),
            target_model_id: "qwen3-32b-q4_k_m".into(),
            drafter_model_id: "qwen3-0.6b-dflash2-q8_0".into(),
            architecture: DrafterArchitecture::DFlash2,
            drafter_license_spdx: "Apache-2.0".into(),
            draft_tokens_k: 6,
            engine_flags: vec!["--draft-max".into(), "6".into(), "--draft-min".into(), "2".into()],
            speedup_note: "Unmeasured locally; run paired baseline vs spec bench to measure.".into(),
        },
        SpeculativeDrafterPair {
            id: "qwen4-32b-a3b-mtp".into(),
            target_model_id: "qwen4-32b-a3b-q4_k_m".into(),
            drafter_model_id: "qwen4-mtp-head".into(),
            architecture: DrafterArchitecture::Mtp,
            drafter_license_spdx: "Apache-2.0".into(),
            draft_tokens_k: 4,
            engine_flags: vec!["--mtp".into(), "--draft-max".into(), "4".into()],
            speedup_note: "Unmeasured locally; run paired baseline vs spec bench to measure.".into(),
        },
    ]
}

pub fn verify_greedy_equality(
    baseline_tokens: &[u32],
    speculative_tokens: &[u32],
) -> GreedyEqualityReport {
    let min_len = baseline_tokens.len().min(speculative_tokens.len());
    for i in 0..min_len {
        if baseline_tokens[i] != speculative_tokens[i] {
            return GreedyEqualityReport {
                greedy_equal: false,
                tokens_compared: i + 1,
                first_mismatch_index: Some(i),
            };
        }
    }
    if baseline_tokens.len() != speculative_tokens.len() {
        return GreedyEqualityReport {
            greedy_equal: false,
            tokens_compared: min_len,
            first_mismatch_index: Some(min_len),
        };
    }
    GreedyEqualityReport {
        greedy_equal: true,
        tokens_compared: min_len,
        first_mismatch_index: None,
    }
}

pub fn compute_acceptance_metrics(
    drafted_tokens: usize,
    accepted_tokens: usize,
    wall_ms_baseline: f64,
    wall_ms_spec: f64,
    from_live_engine: bool,
) -> SpecAcceptanceMetrics {
    if drafted_tokens == 0 || wall_ms_baseline <= 0.0 || wall_ms_spec <= 0.0 {
        return SpecAcceptanceMetrics {
            drafted_tokens,
            accepted_tokens,
            acceptance_rate: None,
            measured_speedup: None,
            metric_source: "unmeasured".into(),
        };
    }
    let clamped_accepted = accepted_tokens.min(drafted_tokens);
    let rate = round2(clamped_accepted as f64 / drafted_tokens as f64);
    let speedup = round2(wall_ms_baseline / wall_ms_spec);
    SpecAcceptanceMetrics {
        drafted_tokens,
        accepted_tokens: clamped_accepted,
        acceptance_rate: Some(rate),
        measured_speedup: Some(speedup),
        metric_source: if from_live_engine {
            "measured"
        } else {
            "reported"
        }
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_commercial_and_custom_drafters_are_rejected_while_apache_passes() {
        for pair in curated_spec_pairs() {
            assert!(validate_drafter_pair(&pair).is_ok());
        }

        let nc_pair = SpeculativeDrafterPair {
            id: "bad-nc".into(),
            target_model_id: "target-70b".into(),
            drafter_model_id: "nc-drafter-1b".into(),
            architecture: DrafterArchitecture::DFlash2,
            drafter_license_spdx: "CC-BY-NC-4.0".into(),
            draft_tokens_k: 4,
            engine_flags: vec![],
            speedup_note: "vendor_reported".into(),
        };
        let err = validate_drafter_pair(&nc_pair).unwrap_err();
        assert!(err.to_string().contains("license gate"));
    }

    #[test]
    fn greedy_equality_and_acceptance_metrics_are_honest() {
        let eq = verify_greedy_equality(&[10, 20, 30], &[10, 20, 30]);
        assert!(eq.greedy_equal);
        assert_eq!(eq.first_mismatch_index, None);

        let neq = verify_greedy_equality(&[10, 20, 30], &[10, 99, 30]);
        assert!(!neq.greedy_equal);
        assert_eq!(neq.first_mismatch_index, Some(1));

        let unm = compute_acceptance_metrics(0, 0, 0.0, 0.0, false);
        assert_eq!(unm.metric_source, "unmeasured");
        assert!(unm.measured_speedup.is_none());

        let rep = compute_acceptance_metrics(100, 75, 1000.0, 500.0, false);
        assert_eq!(rep.metric_source, "reported");

        let m = compute_acceptance_metrics(100, 75, 1000.0, 500.0, true);
        assert_eq!(m.metric_source, "measured");
        assert_eq!(m.acceptance_rate, Some(0.75));
        assert_eq!(m.measured_speedup, Some(2.0));
    }
}
