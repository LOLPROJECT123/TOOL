//! Hardware-aware Autotuner + Honest 3-Prompt Bench (issue #30).
//!
//! Maps `(gpu_vendor, vram_gb, ram_gb, has_nvme_ssd, mem_bw_gbps)` to a concrete
//! `(engine, quant, kv_cache, ctx, moe_placement, engine_flags)` plan, honestly flags
//! OOM risk when no model fits safely, avoids double-counting Apple unified memory,
//! and provides a live 3-prompt HTTP bench with provenance (`Measured` only on real
//! engine runs; simulated/closure runs are strictly labeled `Estimated`).

use crate::catalog::{estimate_catalog_fit, seeded_catalog_v2, BenchmarkSource, CatalogArtifact};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareFixture {
    pub gpu_vendor: String, // nvidia | amd | apple | intel | cpu_only
    pub vram_gb: f64,
    pub ram_gb: f64,
    pub has_nvme_ssd: bool,
    pub mem_bw_gbps: f64,
    #[serde(default)]
    pub unified_memory: bool,
}

impl HardwareFixture {
    pub fn is_unified(&self) -> bool {
        self.unified_memory || self.gpu_vendor.eq_ignore_ascii_case("apple")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MoePlacementPlan {
    pub is_moe: bool,
    pub unified_memory: bool,
    /// full_vram | unified_memory | moe_active_vram_inactive_ram | cpu_ram_only | exceeds_memory
    pub mode: String,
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
    pub engine_flags: Vec<String>,
    pub est_decode_tok_s: f64,
    pub speed_label: BenchmarkSource,
    pub plain_language_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchProvenance {
    pub endpoint: String,
    pub engine: String,
    pub model_id: String,
    pub measured_at: String,
    pub http_statuses: Vec<u16>,
    pub prompt_count: usize,
    pub usage_reported_by_engine: bool,
    pub streamed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchPromptSample {
    pub prompt_id: String,
    pub output_tokens: usize,
    /// `None` for non-streaming requests where first-token latency is not measured.
    pub ttft_ms: Option<f64>,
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
    pub avg_ttft_ms: Option<f64>,
    pub metric_source: BenchmarkSource,
    pub provenance: Option<BenchProvenance>,
    pub note: String,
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
        "apple" => "llamacpp_metal",
        "nvidia" => "llamacpp_cuda",
        "amd" => "llamacpp_rocm_or_vulkan",
        "intel" => "llamacpp_vulkan",
        _ => "llamacpp_cpu",
    }
}

/// Build concrete engine CLI flags matching the chosen placement, KV cache, and context window.
pub fn build_engine_flags(
    engine: &str,
    ctx: usize,
    kv_type: &str,
    placement: &MoePlacementPlan,
) -> Vec<String> {
    let mut flags = vec![
        "--ctx-size".into(),
        ctx.to_string(),
        "--cache-type-k".into(),
        kv_type.to_string(),
        "--cache-type-v".into(),
        kv_type.to_string(),
        "--flash-attn".into(),
    ];

    match placement.mode.as_str() {
        "full_vram" | "unified_memory" => {
            flags.push("-ngl".into());
            flags.push("99".into());
        }
        "moe_active_vram_inactive_ram" => {
            flags.push("-ngl".into());
            flags.push("99".into());
            flags.push("--override-tensor".into());
            flags.push(".ffn_.*_exps.=CPU".into());
        }
        _ => {
            flags.push("-ngl".into());
            flags.push("0".into());
        }
    }

    if engine == "llamacpp_metal" {
        flags.push("--no-mmap".into());
    }
    flags
}

/// Compute a memory-safe placement plan against `hw`.
///
/// - On Apple / unified-memory hosts, `vram_gb` and `ram_gb` share ONE physical pool;
///   we never double-count them (75% of the single unified pool is usable for models).
/// - On discrete GPU hosts, 90% of VRAM and 70% of system RAM are separate pools.
pub fn plan_moe_placement(
    artifact: &CatalogArtifact,
    quant: &str,
    kv_type: &str,
    ctx: usize,
    hw: &HardwareFixture,
) -> MoePlacementPlan {
    let is_moe = artifact.active_params_b < artifact.params_b * 0.85;
    let is_unified = hw.is_unified();

    if is_unified {
        // Unified memory shares one physical pool — never sum vram_gb + ram_gb.
        let total_pool_gb = hw.ram_gb.max(hw.vram_gb).max(0.0);
        let usable_unified_gb = round2(total_pool_gb * 0.75);
        let fit = estimate_catalog_fit(
            artifact,
            quant,
            kv_type,
            ctx,
            usable_unified_gb,
            hw.mem_bw_gbps,
        );
        let kv_and_overhead = round2(fit.kv_gb + fit.overhead_gb);
        if fit.total_gb <= usable_unified_gb {
            return MoePlacementPlan {
                is_moe,
                unified_memory: true,
                mode: "unified_memory".into(),
                gpu_layers_gb: fit.weights_gb,
                ram_offload_gb: 0.0,
                kv_and_overhead_gb: kv_and_overhead,
                vram_budget_gb: usable_unified_gb,
                oom_safe: true,
            };
        }
        return MoePlacementPlan {
            is_moe,
            unified_memory: true,
            mode: "exceeds_memory".into(),
            gpu_layers_gb: 0.0,
            ram_offload_gb: fit.weights_gb,
            kv_and_overhead_gb: kv_and_overhead,
            vram_budget_gb: usable_unified_gb,
            oom_safe: false,
        };
    }

    let usable_vram = (hw.vram_gb * 0.90).max(0.0);
    let fit = estimate_catalog_fit(artifact, quant, kv_type, ctx, usable_vram, hw.mem_bw_gbps);
    let kv_and_overhead = round2(fit.kv_gb + fit.overhead_gb);

    if fit.total_gb <= usable_vram {
        return MoePlacementPlan {
            is_moe,
            unified_memory: false,
            mode: "full_vram".into(),
            gpu_layers_gb: fit.weights_gb,
            ram_offload_gb: 0.0,
            kv_and_overhead_gb: kv_and_overhead,
            vram_budget_gb: round2(usable_vram),
            oom_safe: true,
        };
    }

    // Discrete GPU MoE: keep active experts + KV + overhead in VRAM and offload cold experts to RAM.
    if is_moe && usable_vram > 0.0 {
        let active_weights_gb =
            round2(fit.weights_gb * (artifact.active_params_b / artifact.params_b.max(0.1)) * 1.35);
        let needed_vram = active_weights_gb + kv_and_overhead;
        let spill_ram = round2((fit.weights_gb - active_weights_gb).max(0.0));
        let usable_ram = (hw.ram_gb * 0.70).max(0.0);
        if needed_vram <= usable_vram && spill_ram <= usable_ram {
            return MoePlacementPlan {
                is_moe: true,
                unified_memory: false,
                mode: "moe_active_vram_inactive_ram".into(),
                gpu_layers_gb: active_weights_gb,
                ram_offload_gb: spill_ram,
                kv_and_overhead_gb: kv_and_overhead,
                vram_budget_gb: round2(usable_vram),
                oom_safe: true,
            };
        }
    }

    let usable_ram = (hw.ram_gb * 0.75).max(0.0);
    let cpu_fits = fit.total_gb <= usable_ram;
    MoePlacementPlan {
        is_moe,
        unified_memory: false,
        mode: if cpu_fits {
            "cpu_ram_only".into()
        } else {
            "exceeds_memory".into()
        },
        gpu_layers_gb: 0.0,
        ram_offload_gb: fit.weights_gb,
        kv_and_overhead_gb: kv_and_overhead,
        vram_budget_gb: round2(usable_vram),
        oom_safe: cpu_fits,
    }
}

/// Choose the highest-capability non-blocked local model, quant, and context window from
/// `catalog` that fits cleanly without OOM on `hw`.
///
/// Returns `None` if `catalog` has no eligible non-blocked chat/code models (never panics).
/// If even the smallest model does not fit safely, returns a plan with `oom_safe: false`
/// and an explicit OOM risk warning in `plain_language_summary`.
pub fn autotune_for_hardware_with_catalog(
    hw: &HardwareFixture,
    catalog: &[CatalogArtifact],
) -> Option<AutotunePlan> {
    let engine = select_engine_for_vendor(&hw.gpu_vendor);
    let usable_budget = if hw.is_unified() {
        (hw.ram_gb.max(hw.vram_gb) * 0.75).max(0.0)
    } else {
        (hw.vram_gb * 0.90).max(0.0)
    };

    let mut sorted: Vec<CatalogArtifact> = catalog
        .iter()
        .filter(|a| !a.blocked_by_default && a.role != "embedding")
        .cloned()
        .collect();
    if sorted.is_empty() {
        return None;
    }

    sorted.sort_by(|a, b| {
        b.params_b
            .partial_cmp(&a.params_b)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let quant_ctx_tiers: &[(&str, &str, usize)] = &[
        ("Q5_K_M", "q8_0", 16384),
        ("Q4_K_M", "q8_0", 8192),
        ("Q4_K_M", "q4_0", 4096),
        ("Q3_K_M", "q4_0", 4096),
    ];

    // 1. Prefer GPU / unified / MoE-hybrid placements that are OOM-safe.
    for cand in &sorted {
        for &(quant, kv, ctx) in quant_ctx_tiers {
            let placement = plan_moe_placement(cand, quant, kv, ctx, hw);
            if placement.oom_safe
                && placement.mode != "cpu_ram_only"
                && placement.mode != "exceeds_memory"
            {
                let fit =
                    estimate_catalog_fit(cand, quant, kv, ctx, usable_budget, hw.mem_bw_gbps);
                let engine_flags = build_engine_flags(engine, ctx, kv, &placement);
                return Some(AutotunePlan {
                    hardware: hw.clone(),
                    recommended_engine: engine.into(),
                    recommended_model_id: cand.id.clone(),
                    quant: quant.into(),
                    kv_cache_type: kv.into(),
                    context_tokens: ctx,
                    placement: placement.clone(),
                    engine_flags,
                    est_decode_tok_s: fit.est_decode_tok_s,
                    speed_label: BenchmarkSource::Estimated,
                    plain_language_summary: format!(
                        "{} ({}, {} ctx) on {} via {}: {:.2} GB budget, ~{} tok/s (estimated; run live 3-prompt bench to measure).",
                        cand.display_name,
                        quant,
                        ctx,
                        engine,
                        placement.mode,
                        placement.vram_budget_gb,
                        fit.est_decode_tok_s
                    ),
                });
            }
        }
    }

    // 2. Fallback to smallest allowed model — honestly report whether it is OOM-safe or unsafe.
    let smallest = sorted.last()?.clone();
    let placement = plan_moe_placement(&smallest, "Q4_K_M", "q4_0", 4096, hw);
    let fit = estimate_catalog_fit(&smallest, "Q4_K_M", "q4_0", 4096, usable_budget, hw.mem_bw_gbps);
    let engine_flags = build_engine_flags(engine, 4096, "q4_0", &placement);
    let summary = if placement.oom_safe {
        format!(
            "CPU RAM fallback {} (Q4_K_M, 4096 ctx) on {}: fits system RAM, ~{} tok/s (estimated).",
            smallest.display_name, engine, fit.est_decode_tok_s
        )
    } else {
        format!(
            "OOM WARNING: Even smallest catalog model {} ({:.2} GB needed) exceeds available memory budget; do not auto-load without smaller quant or more RAM/VRAM.",
            smallest.display_name, fit.total_gb
        )
    };

    Some(AutotunePlan {
        hardware: hw.clone(),
        recommended_engine: engine.into(),
        recommended_model_id: smallest.id.clone(),
        quant: "Q4_K_M".into(),
        kv_cache_type: "q4_0".into(),
        context_tokens: 4096,
        placement,
        engine_flags,
        est_decode_tok_s: fit.est_decode_tok_s,
        speed_label: BenchmarkSource::Estimated,
        plain_language_summary: summary,
    })
}

pub fn autotune_for_hardware(hw: &HardwareFixture) -> Option<AutotunePlan> {
    autotune_for_hardware_with_catalog(hw, &seeded_catalog_v2())
}

fn is_loopback_http_endpoint(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint.trim()) else {
        return false;
    };
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

/// Run a real 3-prompt micro-bench against a live local OpenAI-compatible HTTP engine
/// (`/chat/completions`). Only tags `BenchmarkSource::Measured` when the live engine
/// returns HTTP 200 and reports real `usage.completion_tokens > 0`, with full provenance.
/// Redirects are disabled so loopback validation cannot be bypassed via 30x redirects.
/// Because this uses non-streaming (`stream: false`), `ttft_ms` is honestly `None`.
pub async fn run_live_three_prompt_bench(
    endpoint: &str,
    model_id: &str,
    engine: &str,
) -> Result<ThreePromptBenchReport, String> {
    if !is_loopback_http_endpoint(endpoint) {
        return Err(
            "Live bench only permits local loopback http:// endpoints without userinfo (127.0.0.1, localhost, [::1])"
                .into(),
        );
    }

    let base = endpoint.trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{}/chat/completions", base)
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))?;

    // Refuse a model the engine would run on another computer. `engine` is the
    // caller's label: any label but "ollama" is checked as an unknown server.
    let label = if engine == "ollama" { "ollama" } else { "openai_compat" };
    crate::providers::model_origin::check(label, base.trim_end_matches("/chat/completions"), model_id)
        .await
        .map_err(|e| e.to_string())?;

    let mut samples = Vec::with_capacity(THREE_BENCH_PROMPTS.len());
    let mut http_statuses = Vec::with_capacity(THREE_BENCH_PROMPTS.len());
    let mut all_usage_reported = true;

    for &(pid, prompt) in THREE_BENCH_PROMPTS {
        let start = Instant::now();
        let resp = client
            .post(&url)
            .json(&serde_json::json!({
                "model": model_id,
                "messages": [{ "role": "user", "content": prompt }],
                "max_tokens": 64,
                "temperature": 0.0,
                "stream": false
            }))
            .send()
            .await
            .map_err(|e| format!("bench request failed for '{}': {}", pid, e))?;

        let status = resp.status().as_u16();
        http_statuses.push(status);
        if !resp.status().is_success() {
            return Err(format!(
                "engine returned HTTP {} on bench prompt '{}'",
                status, pid
            ));
        }

        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid JSON from engine on '{}': {}", pid, e))?;
        let total_ms = (start.elapsed().as_secs_f64() * 1000.0).max(0.1);

        let reported_tokens = body
            .pointer("/usage/completion_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .filter(|&n| n > 0);

        let (out_toks, sample_source) = if let Some(toks) = reported_tokens {
            (toks, BenchmarkSource::Measured)
        } else {
            all_usage_reported = false;
            let text = body
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let est_toks = ((text.split_whitespace().count() as f64) * 1.3).ceil() as usize;
            (est_toks.max(1), BenchmarkSource::Estimated)
        };

        let tok_per_sec = round2((out_toks as f64) / (total_ms / 1000.0));
        samples.push(BenchPromptSample {
            prompt_id: pid.into(),
            output_tokens: out_toks,
            ttft_ms: None, // non-streaming request: first-token time not measured
            total_ms: round2(total_ms),
            tok_per_sec,
            metric_source: sample_source,
        });
    }

    let n = samples.len().max(1) as f64;
    let avg_tok_per_sec = round2(samples.iter().map(|s| s.tok_per_sec).sum::<f64>() / n);
    let report_source = if all_usage_reported {
        BenchmarkSource::Measured
    } else {
        BenchmarkSource::Estimated
    };

    Ok(ThreePromptBenchReport {
        model_id: model_id.into(),
        engine: engine.into(),
        samples,
        avg_tok_per_sec,
        avg_ttft_ms: None,
        metric_source: report_source,
        provenance: Some(BenchProvenance {
            endpoint: url,
            engine: engine.into(),
            model_id: model_id.into(),
            measured_at: Utc::now().to_rfc3339(),
            http_statuses,
            prompt_count: THREE_BENCH_PROMPTS.len(),
            usage_reported_by_engine: all_usage_reported,
            streamed: false,
        }),
        note: if all_usage_reported {
            "Measured end-to-end throughput against live local engine with engine-reported completion_tokens (non-streaming; TTFT not measured).".into()
        } else {
            "Live engine omitted usage.completion_tokens; token counts and tok/s are labeled Estimated (non-streaming; TTFT not measured).".into()
        },
    })
}

/// Offline/simulated 3-prompt runner for deterministic tests or dry runs.
/// Strictly labels results as `BenchmarkSource::Estimated` (never `Measured`) and omits provenance.
pub fn run_simulated_three_prompt_bench<F>(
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
            ttft_ms: Some(round2(ttft_ms)),
            total_ms: round2(total_ms),
            tok_per_sec,
            metric_source: BenchmarkSource::Estimated,
        });
    }
    let n = samples.len().max(1) as f64;
    let avg_tok_per_sec = round2(samples.iter().map(|s| s.tok_per_sec).sum::<f64>() / n);
    let avg_ttft_ms = round2(
        samples
            .iter()
            .filter_map(|s| s.ttft_ms)
            .sum::<f64>()
            / n,
    );
    ThreePromptBenchReport {
        model_id: model_id.into(),
        engine: engine.into(),
        samples,
        avg_tok_per_sec,
        avg_ttft_ms: Some(avg_ttft_ms),
        metric_source: BenchmarkSource::Estimated,
        provenance: None,
        note: "Simulated closure runner — labeled Estimated (use run_live_three_prompt_bench for Measured).".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autotuner_no_oom_on_8gb_12gb_24gb_fixtures_and_emits_flags() {
        let fixtures = [
            HardwareFixture {
                gpu_vendor: "nvidia".into(),
                vram_gb: 8.0,
                ram_gb: 16.0,
                has_nvme_ssd: true,
                mem_bw_gbps: 288.0,
                unified_memory: false,
            },
            HardwareFixture {
                gpu_vendor: "nvidia".into(),
                vram_gb: 12.0,
                ram_gb: 32.0,
                has_nvme_ssd: true,
                mem_bw_gbps: 360.0,
                unified_memory: false,
            },
            HardwareFixture {
                gpu_vendor: "apple".into(),
                vram_gb: 24.0,
                ram_gb: 24.0,
                has_nvme_ssd: true,
                mem_bw_gbps: 400.0,
                unified_memory: true,
            },
        ];
        for hw in &fixtures {
            let plan = autotune_for_hardware(hw).expect("non-empty catalog");
            assert!(
                plan.placement.oom_safe,
                "autotuner produced OOM plan for {}GB VRAM: {:?}",
                hw.vram_gb,
                plan
            );
            assert!(
                plan.placement.gpu_layers_gb + plan.placement.kv_and_overhead_gb
                    <= plan.placement.vram_budget_gb + 0.05,
                "GPU allocation exceeded budget on {}GB fixture: {:?}",
                hw.vram_gb,
                plan.placement
            );
            assert_eq!(plan.speed_label, BenchmarkSource::Estimated);
            assert!(plan.engine_flags.contains(&"--ctx-size".to_string()));
            assert!(plan.engine_flags.contains(&"--cache-type-k".to_string()));
        }
    }

    #[test]
    fn apple_unified_memory_does_not_double_count_vram_and_ram() {
        let qwen4 = seeded_catalog_v2()
            .into_iter()
            .find(|a| a.id == "qwen4-32b-a3b")
            .unwrap();
        // 16 GB Apple Silicon Mac: total unified pool is 16 GB (12 GB usable), NOT 16+16=32 GB.
        let hw = HardwareFixture {
            gpu_vendor: "apple".into(),
            vram_gb: 16.0,
            ram_gb: 16.0,
            has_nvme_ssd: true,
            mem_bw_gbps: 200.0,
            unified_memory: true,
        };
        let p = plan_moe_placement(&qwen4, "Q4_K_M", "q8_0", 8192, &hw);
        assert!(p.unified_memory);
        assert_eq!(p.vram_budget_gb, 12.0);
        assert!(!p.oom_safe, "32B Q4 model must NOT fit in 16 GB unified memory");
        assert_eq!(p.mode, "exceeds_memory");
    }

    #[test]
    fn empty_catalog_returns_none_and_tiny_host_flags_oom_unsafe() {
        let tiny_hw = HardwareFixture {
            gpu_vendor: "cpu_only".into(),
            vram_gb: 0.0,
            ram_gb: 1.0,
            has_nvme_ssd: false,
            mem_bw_gbps: 40.0,
            unified_memory: false,
        };
        assert!(autotune_for_hardware_with_catalog(&tiny_hw, &[]).is_none());

        let plan = autotune_for_hardware(&tiny_hw).expect("returns honest warning plan");
        assert!(!plan.placement.oom_safe);
        assert!(plan.plain_language_summary.contains("OOM WARNING"));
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
            unified_memory: false,
        };
        let p = plan_moe_placement(&qwen4, "Q4_K_M", "q8_0", 8192, &hw);
        assert!(p.is_moe);
        assert_eq!(p.mode, "moe_active_vram_inactive_ram");
        assert!(p.oom_safe);
        assert!(p.gpu_layers_gb > 0.0 && p.ram_offload_gb > 0.0);
    }

    #[test]
    fn simulated_bench_is_strictly_labeled_estimated_without_provenance() {
        let rep = run_simulated_three_prompt_bench("flint-7b", "llamacpp_cuda", |_prompt| (32, 1.5));
        assert_eq!(rep.samples.len(), 3);
        assert_eq!(rep.metric_source, BenchmarkSource::Estimated);
        assert!(rep.provenance.is_none());
        assert!(rep
            .samples
            .iter()
            .all(|s| s.metric_source == BenchmarkSource::Estimated));
    }

    #[tokio::test]
    async fn live_bench_measures_real_local_http_engine_with_provenance() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = crate::providers::model_origin::tests::accept_chat(&listener).await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"completion_tokens":24}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        // Non-loopback and userinfo SSRF bypasses are rejected
        assert!(
            run_live_three_prompt_bench("https://api.example.com/v1", "m", "llamacpp_cuda")
                .await
                .is_err()
        );
        assert!(
            run_live_three_prompt_bench("http://127.0.0.1@evil.com/v1", "m", "llamacpp_cuda")
                .await
                .is_err()
        );

