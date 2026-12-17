use super::{round2, CpuInfo, DetectedLocalModel, GpuDevice, MemoryInfo, OsInfo, StorageInfo};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCandidate {
    pub id: String,
    pub display_name: String,
    pub params_b: f64,
    pub active_params_b: f64,
    pub layers: usize,
    pub kv_heads: usize,
    pub head_dim: usize,
    pub license_spdx: String,
    pub max_native_ctx: usize,
    pub quality_tier: f64, // 1..10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitRecommendation {
    pub label: String, // "Best quality that fits" | "Fastest / Balanced ★" | "Smallest download"
    pub model_id: String,
    pub display_name: String,
    pub license_spdx: String,
    pub quant: String,
    pub kv_cache_type: String,
    pub context_tokens: usize,
    pub placement: String, // Full GPU | Unified Memory | Hybrid GPU+RAM | CPU
    pub backend: String,
    pub weights_gb: f64,
    pub kv_gb: f64,
    pub total_memory_gb: f64,
    pub est_decode_tok_s: f64,
    pub already_installed: bool,
    pub plain_language_why: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceProfile {
    pub name: String, // Fast | Balanced | Fidelity | Quiet
    pub quant_preference: String,
    pub kv_cache_type: String,
    pub flash_attention: bool,
    pub mmap: bool,
    pub ram_prefix_cache_mb: usize,
    pub nvme_kv_cache_policy: String,
    pub wear_budget_gb_per_day: usize,
    pub warm_pool_size: usize,
    pub speculative_mode: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoConfigPlan {
    pub default_profile: String,
    pub selected_backend: String,
    pub usable_compute_gb: f64,
    pub est_memory_bandwidth_gbps: f64,
    pub picks: Vec<FitRecommendation>,
    pub profiles: Vec<PerformanceProfile>,
    pub summary_plain_language: String,
}

/// Deterministic bits-per-weight table per first-launch-autotuning-context-pack.md §3.1
pub fn bpw_for_quant(quant: &str) -> f64 {
    match quant {
        "Q3_K_M" => 4.00,
        "Q4_K_S" => 4.67,
        "Q4_K_M" | "IQ4_XS" => 4.89,
        "Q5_K_M" => 5.70,
        "Q6_K" => 6.56,
        "Q8_0" | "FP8" => 8.50,
        "F16" | "BF16" => 16.0,
        _ => 4.89,
    }
}

/// Deterministic KV bytes per value (q8_0 = 8.5 bits = 1.0625 B, q4_0 = 4.5 bits = 0.5625 B, f16 = 2.0 B)
pub fn kv_bytes_per_elem(kv_type: &str) -> f64 {
    match kv_type {
        "q8_0" | "fp8" => 1.0625,
        "q4_0" => 0.5625,
        _ => 2.0,
    }
}

/// Exact fit math: weights + KV(ctx * parallel_seqs) + compute buffer
pub fn estimate_memory_gb(
    model: &ModelCandidate,
    quant: &str,
    ctx: usize,
    kv_type: &str,
    parallel_seqs: usize,
) -> (f64, f64, f64) {
    let weights_gb = (model.params_b * bpw_for_quant(quant)) / 8.0;
    let kv_bytes_per_tok =
        2.0 * (model.layers as f64) * (model.kv_heads as f64) * (model.head_dim as f64)
            * kv_bytes_per_elem(kv_type);
    let kv_gb = (kv_bytes_per_tok * (ctx as f64) * (parallel_seqs as f64))
        / (1024.0 * 1024.0 * 1024.0);
    let overhead_gb = 0.65;
    (
        round2(weights_gb),
        round2(kv_gb),
        round2(weights_gb + kv_gb + overhead_gb),
    )
}

/// Built-in Apache-2.0 / MIT curated candidate catalog (local-first license allowlist).
pub fn default_open_catalog() -> Vec<ModelCandidate> {
    vec![
        ModelCandidate {
            id: "qwen3-1.7b".into(),
            display_name: "Qwen3 1.7B".into(),
            params_b: 1.7,
            active_params_b: 1.7,
            layers: 28,
            kv_heads: 8,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 32768,
            quality_tier: 4.5,
        },
        ModelCandidate {
            id: "qwen3-4b".into(),
            display_name: "Qwen3 4B".into(),
            params_b: 4.0,
            active_params_b: 4.0,
            layers: 36,
            kv_heads: 8,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 32768,
            quality_tier: 6.2,
        },
        ModelCandidate {
            id: "qwen3-8b".into(),
            display_name: "Qwen3 8B".into(),
            params_b: 8.0,
            active_params_b: 8.0,
            layers: 36,
            kv_heads: 8,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 65536,
            quality_tier: 7.4,
        },
        ModelCandidate {
            id: "gemma-4-12b".into(),
            display_name: "Gemma 4 12B".into(),
            params_b: 12.0,
            active_params_b: 12.0,
            layers: 48,
            kv_heads: 8,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 131072,
            quality_tier: 8.1,
        },
        ModelCandidate {
            id: "qwen3-30b-a3b".into(),
            display_name: "Qwen3 30B-A3B (MoE)".into(),
            params_b: 30.0,
            active_params_b: 3.0,
            layers: 48,
            kv_heads: 4,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 131072,
            quality_tier: 8.8,
        },
        ModelCandidate {
            id: "qwen3-32b".into(),
            display_name: "Qwen3 32B".into(),
            params_b: 32.0,
            active_params_b: 32.0,
            layers: 64,
            kv_heads: 8,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 65536,
            quality_tier: 9.2,
        },
    ]
}

pub fn build_auto_config_plan(
    os: &OsInfo,
    cpu: &CpuInfo,
    mem: &MemoryInfo,
    gpus: &[GpuDevice],
    storage: &StorageInfo,
    local_models: &[DetectedLocalModel],
) -> AutoConfigPlan {
    let primary_gpu = gpus.first();
    let (usable_compute_gb, est_bw, selected_backend, placement) = if let Some(gpu) = primary_gpu {
        let usable = (gpu.vram_free_gb.max(gpu.vram_total_gb * 0.85) * 0.92).max(1.0);
        let place = if gpu.unified {
            "Unified Memory"
        } else {
            "Full GPU"
        };
        (
            round2(usable),
            gpu.est_bandwidth_gbps,
            gpu.primary_backend.clone(),
            place.to_string(),
        )
    } else {
        // CPU-only: dual-channel DDR5/DDR4 conservative estimate ~55 GB/s
        (
            mem.usable_for_models_gb,
            55.0,
            format!("CPU ({})", cpu.simd_features.join("/").if_empty("scalar")),
            "CPU".to_string(),
        )
    };

    let catalog = default_open_catalog();
    let mut fitting: Vec<(FitRecommendation, f64)> = Vec::new();

    for cand in &catalog {
        for quant in ["Q4_K_M", "Q5_K_M"] {
            for ctx in [32768usize, 16384, 8192] {
                let ctx_capped = ctx.min(cand.max_native_ctx);
                let (w_gb, kv_gb, total_gb) =
                    estimate_memory_gb(cand, quant, ctx_capped, "q8_0", 1);

                // Check fit on primary compute or hybrid GPU+RAM for MoE
                let (fits, eff_placement, eff_bw) = if total_gb <= usable_compute_gb {
                    (true, placement.clone(), est_bw)
                } else if cand.active_params_b < cand.params_b
                    && total_gb <= mem.usable_for_models_gb
                {
                    (true, "MoE Hybrid GPU+RAM".to_string(), 55.0)
                } else {
                    (false, String::new(), 0.0)
                };

                if !fits || (storage.free_gb > 0.0 && w_gb * 1.2 > storage.free_gb) {
                    continue;
                }

                let active_gb = (cand.active_params_b * bpw_for_quant(quant)) / 8.0;
                // Decode efficiency eta ~ 0.65
                let est_tok_s = round2(((eff_bw * 0.65) / active_gb.max(0.5)).min(220.0));
                let installed = local_models
                    .iter()
                    .any(|m| m.name.to_lowercase().contains(&cand.id.replace('-', "")));

                let why = format!(
                    "Fits comfortably in {:.1} GB {} ({:.1} GB weights + {:.1} GB q8 KV at {}K context) with ~{:.0} tok/s decode.",
                    usable_compute_gb,
                    eff_placement,
                    w_gb,
                    kv_gb,
                    ctx_capped / 1024,
                    est_tok_s
                );

                fitting.push((
                    FitRecommendation {
                        label: String::new(),
                        model_id: cand.id.clone(),
                        display_name: cand.display_name.clone(),
                        license_spdx: cand.license_spdx.clone(),
                        quant: quant.to_string(),
                        kv_cache_type: "q8_0".to_string(),
                        context_tokens: ctx_capped,
                        placement: eff_placement,
                        backend: selected_backend.clone(),
                        weights_gb: w_gb,
                        kv_gb,
                        total_memory_gb: total_gb,
                        est_decode_tok_s: est_tok_s,
                        already_installed: installed,
                        plain_language_why: why,
                    },
                    cand.quality_tier,
                ));
                break; // take largest fitting context for this (model, quant)
            }
        }
    }

    // Pick 3 labelled recommendations: Best quality, Fastest/Balanced ★, Smallest download
    let mut picks = Vec::new();
    if let Some((best_q, _)) = fitting
        .iter()
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    {
        let mut rec = best_q.clone();
        rec.label = "Best quality that fits".into();
        picks.push(rec);
    }

    if let Some((balanced, _)) = fitting
        .iter()
        .filter(|(r, _)| r.est_decode_tok_s >= 10.0 && r.quant == "Q4_K_M")
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .or_else(|| fitting.first())
    {
        let mut rec = balanced.clone();
        rec.label = "Fastest / Balanced ★".into();
        picks.push(rec);
    }

    if let Some((smallest, _)) = fitting.iter().min_by(|a, b| {
        a.0.weights_gb
            .partial_cmp(&b.0.weights_gb)
            .unwrap_or(std::cmp::Ordering::Equal)
    }) {
        let mut rec = smallest.clone();
        rec.label = "Smallest download".into();
        picks.push(rec);
    }

    let ram_cap_mb = ((mem.available_gb * 0.25) * 1024.0).clamp(1024.0, 8192.0) as usize;
    let profiles = vec![
        PerformanceProfile {
            name: "Fast".into(),
            quant_preference: "Q4_K_M".into(),
            kv_cache_type: "q8_0".into(),
            flash_attention: true,
            mmap: true,
            ram_prefix_cache_mb: ram_cap_mb,
            nvme_kv_cache_policy: "selective-2nd-hit-encrypted".into(),
            wear_budget_gb_per_day: 40,
            warm_pool_size: 2,
            speculative_mode: "ngram-mod (acceptance-gated)".into(),
            description: "Lowest latency: aggressive warm pool, Q4_K_M, predictive preload while typing.".into(),
        },
        PerformanceProfile {
            name: "Balanced".into(),
            quant_preference: "Q4_K_M / Q5_K_M".into(),
            kv_cache_type: "q8_0".into(),
            flash_attention: true,
            mmap: true,
            ram_prefix_cache_mb: ram_cap_mb,
            nvme_kv_cache_policy: "selective-2nd-hit-encrypted".into(),
            wear_budget_gb_per_day: 25,
            warm_pool_size: 1,
            speculative_mode: "ngram-mod for code edits".into(),
            description: "Default: best accuracy-per-second with q8 KV cache and safe SSD wear budget.".into(),
        },
        PerformanceProfile {
            name: "Fidelity".into(),
            quant_preference: "Q6_K / Q8_0".into(),
            kv_cache_type: "f16".into(),
            flash_attention: true,
            mmap: true,
            ram_prefix_cache_mb: ram_cap_mb,
            nvme_kv_cache_policy: "write-back-on-eviction".into(),
            wear_budget_gb_per_day: 30,
            warm_pool_size: 1,
            speculative_mode: "lossless-only".into(),
            description: "Maximum precision for coding, math, and high-stakes verification.".into(),
        },
        PerformanceProfile {
            name: "Quiet".into(),
            quant_preference: "Q4_K_M (small)".into(),
            kv_cache_type: "q8_0".into(),
            flash_attention: true,
            mmap: true,
            ram_prefix_cache_mb: 1024,
            nvme_kv_cache_policy: "disabled-battery-saver".into(),
            wear_budget_gb_per_day: 5,
            warm_pool_size: 0,
            speculative_mode: "off".into(),
            description: "Battery & thermal friendly: minimal warm pool, smaller model, zero swap thrash.".into(),
        },
    ];

    let summary_plain_language = format!(
        "Detected {} ({}) with {:.1} GB usable compute on {}. Recommended profile: Balanced (q8_0 KV cache + flash attention + mmap). {} local model(s) found on disk/daemons.",
        os.name,
        os.arch,
        usable_compute_gb,
        selected_backend,
        local_models.len()
    );

    AutoConfigPlan {
        default_profile: "Balanced".into(),
        selected_backend,
        usable_compute_gb,
        est_memory_bandwidth_gbps: est_bw,
        picks,
        profiles,
        summary_plain_language,
    }
}

trait StrFallback {
    fn if_empty(self, fallback: &str) -> String;
}
impl StrFallback for String {
    fn if_empty(self, fallback: &str) -> String {
        if self.is_empty() {
            fallback.to_string()
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_math_matches_spec_anchor() {
        // Anchor from first-launch-autotuning-context-pack.md:
        // 8B Q4_K_M weights ~4.89 GiB; KV f16 @ 8k ~1.0 GiB; q8_0 halves KV
        let m = ModelCandidate {
            id: "llama-3.1-8b".into(),
            display_name: "Llama 3.1 8B".into(),
            params_b: 8.0,
            active_params_b: 8.0,
            layers: 32,
            kv_heads: 8,
            head_dim: 128,
            license_spdx: "Apache-2.0".into(),
            max_native_ctx: 131072,
            quality_tier: 7.0,
        };
        let (w, kv_f16, _) = estimate_memory_gb(&m, "Q4_K_M", 8192, "f16", 1);
        let (_, kv_q8, _) = estimate_memory_gb(&m, "Q4_K_M", 8192, "q8_0", 1);
        assert!((w - 4.89).abs() < 0.05);
        assert!((kv_f16 - 1.0).abs() < 0.05);
        assert!(kv_q8 < kv_f16 * 0.6);
    }
}
