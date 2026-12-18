//! Hardware-aware Autotuner + Honest 3-Prompt Bench (issue #30).
//!
//! Maps `(gpu_vendor, vram_gb, ram_gb, has_nvme_ssd, mem_bw_gbps)` to a safe, non-OOM
//! `(engine, quant, kv_cache, ctx, moe_placement)` plan and provides a 3-prompt micro-bench
//! that labels throughput honestly (`measured` vs `estimated`).

use crate::catalog::{estimate_catalog_fit, seeded_catalog_v2, BenchmarkSource, CatalogArtifact};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareFixture {
    pub gpu_vendor: String, // nvidia | amd | apple | intel | cpu_only
    pub vram_gb: f64,
    pub ram_gb: f64,
    pub has_nvme_ssd: bool,
    pub mem_bw_gbps: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MoePlacementPlan {
    pub is_moe: bool,
    pub mode: String, // full_vram | moe_active_vram_inactive_ram | cpu_ram_only
    pub gpu_layers_gb: f64,
    pub ram_offload_gb: f64,
    pub kv_and_overhead_gb: f64,
    pub vram_budget_gb: f64,
    pub oom_safe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutotunePlan {
    pub hardware: HardwareFixture,
    pub recommended_engine: String,
    pub recommended_model_id: String,
    pub quant: String,
    pub kv_cache_type: String,
    pub context_tokens: usize,
    pub placement: MoePlacementPlan,
    pub est_decode_tok_s: f64,
    pub speed_label: BenchmarkSource,
    pub plain_language_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchPromptSample {
    pub prompt_id: String,
    pub output_tokens: usize,
    pub ttft_ms: f64,
    pub total_ms: f64,
    pub tok_per_sec: f64,
    pub metric_source: BenchmarkSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreePromptBenchReport {
    pub model_id: String,
    pub engine: String,
    pub samples: Vec<BenchPromptSample>,
    pub avg_tok_per_sec: f64,
    pub avg_ttft_ms: f64,
    pub metric_source: BenchmarkSource,
}

pub const THREE_BENCH_PROMPTS: &[(&str, &str)] = &[
    ("short_qa", "Explain why KV cache quantization saves VRAM in two plain sentences."),
    ("code_gen", "Write a Rust function that trims trailing ASCII whitespace without allocating."),
    ("long_extract", "List the three risk items from the provided deployment checklist as JSON."),
];

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn select_engine_for_vendor(vendor: &str) -> &'static str {
    match vendor.to_ascii_lowercase().as_str() {
        "apple" => "rapid_mlx_or_llamacpp_metal",
        "nvidia" => "llamacpp_cuda",
        "amd" => "llamacpp_rocm_or_vulkan",
        "intel" => "llamacpp_vulkan",
        _ => "llamacpp_cpu",
    }
}

/// Compute a guaranteed non-OOM MoE/dense placement plan against `usable_vram_gb` (reserving
/// 10% headroom for OS compositor & allocator fragmentation).
pub fn plan_moe_placement(
    artifact: &CatalogArtifact,
    quant: &str,
    kv_type: &str,
    ctx: usize,
    hw: &HardwareFixture,
) -> MoePlacementPlan {
    let usable_vram = (hw.vram_gb * 0.90).max(0.0);
    let fit = estimate_catalog_fit(artifact, quant, kv_type, ctx, usable_vram, hw.mem_bw_gbps);
    let is_moe = artifact.active_params_b < artifact.params_b * 0.85;
    let kv_and_overhead = round2(fit.kv_gb + fit.overhead_gb);

    if fit.total_gb <= usable_vram {
        return MoePlacementPlan {
            is_moe,
            mode: "full_vram".into(),
            gpu_layers_gb: fit.weights_gb,
            ram_offload_gb: 0.0,
            kv_and_overhead_gb: kv_and_overhead,
            vram_budget_gb: round2(usable_vram),
            oom_safe: true,
        };
    }

    // For MoE models: keep active experts + KV + overhead in VRAM and offload cold experts to RAM.
    if is_moe {
        let active_weights_gb =
            round2(fit.weights_gb * (artifact.active_params_b / artifact.params_b.max(0.1)) * 1.35);
        let needed_vram = active_weights_gb + kv_and_overhead;
        let spill_ram = round2((fit.weights_gb - active_weights_gb).max(0.0));
        let usable_ram = hw.ram_gb * 0.70;
        if needed_vram <= usable_vram && spill_ram <= usable_ram {
            return MoePlacementPlan {
                is_moe: true,
                mode: "moe_active_vram_inactive_ram".into(),
                gpu_layers_gb: active_weights_gb,
                ram_offload_gb: spill_ram,
                kv_and_overhead_gb: kv_and_overhead,
                vram_budget_gb: round2(usable_vram),
                oom_safe: true,
            };
        }
    }

    let usable_ram = hw.ram_gb * 0.75;
    MoePlacementPlan {
        is_moe,
        mode: "cpu_ram_only".into(),
        gpu_layers_gb: 0.0,
        ram_offload_gb: fit.weights_gb,
        kv_and_overhead_gb: kv_and_overhead,
        vram_budget_gb: round2(usable_vram),
        oom_safe: fit.total_gb <= usable_ram,
    }
}

/// Choose the highest-capability non-blocked local model, quant, and context window that fits
/// cleanly without OOM on `hw`.
pub fn autotune_for_hardware(hw: &HardwareFixture) -> AutotunePlan {
    let engine = select_engine_for_vendor(&hw.gpu_vendor);
    let usable_vram = (hw.vram_gb * 0.90).max(0.0);
    let candidates: Vec<CatalogArtifact> = seeded_catalog_v2()
        .into_iter()
        .filter(|a| !a.blocked_by_default && a.role != "embedding")
        .collect();

    // Order from highest quality/size down; pick first that fits VRAM (or MoE VRAM+RAM) without OOM
    let quant_ctx_tiers: &[(&str, &str, usize)] = &[
        ("Q5_K_M", "q8_0", 16384),
        ("Q4_K_M", "q8_0", 8192),
        ("Q4_K_M", "q4_0", 4096),
        ("Q3_K_M", "q4_0", 4096),
    ];

    let mut sorted = candidates.clone();
    sorted.sort_by(|a, b| {
        b.params_b
            .partial_cmp(&a.params_b)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    for cand in &sorted {
        for &(quant, kv, ctx) in quant_ctx_tiers {
            let placement = plan_moe_placement(cand, quant, kv, ctx, hw);
            if placement.oom_safe && placement.mode != "cpu_ram_only" {
                let fit = estimate_catalog_fit(cand, quant, kv, ctx, usable_vram, hw.mem_bw_gbps);
                return AutotunePlan {
                    hardware: hw.clone(),
                    recommended_engine: engine.into(),
                    recommended_model_id: cand.id.clone(),
                    quant: quant.into(),
                    kv_cache_type: kv.into(),
                    context_tokens: ctx,
                    placement: placement.clone(),
                    est_decode_tok_s: fit.est_decode_tok_s,
                    speed_label: BenchmarkSource::Estimated,
                    plain_language_summary: format!(
                        "{} ({}, {} ctx) on {} via {}: {:.2} GB VRAM budget, ~{} tok/s (estimated; run 3-prompt bench to measure).",
                        cand.display_name,
                        quant,
                        ctx,
                        engine,
                        placement.mode,
                        placement.vram_budget_gb,
                        fit.est_decode_tok_s
                    ),
                };
            }
        }
    }

    // Safe fallback to smallest allowed model
    let smallest = sorted.last().cloned().unwrap_or_else(|| candidates[0].clone());
    let placement = plan_moe_placement(&smallest, "Q4_K_M", "q4_0", 4096, hw);
    let fit = estimate_catalog_fit(&smallest, "Q4_K_M", "q4_0", 4096, usable_vram, hw.mem_bw_gbps);
    AutotunePlan {
        hardware: hw.clone(),
        recommended_engine: engine.into(),
        recommended_model_id: smallest.id.clone(),
        quant: "Q4_K_M".into(),
        kv_cache_type: "q4_0".into(),
        context_tokens: 4096,
        placement,
        est_decode_tok_s: fit.est_decode_tok_s,
        speed_label: BenchmarkSource::Estimated,
        plain_language_summary: format!(
            "Safe fallback {} (Q4_K_M, 4096 ctx) on {}: ~{} tok/s (estimated).",
            smallest.display_name, engine, fit.est_decode_tok_s
        ),
    }
}

/// Run an honest 3-prompt micro-bench using a supplied runner closure returning
/// `(output_tokens, ttft_ms)` and tag results strictly as `BenchmarkSource::Measured`.
pub fn run_three_prompt_bench<F>(
    model_id: &str,
    engine: &str,
    mut runner: F,
) -> ThreePromptBenchReport
where
    F: FnMut(&str) -> (usize, f64),
{
    let mut samples = Vec::with_capacity(THREE_BENCH_PROMPTS.len());
    for &(pid, prompt) in THREE_BENCH_PROMPTS {
        let start = Instant::now();
        let (out_toks, ttft_ms) = runner(prompt);
        let total_ms = (start.elapsed().as_secs_f64() * 1000.0).max(0.1);
        let tok_per_sec = round2((out_toks as f64) / (total_ms / 1000.0));
        samples.push(BenchPromptSample {
            prompt_id: pid.into(),
            output_tokens: out_toks,
            ttft_ms: round2(ttft_ms),
            total_ms: round2(total_ms),
            tok_per_sec,
            metric_source: BenchmarkSource::Measured,
        });
    }
    let n = samples.len().max(1) as f64;
    let avg_tok_per_sec = round2(samples.iter().map(|s| s.tok_per_sec).sum::<f64>() / n);
    let avg_ttft_ms = round2(samples.iter().map(|s| s.ttft_ms).sum::<f64>() / n);
    ThreePromptBenchReport {
        model_id: model_id.into(),
        engine: engine.into(),
        samples,
        avg_tok_per_sec,
        avg_ttft_ms,
        metric_source: BenchmarkSource::Measured,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autotuner_no_oom_on_8gb_12gb_24gb_fixtures() {
        let fixtures = [
            HardwareFixture { gpu_vendor: "nvidia".into(), vram_gb: 8.0, ram_gb: 16.0, has_nvme_ssd: true, mem_bw_gbps: 288.0 },
            HardwareFixture { gpu_vendor: "nvidia".into(), vram_gb: 12.0, ram_gb: 32.0, has_nvme_ssd: true, mem_bw_gbps: 360.0 },
            HardwareFixture { gpu_vendor: "apple".into(), vram_gb: 24.0, ram_gb: 24.0, has_nvme_ssd: true, mem_bw_gbps: 400.0 },
        ];
        for hw in &fixtures {
            let plan = autotune_for_hardware(hw);
            assert!(
                plan.placement.oom_safe,
                "autotuner produced OOM plan for {}GB VRAM: {:?}",
                hw.vram_gb,
                plan
            );
            assert!(
                plan.placement.gpu_layers_gb + plan.placement.kv_and_overhead_gb
                    <= plan.placement.vram_budget_gb + 0.05,
                "GPU allocation exceeded 90% VRAM budget on {}GB fixture: {:?}",
                hw.vram_gb,
                plan.placement
            );
            // Autotune speed is always honestly labeled Estimated (never Measured before bench)
            assert_eq!(plan.speed_label, BenchmarkSource::Estimated);
        }
    }

    #[test]
    fn moe_offload_places_active_experts_in_vram_and_spills_cold_to_ram() {
        let qwen4 = seeded_catalog_v2()
            .into_iter()
            .find(|a| a.id == "qwen4-32b-a3b")
            .unwrap();
        let hw = HardwareFixture {
            gpu_vendor: "nvidia".into(),
            vram_gb: 12.0,
            ram_gb: 64.0,
            has_nvme_ssd: true,
            mem_bw_gbps: 360.0,
        };
        let p = plan_moe_placement(&qwen4, "Q4_K_M", "q8_0", 8192, &hw);
        assert!(p.is_moe);
        assert_eq!(p.mode, "moe_active_vram_inactive_ram");
        assert!(p.oom_safe);
        assert!(p.gpu_layers_gb > 0.0 && p.ram_offload_gb > 0.0);
    }

    #[test]
    fn three_prompt_bench_reports_measured_metrics_honestly() {
        let rep = run_three_prompt_bench("flint-7b", "llamacpp_cuda", |_prompt| {
            std::thread::sleep(std::time::Duration::from_millis(2));
            (32, 1.5)
        });
        assert_eq!(rep.samples.len(), 3);
        assert_eq!(rep.metric_source, BenchmarkSource::Measured);
        assert!(rep.avg_tok_per_sec > 0.0);
        assert!(rep.samples.iter().all(|s| s.metric_source == BenchmarkSource::Measured));
    }
}
