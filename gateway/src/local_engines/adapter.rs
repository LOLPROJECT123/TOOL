//! Engine adapter trait + llama.cpp + capability probe + takt-inspired admission/why-waiting
//! + effective parameter logging (issue #29, ideas only — zero AGPL code copied).

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityMatrix {
    pub tool_calling: bool,
    pub structured_output: bool,
    pub vision: bool,
    pub speculative_decoding: bool,
    pub streaming: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineAvailability {
    Available,
    NotInstalled,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineProbeResult {
    pub engine_id: String,
    pub availability: EngineAvailability,
    pub binary_path: Option<String>,
    pub proxy_base_url: Option<String>,
    pub capabilities: CapabilityMatrix,
    pub notes: String,
}

/// Opt-in memory tiering policy (Strata/Atomic GPU + RAM + NVMe spillover; default-off).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TieringPolicy {
    pub enabled: bool,
    pub gpu_budget_gb: f64,
    pub ram_spill_gb: f64,
    pub nvme_spill_gb: f64,
}

impl Default for TieringPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            gpu_budget_gb: 0.0,
            ram_spill_gb: 0.0,
            nvme_spill_gb: 0.0,
        }
    }
}

/// Effective generation parameters logged per call (leaderboard transparency amendment).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EffectiveGenParams {
    pub engine_id: String,
    pub model_id: String,
    pub requested_temperature: f32,
    pub effective_temperature: f32,
    pub top_p: f32,
    pub max_tokens: u32,
    pub context_tokens: usize,
    pub clamped_reason: Option<String>,
}

impl EffectiveGenParams {
    /// Normalize/clamp generation params and emit a structured, secret-free tracing record.
    pub fn resolve_and_log(
        engine_id: &str,
        model_id: &str,
        requested_temperature: f32,
        top_p: f32,
        max_tokens: u32,
        context_tokens: usize,
    ) -> Self {
        let effective_temperature = requested_temperature.clamp(0.0, 2.0);
        let clamped_reason = if (effective_temperature - requested_temperature).abs() > f32::EPSILON {
            Some(format!(
                "clamped temperature from {} to {}",
                requested_temperature, effective_temperature
            ))
        } else {
            None
        };
        let params = Self {
            engine_id: engine_id.to_string(),
            model_id: model_id.to_string(),
            requested_temperature,
            effective_temperature,
            top_p: top_p.clamp(0.01, 1.0),
            max_tokens,
            context_tokens,
            clamped_reason,
        };
        tracing::info!(
            engine = %params.engine_id,
            model = %params.model_id,
            req_temp = params.requested_temperature,
            eff_temp = params.effective_temperature,
            top_p = params.top_p,
            max_tokens = params.max_tokens,
            ctx = params.context_tokens,
            "engine_effective_params"
        );
        params
    }
}

/// Core trait implemented by every local inference engine adapter.
pub trait EngineAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn probe(&self) -> EngineProbeResult;
    fn build_spawn_args(&self, model_path: &str, port: u16, ctx: usize, tiering: &TieringPolicy) -> Result<Vec<String>>;
    fn proxy_url(&self, port: u16) -> String {
        format!("http://127.0.0.1:{}/v1", port)
    }
}

/// Primary cross-platform `llama-server` (llama.cpp) adapter.
pub struct LlamaCppAdapter {
    pub binary_override: Option<String>,
}

impl Default for LlamaCppAdapter {
    fn default() -> Self {
        Self { binary_override: None }
    }
}