        let endpoint = format!("http://{}/v1", addr);
        let rep = run_live_three_prompt_bench(&endpoint, "flint-7b", "llamacpp_cuda")
            .await
            .expect("live bench succeeds");
        server.await.unwrap();

        assert_eq!(rep.samples.len(), 3);
        assert_eq!(rep.metric_source, BenchmarkSource::Measured);
        assert!(rep.avg_ttft_ms.is_none());
        assert!(rep.samples.iter().all(|s| s.ttft_ms.is_none()));
        let prov = rep.provenance.expect("provenance recorded");
        assert!(prov.usage_reported_by_engine);
        assert_eq!(prov.http_statuses, vec![200, 200, 200]);
        assert!(!prov.streamed);
        assert_eq!(prov.prompt_count, 3);
    }

    #[tokio::test]
    async fn live_bench_sends_no_prompt_to_a_model_that_runs_elsewhere() {
        use crate::providers::model_origin::tests::{engine, Reply};
        let remote = r#"{"remote_model":"m","remote_host":"https://cloud.invalid"}"#;
        // Whatever the caller calls the engine, a forwarded model is refused.
        for label in ["ollama", "llamacpp_cuda", "Ollama", ""] {
            let mock = engine(move |_, _| Reply::json(200, remote)).await;
            let err = run_live_three_prompt_bench(&mock.v1(), "m", label).await.unwrap_err();
            assert_eq!(err, crate::providers::model_origin::FORWARDED, "{label}");
            assert_eq!(mock.chats(), 0, "{label}");
        }
        // A cloud name is refused too, before the model route is asked.
        let mock = engine(|_, _| Reply::json(200, r#"{"version":"0.1"}"#)).await;
        assert!(run_live_three_prompt_bench(&mock.v1(), "m:cloud", "llamacpp").await.is_err());
        assert_eq!(mock.chats(), 0);
        assert_eq!(mock.requests().len(), 1);
        // A path that isn't a plain model API gets no request at all.
        for path in ["/api/codex/v1", "/API/Codex/v1", "/%61pi/codex/v1", "//api//codex/v1", "/x/../api/codex/v1", "/ollama/api/codex/v1"] {
            let mock = engine(|_, _| Reply::json(200, "{}")).await;
            let base = format!("{}{path}", mock.v1().trim_end_matches("/v1"));
            let err = run_live_three_prompt_bench(&base, "m", "llamacpp").await.unwrap_err();
            assert_eq!(err, crate::providers::model_origin::UNCHECKED, "{path}");
            assert!(mock.requests().is_empty(), "{path}");
        }
    }
}
