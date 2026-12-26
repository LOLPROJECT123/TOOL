use super::{round2, GpuDevice, MemoryInfo};
use serde::{Deserialize, Serialize};

/// The memory a team of local models may use before their turns are queued.
/// Saved answers with more fields than this still read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeBudget {
    /// An estimate from what the scan read. 0 when neither the card's nor the
    /// computer's memory could be read.
    pub usable_compute_gb: f64,
}

/// Deterministic KV bytes per value (q8_0 = 8.5 bits = 1.0625 B, q4_0 = 4.5 bits = 0.5625 B, f16 = 2.0 B)
pub fn kv_bytes_per_elem(kv_type: &str) -> f64 {
    match kv_type {
        "q8_0" | "fp8" => 1.0625,
        "q4_0" => 0.5625,
        _ => 2.0,
    }
}

/// From the first card whose size was read, else from the computer's memory.
pub fn compute_budget(mem: &MemoryInfo, gpus: &[GpuDevice]) -> ComputeBudget {
    let usable_compute_gb = match gpus.first().filter(|g| g.vram_total_gb > 0.0) {
        Some(gpu) => round2(gpu.vram_free_gb.max(gpu.vram_total_gb * 0.85) * 0.92),
        None => mem.usable_for_models_gb,
    };
    ComputeBudget { usable_compute_gb }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_bytes_match_the_spec_anchor() {
        // 8B, 32 layers, 8 KV heads of 128: f16 at 8k is about 1.0 GiB.
        let gib = |kv: &str| 2.0 * 32.0 * 8.0 * 128.0 * 8192.0 * kv_bytes_per_elem(kv) / (1u64 << 30) as f64;
        assert!((gib("f16") - 1.0).abs() < 0.05);
        assert!(gib("q8_0") < gib("f16") * 0.6);
    }

    fn memory(usable_for_models_gb: f64) -> MemoryInfo {
        MemoryInfo {
            total_gb: 16.0,
            available_gb: 8.0,
            swap_total_gb: 0.0,
            swap_used_gb: 0.0,
            unified_memory: false,
            usable_for_models_gb,
        }
    }

    fn card(vram_total_gb: f64) -> GpuDevice {
        GpuDevice {
            vendor: "NVIDIA".into(),
            name: "card".into(),
            vram_total_gb,
            vram_free_gb: 0.0,
            vram_free_known: false,
            unified: false,
            driver_version: None,
        }
    }

    #[test]
    fn a_card_of_unknown_size_is_not_given_a_size() {
        let mem = memory(9.0);
        assert_eq!(compute_budget(&mem, &[card(0.0)]).usable_compute_gb, 9.0);
        assert_eq!(compute_budget(&mem, &[]).usable_compute_gb, 9.0);
        assert_eq!(compute_budget(&memory(0.0), &[card(0.0)]).usable_compute_gb, 0.0);
        assert_eq!(compute_budget(&mem, &[card(10.0)]).usable_compute_gb, 7.82);
    }
}