impl EngineAdapter for LlamaCppAdapter {
    fn id(&self) -> &'static str {
        "llamacpp"
    }

    fn probe(&self) -> EngineProbeResult {
        let bin = self
            .binary_override
            .clone()
            .or_else(|| find_in_path("llama-server"))
            .or_else(|| find_in_path("llama-server.exe"));
        let availability = if bin.is_some() {
            EngineAvailability::Available
        } else {
            EngineAvailability::NotInstalled
        };
        EngineProbeResult {
            engine_id: self.id().into(),
            availability: availability.clone(),
            binary_path: bin,
            proxy_base_url: if availability == EngineAvailability::Available {
                Some(self.proxy_url(8080))
            } else {
                None
            },
            capabilities: CapabilityMatrix {
                tool_calling: true,
                structured_output: true,
                vision: true,
                speculative_decoding: true,
                streaming: true,
            },
            notes: if availability == EngineAvailability::Available {
                "llama-server detected; supports OpenAI-compatible SSE streaming, grammar/JSON structured output, and speculative decoding.".into()
            } else {
                "llama-server not found in PATH (graceful absence).".into()
            },
        }
    }

    fn build_spawn_args(
        &self,
        model_path: &str,
        port: u16,
        ctx: usize,
        tiering: &TieringPolicy,
    ) -> Result<Vec<String>> {
        if model_path.trim().is_empty() {
            return Err(anyhow!("model_path cannot be empty"));
        }
        let mut args = vec![
            "--model".into(),
            model_path.into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
            "--ctx-size".into(),
            ctx.to_string(),
            "--jinja".into(),
        ];
        if tiering.enabled && tiering.ram_spill_gb > 0.0 {
            args.push("--mmap".into());
        }
        Ok(args)
    }
}

/// Optional macOS Apple Silicon adapter (`rapid-mlx`); degrades gracefully on non-macOS hosts.
pub struct RapidMlxAdapter;

impl EngineAdapter for RapidMlxAdapter {
    fn id(&self) -> &'static str {
        "rapid_mlx"
    }

    fn probe(&self) -> EngineProbeResult {
        #[cfg(target_os = "macos")]
        let (availability, bin) = match find_in_path("mlx_lm.server").or_else(|| find_in_path("rapid-mlx")) {
            Some(p) => (EngineAvailability::Available, Some(p)),
            None => (EngineAvailability::NotInstalled, None),
        };
        #[cfg(not(target_os = "macos"))]
        let (availability, bin) = (EngineAvailability::UnsupportedPlatform, None);

        EngineProbeResult {
            engine_id: self.id().into(),
            availability,
            binary_path: bin,
            proxy_base_url: None,
            capabilities: CapabilityMatrix {
                tool_calling: true,
                structured_output: true,
                vision: false,
                speculative_decoding: true,
                streaming: true,
            },
            notes: "Optional macOS Metal/MLX backend; graceful absence on non-macOS or when uninstalled.".into(),
        }
    }

    fn build_spawn_args(
        &self,
        model_path: &str,
        port: u16,
        _ctx: usize,
        _tiering: &TieringPolicy,
    ) -> Result<Vec<String>> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (model_path, port);
            return Err(anyhow!("rapid_mlx is only supported on macOS Apple Silicon."));
        }
        #[cfg(target_os = "macos")]
        Ok(vec![
            "--model".into(),
            model_path.into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
        ])
    }
}

/// Optional `uzu` local runtime adapter; degrades gracefully when not installed.
pub struct UzuAdapter;

impl EngineAdapter for UzuAdapter {
    fn id(&self) -> &'static str {
        "uzu"
    }

    fn probe(&self) -> EngineProbeResult {
        let bin = find_in_path("uzu").or_else(|| find_in_path("uzu.exe"));
        let availability = if bin.is_some() {
            EngineAvailability::Available
        } else {
            EngineAvailability::NotInstalled
        };
        EngineProbeResult {
            engine_id: self.id().into(),
            availability,
            binary_path: bin,
            proxy_base_url: None,
            capabilities: CapabilityMatrix {
                tool_calling: false,
                structured_output: true,
                vision: false,
                speculative_decoding: false,
                streaming: true,
            },
            notes: "Optional uzu engine; graceful absence when not installed.".into(),
        }
    }

    fn build_spawn_args(
        &self,
        model_path: &str,
        port: u16,
        _ctx: usize,
        _tiering: &TieringPolicy,
    ) -> Result<Vec<String>> {
        Ok(vec![
            "serve".into(),
            "--model".into(),
            model_path.into(),
            "--port".into(),
            port.to_string(),
        ])
    }
}

