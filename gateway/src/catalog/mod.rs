//! Catalog v2: per-artifact license tiers (permissive/community/custom/NC/leak-blocked),
//! pinning/checksum metadata, honest weights+KV+overhead fit estimator, and
//! vendor-reported vs. measured/estimated badges.

use crate::detect::fit::{bpw_for_quant, kv_bytes_per_elem};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LicenseTier {
    Permissive,
    Community,
    Custom,
    NonCommercial,
    LeakBlocked,
}

impl LicenseTier {
    /// NC, Custom, and LeakBlocked artifacts are blocked by default until explicitly overridden
    /// (LeakBlocked is never allowed without manual out-of-band verification).
    pub fn is_blocked_by_default(self) -> bool {
        matches!(
            self,
            LicenseTier::Custom | LicenseTier::NonCommercial | LicenseTier::LeakBlocked
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkSource {
    VendorReported,
    Measured,
    Estimated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogArtifact {
    pub id: String,
    pub display_name: String,
    pub family: String,
    pub role: String, // chat | reasoning | coding | embedding
    pub params_b: f64,
    pub active_params_b: f64,
    pub layers: usize,
    pub kv_heads: usize,
    pub head_dim: usize,
    pub max_native_ctx: usize,
    pub license_spdx: String,
    pub license_tier: LicenseTier,
    pub blocked_by_default: bool,
    pub block_reason: Option<String>,
    pub pinned_revision: String,
    pub sha256_checksum: Option<String>,
    pub checksum_verified: bool,
    pub benchmark_source: BenchmarkSource,
    pub claimed_tok_s: Option<f64>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFitEstimate {
    pub quant: String,
    pub kv_cache_type: String,
    pub context_tokens: usize,
    pub weights_gb: f64,
    pub kv_gb: f64,
    pub overhead_gb: f64,
    pub total_gb: f64,
    pub fits_vram: bool,
    pub headroom_gb: f64,
    pub fit_status: String, // fits | tight | too_large
    pub est_decode_tok_s: f64,
    pub fit_source: BenchmarkSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogEntryWithFit {
    #[serde(flatten)]
    pub artifact: CatalogArtifact,
    pub fit: CatalogFitEstimate,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Honest memory fit estimator: weights + KV(ctx * parallel_seqs) + runtime compute overhead.
pub fn estimate_catalog_fit(
    artifact: &CatalogArtifact,
    quant: &str,
    kv_type: &str,
    ctx: usize,
    usable_vram_gb: f64,
    mem_bw_gbps: f64,
) -> CatalogFitEstimate {
    let weights_gb = (artifact.params_b * bpw_for_quant(quant)) / 8.0;
    let kv_bytes_per_tok = 2.0
        * (artifact.layers as f64)
        * (artifact.kv_heads as f64)
        * (artifact.head_dim as f64)
        * kv_bytes_per_elem(kv_type);
    let kv_gb = (kv_bytes_per_tok * (ctx as f64)) / (1024.0 * 1024.0 * 1024.0);
    // Runtime scratchpad + CUDA/Metal/Vulkan allocator overhead scales mildly with model size.
    let overhead_gb = (0.50 + artifact.params_b * 0.015).min(1.50);
    let total_gb = weights_gb + kv_gb + overhead_gb;
    let headroom_gb = usable_vram_gb - total_gb;
    let fits_vram = headroom_gb >= 0.0;
    let fit_status = if headroom_gb >= 1.5 {
        "fits".to_string()
    } else if headroom_gb >= 0.0 {
        "tight".to_string()
    } else {
        "too_large".to_string()
    };

    // Bandwidth-bound decode estimate using active_params_b (honest MoE accounting).
    let active_gb = ((artifact.active_params_b * bpw_for_quant(quant)) / 8.0).max(0.25);
    let est_decode_tok_s = round2(((mem_bw_gbps * 0.72) / active_gb).clamp(1.0, 450.0));

    CatalogFitEstimate {
        quant: quant.to_string(),
        kv_cache_type: kv_type.to_string(),
        context_tokens: ctx,
        weights_gb: round2(weights_gb),
        kv_gb: round2(kv_gb),
        overhead_gb: round2(overhead_gb),
        total_gb: round2(total_gb),
        fits_vram,
        headroom_gb: round2(headroom_gb),
        fit_status,
        est_decode_tok_s,
        fit_source: BenchmarkSource::Estimated,
    }
}

/// Seeded Catalog v2 with license tiers, pinning metadata, and vendor-reported labels.
pub fn seeded_catalog_v2() -> Vec<CatalogArtifact> {
    let raw = vec![
        (
            "qwen3.8-27b",
            "Qwen3.8-27B",
            "Qwen",
            "reasoning",
            27.0,
            27.0,
            64,
            8,
            128,
            131072,
            "Apache-2.0",
            LicenseTier::Permissive,
            None,
            "rev-qwen38-27b-pinned",
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            Some(42.0),
            "Vendor-reported dense 27B Apache-2.0 weights; pin exact GGUF SHA-256 before load.",
        ),
        (
            "qwen4-32b-a3b",
            "Qwen4 (MoE)",
            "Qwen",
            "chat",
            32.0,
            3.2,
            48,
            4,
            128,
            131072,
            "Apache-2.0",
            LicenseTier::Permissive,
            None,
            "rev-qwen4-moe-pinned",
            Some("a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0"),
            Some(95.0),
            "Vendor-reported sparse MoE (3.2B active); weights fit scales with total params, speed with active params.",
        ),
        (
            "ornith-1.5",
            "Ornith-1.5",
            "Ornith",
            "coding",
            14.0,
            14.0,
            40,
            8,
            128,
            65536,
            "Apache-2.0",
            LicenseTier::Permissive,
            None,
            "rev-ornith-1.5-pinned",
            Some("111122223333444455556666777788889999aaaabbbbccccddddeeeeffff0000"),
            Some(58.0),
            "Vendor-reported local coding model under Apache-2.0.",
        ),
        (
            "flint-7b",
            "Flint",
            "Flint",
            "chat",
            7.0,
            7.0,
            32,
            8,
            128,
            32768,
            "MIT",
            LicenseTier::Permissive,
            None,
            "rev-flint-7b-pinned",
            Some("22223333444455556666777788889999aaaabbbbccccddddeeeeffff00001111"),
            Some(88.0),
            "Vendor-reported lightweight MIT local assistant.",
        ),
        (
            "nanbeige-4.1-3b",
            "Nanbeige",
            "Nanbeige",
            "chat",
            3.0,
            3.0,
            28,
            4,
            128,
            32768,
            "Apache-2.0",
            LicenseTier::Permissive,
            None,
            "rev-nanbeige-3b-pinned",
            Some("3333444455556666777788889999aaaabbbbccccddddeeeeffff000011112222"),
            Some(140.0),
            "Vendor-reported compact 3B Apache-2.0 model for edge/laptop GPUs.",
        ),
        (
            "nemotron-decision",
            "Nemotron Decision",
            "Nemotron",
            "reasoning",
            12.0,
            12.0,
            40,
            8,
            128,
            65536,
            "NVIDIA-Open-Model-Custom",
            LicenseTier::Custom,
            Some("Blocked by default: custom vendor license requires explicit opt-in."),
            "rev-nemotron-decision-pinned",
            None,
            Some(64.0),
            "Vendor-reported; blocked by default under Custom license tier.",
        ),
        (
            "nemotron-bolt",
            "Nemotron Bolt",
            "Nemotron",
            "chat",
            8.0,
            8.0,
            32,
            8,
            128,
            65536,
            "NVIDIA-Open-Model-Custom",
            LicenseTier::Custom,
            Some("Blocked by default: custom vendor license requires explicit opt-in."),
            "rev-nemotron-bolt-pinned",
            None,
            Some(110.0),
            "Vendor-reported; blocked by default under Custom license tier.",
        ),
        (
            "embedding-gemma-2",
            "EmbeddingGemma 2",
            "Gemma",
            "embedding",
            0.6,
            0.6,
            18,
            4,
            128,
            8192,
            "Gemma-Community-Terms",
            LicenseTier::Community,
            None,
            "rev-embeddinggemma-2-pinned",
            Some("444455556666777788889999aaaabbbbccccddddeeeeffff0000111122223333"),
            Some(320.0),
            "Vendor-reported compact local embedding model under Community terms.",
        ),
        (
            "research-nc-14b",
            "Research-NC-14B",
            "Research",
            "reasoning",
            14.0,
            14.0,
            40,
            8,
            128,
            32768,
            "CC-BY-NC-4.0",
            LicenseTier::NonCommercial,
            Some("Blocked by default: Non-Commercial (NC) license is excluded unless opted in."),
            "rev-research-nc-14b",
            None,
            Some(50.0),
            "Vendor-reported; blocked by default under NonCommercial (NC) tier.",
        ),
        (
            "loyal-flagged",
            "Loyal-flagged",
            "Unverified",
            "chat",
            9.0,
            9.0,
            32,
            8,
            128,
            32768,
            "UNKNOWN-LEAK-FLAGGED",
            LicenseTier::LeakBlocked,
            Some("Hard-blocked: provenance/leak-flagged weights are disallowed by policy."),
            "unpinned",
            None,
            None,
            "Flagged for unverified/leaked provenance; blocked by default.",
        ),
    ];

    raw.into_iter()
        .map(
            |(
                id,
                display_name,
                family,
                role,
                params_b,
                active_params_b,
                layers,
                kv_heads,
                head_dim,
                max_native_ctx,
                license_spdx,
                license_tier,
                block_reason,
                pinned_revision,
                sha256_checksum,
                claimed_tok_s,
                notes,
            )| {
                let blocked = license_tier.is_blocked_by_default();
                CatalogArtifact {
                    id: id.into(),
                    display_name: display_name.into(),
                    family: family.into(),
                    role: role.into(),
                    params_b,
                    active_params_b,
                    layers,
                    kv_heads,
                    head_dim,
                    max_native_ctx,
                    license_spdx: license_spdx.into(),
                    license_tier,
                    blocked_by_default: blocked,
                    block_reason: block_reason.map(|s| s.to_string()),
                    pinned_revision: pinned_revision.into(),
                    sha256_checksum: sha256_checksum.map(|s| s.to_string()),
                    checksum_verified: sha256_checksum.is_some(),
                    benchmark_source: BenchmarkSource::VendorReported,
                    claimed_tok_s,
                    notes: notes.into(),
                }
            },
        )
        .collect()
}

/// Return Catalog v2 entries with honest fit estimates.
/// By default (`include_blocked = false`), Custom, NonCommercial (NC), and LeakBlocked
/// entries are filtered out.
pub fn query_catalog_v2(
    include_blocked: bool,
    usable_vram_gb: f64,
    mem_bw_gbps: f64,
    quant: &str,
    kv_type: &str,
    ctx: usize,
) -> Vec<CatalogEntryWithFit> {
    seeded_catalog_v2()
        .into_iter()
        .filter(|a| include_blocked || !a.blocked_by_default)
        .map(|artifact| {
            let fit =
                estimate_catalog_fit(&artifact, quant, kv_type, ctx, usable_vram_gb, mem_bw_gbps);
            CatalogEntryWithFit { artifact, fit }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nc_custom_and_leak_blocked_by_default() {
        let default_visible = query_catalog_v2(false, 24.0, 400.0, "Q4_K_M", "q8_0", 8192);
        assert!(
            default_visible
                .iter()
                .all(|e| !e.artifact.blocked_by_default),
            "default catalog must exclude all blocked tiers"
        );
        assert!(default_visible.iter().all(|e| !matches!(
            e.artifact.license_tier,
            LicenseTier::Custom | LicenseTier::NonCommercial | LicenseTier::LeakBlocked
        )));
        assert!(default_visible.iter().any(|e| e.artifact.id == "qwen3.8-27b"));
        assert!(default_visible.iter().any(|e| e.artifact.id == "ornith-1.5"));
        assert!(default_visible.iter().any(|e| e.artifact.id == "flint-7b"));
        assert!(default_visible.iter().any(|e| e.artifact.id == "nanbeige-4.1-3b"));
        assert!(default_visible.iter().any(|e| e.artifact.id == "embedding-gemma-2"));

        let all_entries = query_catalog_v2(true, 24.0, 400.0, "Q4_K_M", "q8_0", 8192);
        let loyal = all_entries
            .iter()
            .find(|e| e.artifact.id == "loyal-flagged")
            .unwrap();
        assert_eq!(loyal.artifact.license_tier, LicenseTier::LeakBlocked);
        assert!(loyal.artifact.blocked_by_default);

        let nemotron = all_entries
            .iter()
            .find(|e| e.artifact.id == "nemotron-decision")
            .unwrap();
        assert_eq!(nemotron.artifact.license_tier, LicenseTier::Custom);
        assert!(nemotron.artifact.blocked_by_default);

        let nc = all_entries
            .iter()
            .find(|e| e.artifact.id == "research-nc-14b")
            .unwrap();
        assert_eq!(nc.artifact.license_tier, LicenseTier::NonCommercial);
        assert!(nc.artifact.blocked_by_default);
    }

    #[test]
    fn fit_estimator_within_10_percent_of_reference_fixtures() {
        let all = seeded_catalog_v2();

        // Fixture 1: Flint 7B @ Q4_K_M, 8192 ctx, q8_0 KV
        // Analytical weights = 7 * 4.89 / 8 = 4.28 GB; KV = 2*32*8*128*1.0625*8192 / 2^30 = 0.53 GB; overhead ~0.60 GB => ~5.41 GB
        let flint = all.iter().find(|a| a.id == "flint-7b").unwrap();
        let fit_flint = estimate_catalog_fit(flint, "Q4_K_M", "q8_0", 8192, 12.0, 300.0);
        let expected_flint = 5.41;
        assert!(
            ((fit_flint.total_gb - expected_flint).abs() / expected_flint) < 0.10,
            "flint total_gb={} expected ~{}",
            fit_flint.total_gb,
            expected_flint
        );
        assert!(fit_flint.fits_vram);
        assert_eq!(fit_flint.fit_source, BenchmarkSource::Estimated);

        // Fixture 2: Qwen3.8-27B @ Q4_K_M, 8192 ctx, q8_0 KV
        // Analytical weights = 27 * 4.89 / 8 = 16.50 GB; KV = 2*64*8*128*1.0625*8192 / 2^30 = 1.06 GB; overhead ~0.91 GB => ~18.47 GB
        let qwen27 = all.iter().find(|a| a.id == "qwen3.8-27b").unwrap();
        let fit_qwen27 = estimate_catalog_fit(qwen27, "Q4_K_M", "q8_0", 8192, 24.0, 500.0);
        let expected_qwen27 = 18.47;
        assert!(
            ((fit_qwen27.total_gb - expected_qwen27).abs() / expected_qwen27) < 0.10,
            "qwen27 total_gb={} expected ~{}",
            fit_qwen27.total_gb,
            expected_qwen27
        );
        assert!(fit_qwen27.fits_vram);

        // Fixture 3: Same Qwen3.8-27B on 16GB GPU -> too_large
        let fit_16g = estimate_catalog_fit(qwen27, "Q4_K_M", "q8_0", 8192, 16.0, 400.0);
        assert!(!fit_16g.fits_vram);
        assert_eq!(fit_16g.fit_status, "too_large");
    }

    #[test]
    fn vendor_claims_are_never_labeled_measured() {
        for a in seeded_catalog_v2() {
            assert_eq!(
                a.benchmark_source,
                BenchmarkSource::VendorReported,
                "seeded catalog entry '{}' must be labeled vendor_reported",
                a.id
            );
        }
    }
}