fn find_in_path(bin: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

/// Takt-inspired VRAM admission & placement controller with explicit `why_waiting` diagnostics
/// (clean-room implementation; zero AGPL code copied).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AdmissionDecision {
    Admitted {
        lease_id: String,
        placement: String, // full_gpu | tiered_gpu_ram
        reserved_vram_gb: f64,
    },
    Waiting {
        why_waiting: String,
        needed_vram_gb: f64,
        free_vram_gb: f64,
        active_leases: usize,
    },
}

#[derive(Clone)]
pub struct AdmissionController {
    total_vram_gb: f64,
    max_concurrent: usize,
    leases: Arc<Mutex<HashMap<String, f64>>>,
}

impl AdmissionController {
    pub fn new(total_vram_gb: f64, max_concurrent: usize) -> Self {
        Self {
            total_vram_gb: total_vram_gb.max(0.0),
            max_concurrent: max_concurrent.max(1),
            leases: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn try_admit(
        &self,
        lease_id: &str,
        needed_vram_gb: f64,
        tiering: &TieringPolicy,
    ) -> AdmissionDecision {
        let mut map = self.leases.lock().unwrap();
        let used: f64 = map.values().sum();
        let free = (self.total_vram_gb - used).max(0.0);

        if map.len() >= self.max_concurrent {
            return AdmissionDecision::Waiting {
                why_waiting: format!(
                    "All {} active engine slots are busy; waiting for an in-flight model lease to release.",
                    self.max_concurrent
                ),
                needed_vram_gb,
                free_vram_gb: free,
                active_leases: map.len(),
            };
        }

        if needed_vram_gb <= free {
            map.insert(lease_id.to_string(), needed_vram_gb);
            return AdmissionDecision::Admitted {
                lease_id: lease_id.to_string(),
                placement: "full_gpu".into(),
                reserved_vram_gb: needed_vram_gb,
            };
        }

        if tiering.enabled && needed_vram_gb <= free + tiering.ram_spill_gb {
            let gpu_part = free.min(tiering.gpu_budget_gb.max(free));
            map.insert(lease_id.to_string(), gpu_part);
            return AdmissionDecision::Admitted {
                lease_id: lease_id.to_string(),
                placement: "tiered_gpu_ram".into(),
                reserved_vram_gb: gpu_part,
            };
        }

        AdmissionDecision::Waiting {
            why_waiting: format!(
                "Insufficient free VRAM: needs {:.2} GB but only {:.2} GB of {:.2} GB is free ({} active leases; tiering {}).",
                needed_vram_gb,
                free,
                self.total_vram_gb,
                map.len(),
                if tiering.enabled { "enabled" } else { "off" }
            ),
            needed_vram_gb,
            free_vram_gb: free,
            active_leases: map.len(),
        }
    }

    pub fn release(&self, lease_id: &str) {
        self.leases.lock().unwrap().remove(lease_id);
    }
}

/// Probe all registered local engines cleanly, never panicking when optional engines are absent.
pub fn probe_all_engines() -> Vec<EngineProbeResult> {
    let adapters: Vec<Box<dyn EngineAdapter>> = vec![
        Box::new(LlamaCppAdapter::default()),
        Box::new(RapidMlxAdapter),
        Box::new(UzuAdapter),
    ];
    adapters.into_iter().map(|a| a.probe()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockAvailableAdapter;
    impl EngineAdapter for MockAvailableAdapter {
        fn id(&self) -> &'static str {
            "mock_engine"
        }
        fn probe(&self) -> EngineProbeResult {
            EngineProbeResult {
                engine_id: "mock_engine".into(),
                availability: EngineAvailability::Available,
                binary_path: Some("/mock/llama-server".into()),
                proxy_base_url: Some(self.proxy_url(8080)),
                capabilities: CapabilityMatrix {
                    tool_calling: true,
                    structured_output: true,
                    vision: true,
                    speculative_decoding: true,
                    streaming: true,
                },
                notes: "conformance mock".into(),
            }
        }
        fn build_spawn_args(&self, model_path: &str, port: u16, ctx: usize, _t: &TieringPolicy) -> Result<Vec<String>> {
            Ok(vec!["--model".into(), model_path.into(), "--port".into(), port.to_string(), "--ctx".into(), ctx.to_string()])
        }
    }

    #[test]
    fn engine_conformance_mock_and_graceful_absence() {
        let mock = MockAvailableAdapter;
        let p = mock.probe();
        assert_eq!(p.availability, EngineAvailability::Available);
        assert!(p.capabilities.tool_calling && p.capabilities.structured_output && p.capabilities.streaming);
        assert_eq!(p.proxy_base_url.as_deref(), Some("http://127.0.0.1:8080/v1"));

        // Probing all real adapters degrades gracefully when optional engines are absent
        let probed = probe_all_engines();
        assert_eq!(probed.len(), 3);
        assert!(probed.iter().any(|r| r.engine_id == "llamacpp"));
        assert!(probed.iter().any(|r| r.engine_id == "rapid_mlx"));
        assert!(probed.iter().any(|r| r.engine_id == "uzu"));

        // llama.cpp spawn args bind loopback 127.0.0.1 only
        let llama = LlamaCppAdapter::default();
        let args = llama
            .build_spawn_args("model.gguf", 8081, 8192, &TieringPolicy::default())
            .unwrap();
        assert!(args.contains(&"127.0.0.1".to_string()));
        assert!(!args.contains(&"0.0.0.0".to_string()));
    }

    #[test]
    fn takt_admission_reports_why_waiting_and_supports_opt_in_tiering() {
        let ctrl = AdmissionController::new(16.0, 2);
        let off = TieringPolicy::default();

        let d1 = ctrl.try_admit("lease_1", 10.0, &off);
        assert!(matches!(d1, AdmissionDecision::Admitted { ref placement, .. } if placement == "full_gpu"));

        // Second model needs 10 GB but only 6 GB free -> Waiting with explicit why_waiting
        let d2 = ctrl.try_admit("lease_2", 10.0, &off);
        match d2 {
            AdmissionDecision::Waiting { why_waiting, needed_vram_gb, free_vram_gb, .. } => {
                assert!(why_waiting.contains("Insufficient free VRAM"));
                assert_eq!(needed_vram_gb, 10.0);
                assert_eq!(free_vram_gb, 6.0);
            }
            other => panic!("expected Waiting, got {:?}", other),
        }

        // Opt-in Strata/Atomic tiering allows GPU+RAM spillover
        let tiered = TieringPolicy {
            enabled: true,
            gpu_budget_gb: 6.0,
            ram_spill_gb: 8.0,
            nvme_spill_gb: 0.0,
        };
        let d3 = ctrl.try_admit("lease_2", 10.0, &tiered);
        assert!(matches!(d3, AdmissionDecision::Admitted { ref placement, .. } if placement == "tiered_gpu_ram"));

        ctrl.release("lease_1");
        ctrl.release("lease_2");
    }

    #[test]
    fn effective_params_clamps_and_logs_honestly() {
        let p = EffectiveGenParams::resolve_and_log("llamacpp", "qwen3-8b", 3.5, 0.95, 2048, 8192);
        assert_eq!(p.requested_temperature, 3.5);
        assert_eq!(p.effective_temperature, 2.0);
        assert!(p.clamped_reason.is_some());
    }
}
