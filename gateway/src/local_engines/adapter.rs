//! Engine adapter trait + llama.cpp + honest capability/health/ctx probe
//! + takt-inspired admission/why-waiting + effective parameter logging (issue #29,
//! clean-room implementation; zero AGPL code copied).

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Honest capability state: never hardcode `true` when an engine has not been probed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    VerifiedTrue,
    VerifiedFalse,
    Unprobed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityMatrix {
    pub tool_calling: CapabilityState,
    pub structured_output: CapabilityState,
    pub vision: CapabilityState,
    pub speculative_decoding: CapabilityState,
    pub streaming: CapabilityState,
}

impl CapabilityMatrix {
    pub fn unprobed() -> Self {
        Self {
            tool_calling: CapabilityState::Unprobed,
            structured_output: CapabilityState::Unprobed,
            vision: CapabilityState::Unprobed,
            speculative_decoding: CapabilityState::Unprobed,
            streaming: CapabilityState::Unprobed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineAvailability {
    /// HTTP `/health` or `/v1/models` probe succeeded on a live endpoint.
    RunningHealthy,
    /// Binary exists AND `--version` executed cleanly, but no live server is responding yet.
    BinaryExecutable,
    NotInstalled,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineProbeResult {
    pub engine_id: String,
    pub availability: EngineAvailability,
    pub binary_path: Option<String>,
    pub binary_version: Option<String>,
    /// Populated ONLY when a live HTTP health/models probe actually succeeded (never fabricated).
    pub proxy_base_url: Option<String>,
    /// Model's declared max context length (e.g. from model metadata), if probed.
    pub declared_ctx: Option<usize>,
    /// Actually loaded runtime context window (e.g. llama-server `/props` `n_ctx`), if probed.
    pub loaded_ctx: Option<usize>,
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

pub trait EngineAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn probe(&self) -> EngineProbeResult;
    fn build_spawn_args(
        &self,
        model_path: &str,
        port: u16,
        ctx: usize,
        tiering: &TieringPolicy,
    ) -> Result<Vec<String>>;
}

/// Execute `<bin> --version` with `env_clear()` to verify the binary actually runs
/// (never claims available just because a file exists).
fn probe_binary_version(bin: &str) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        cmd.env("SystemRoot", &sys_root);
        cmd.env("PATH", format!(r"{}\System32;{}", sys_root, sys_root));
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .next()
        .or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                Some("ok")
            } else {
                None
            }
        })
        .unwrap_or("ok")
        .trim()
        .chars()
        .take(120)
        .collect::<String>();
    Some(line)
}

/// Probe a live loopback OpenAI-compatible / llama-server endpoint for real health,
/// `loaded_ctx` (via `/props`), and `declared_ctx` (via `/v1/models`).
/// Blocks non-loopback hosts, userinfo SSRF bypasses, and HTTP redirects.
pub async fn probe_live_http_engine(engine_id: &str, base_url: &str) -> Result<EngineProbeResult> {
    let parsed = reqwest::Url::parse(base_url.trim())
        .map_err(|e| anyhow!("Invalid engine endpoint URL: {}", e))?;
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    {
        return Err(anyhow!(
            "Live engine probe only allows local loopback http:// endpoints without userinfo."
        ));
    }
    crate::providers::validate_endpoint(engine_id, base_url, true)?;
    let base = base_url.trim_end_matches('/');
    let root = base.strip_suffix("/v1").unwrap_or(base);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let mut loaded_ctx: Option<usize> = None;
    let mut declared_ctx: Option<usize> = None;
    let mut healthy = false;

    if let Ok(r) = client.get(format!("{}/props", root)).send().await {
        if r.status().is_success() {
            healthy = true;
            if let Ok(v) = r.json::<serde_json::Value>().await {
                loaded_ctx = v["default_generation_settings"]["n_ctx"]
                    .as_u64()
                    .map(|n| n as usize);
                declared_ctx = v["n_ctx_train"].as_u64().map(|n| n as usize);
            }
        }
    }

    if let Ok(r) = client.get(format!("{}/v1/models", root)).send().await {
        if r.status().is_success() {
            healthy = true;
            if declared_ctx.is_none() {
                if let Ok(v) = r.json::<serde_json::Value>().await {
                    declared_ctx = v["data"][0]["meta"]["n_ctx_train"]
                        .as_u64()
                        .or_else(|| v["data"][0]["context_length"].as_u64())
                        .map(|n| n as usize);
                }
            }
        }
    }

    if !healthy {
        return Err(anyhow!("Engine endpoint '{}' did not respond healthy on /props or /v1/models.", base_url));
    }

    Ok(EngineProbeResult {
        engine_id: engine_id.to_string(),
        availability: EngineAvailability::RunningHealthy,
        binary_path: None,
        binary_version: None,
        proxy_base_url: Some(format!("{}/v1", root)),
        declared_ctx,
        loaded_ctx,
        capabilities: CapabilityMatrix {
            tool_calling: CapabilityState::Unprobed,
            structured_output: CapabilityState::Unprobed,
            vision: CapabilityState::Unprobed,
            speculative_decoding: CapabilityState::Unprobed,
            streaming: CapabilityState::Unprobed,
        },
        notes: format!(
            "Live HTTP probe healthy on {} (loaded_ctx={:?}, declared_ctx={:?}).",
            root, loaded_ctx, declared_ctx
        ),
    })
}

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
        let version = bin.as_deref().and_then(probe_binary_version);
        let availability = if version.is_some() {
            EngineAvailability::BinaryExecutable
        } else {
            EngineAvailability::NotInstalled
        };
        EngineProbeResult {
            engine_id: self.id().into(),
            availability: availability.clone(),
            binary_path: if version.is_some() { bin } else { None },
            binary_version: version,
            proxy_base_url: None, // Never fabricate a proxy URL until a live server is probed!
            declared_ctx: None,
            loaded_ctx: None,
            capabilities: CapabilityMatrix::unprobed(),
            notes: if availability == EngineAvailability::BinaryExecutable {
                "llama-server binary verified executable (--version); capabilities & loaded_ctx remain unprobed until server starts.".into()
            } else {
                "llama-server not installed or not executable in PATH (graceful absence).".into()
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

pub struct RapidMlxAdapter;

impl EngineAdapter for RapidMlxAdapter {
    fn id(&self) -> &'static str {
        "rapid_mlx"
    }

    fn probe(&self) -> EngineProbeResult {
        #[cfg(target_os = "macos")]
        let (availability, bin, version) = {
            let p = find_in_path("mlx_lm.server").or_else(|| find_in_path("rapid-mlx"));
            let v = p.as_deref().and_then(probe_binary_version);
            if v.is_some() {
                (EngineAvailability::BinaryExecutable, p, v)
            } else {
                (EngineAvailability::NotInstalled, None, None)
            }
        };
        #[cfg(not(target_os = "macos"))]
        let (availability, bin, version) = (EngineAvailability::UnsupportedPlatform, None, None);

        EngineProbeResult {
            engine_id: self.id().into(),
            availability,
            binary_path: bin,
            binary_version: version,
            proxy_base_url: None,
            declared_ctx: None,
            loaded_ctx: None,
            capabilities: CapabilityMatrix::unprobed(),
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

pub struct UzuAdapter;

impl EngineAdapter for UzuAdapter {
    fn id(&self) -> &'static str {
        "uzu"
    }

    fn probe(&self) -> EngineProbeResult {
        let bin = find_in_path("uzu").or_else(|| find_in_path("uzu.exe"));
        let version = bin.as_deref().and_then(probe_binary_version);
        let availability = if version.is_some() {
            EngineAvailability::BinaryExecutable
        } else {
            EngineAvailability::NotInstalled
        };
        EngineProbeResult {
            engine_id: self.id().into(),
            availability,
            binary_path: if version.is_some() { bin } else { None },
            binary_version: version,
            proxy_base_url: None,
            declared_ctx: None,
            loaded_ctx: None,
            capabilities: CapabilityMatrix::unprobed(),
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

pub struct StrataAdapter;

impl EngineAdapter for StrataAdapter {
    fn id(&self) -> &'static str {
        "strata"
    }

    fn probe(&self) -> EngineProbeResult {
        let bin = find_in_path("strata").or_else(|| find_in_path("strata.exe"));
        let version = bin.as_deref().and_then(probe_binary_version);
        let availability = if version.is_some() {
            EngineAvailability::BinaryExecutable
        } else {
            EngineAvailability::NotInstalled
        };
        EngineProbeResult {
            engine_id: self.id().into(),
            availability,
            binary_path: if version.is_some() { bin } else { None },
            binary_version: version,
            proxy_base_url: None,
            declared_ctx: None,
            loaded_ctx: None,
            capabilities: CapabilityMatrix::unprobed(),
            notes: "Optional Strata local inference engine; graceful absence when not installed.".into(),
        }
    }

    fn build_spawn_args(
        &self,
        model_path: &str,
        port: u16,
        ctx: usize,
        _tiering: &TieringPolicy,
    ) -> Result<Vec<String>> {
        if model_path.trim().is_empty() {
            return Err(anyhow!("model_path cannot be empty"));
        }
        Ok(vec![
            "serve".into(),
            "--model".into(),
            model_path.into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
            "--ctx-size".into(),
            ctx.to_string(),
        ])
    }
}

pub struct HermesAdapter;

impl EngineAdapter for HermesAdapter {
    fn id(&self) -> &'static str {
        "hermes"
    }

    fn probe(&self) -> EngineProbeResult {
        let bin = find_in_path("hermes").or_else(|| find_in_path("hermes.exe"));
        let version = bin.as_deref().and_then(probe_binary_version);
        let availability = if version.is_some() {
            EngineAvailability::BinaryExecutable
        } else {
            EngineAvailability::NotInstalled
        };
        EngineProbeResult {
            engine_id: self.id().into(),
            availability,
            binary_path: if version.is_some() { bin } else { None },
            binary_version: version,
            proxy_base_url: None,
            declared_ctx: None,
            loaded_ctx: None,
            capabilities: CapabilityMatrix::unprobed(),
            notes: "Optional Hermes local engine probe; graceful absence when not installed.".into(),
        }
    }

    fn build_spawn_args(
        &self,
        model_path: &str,
        port: u16,
        ctx: usize,
        _tiering: &TieringPolicy,
    ) -> Result<Vec<String>> {
        if model_path.trim().is_empty() {
            return Err(anyhow!("model_path cannot be empty"));
        }
        Ok(vec![
            "serve".into(),
            "--model".into(),
            model_path.into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
            "--ctx-size".into(),
            ctx.to_string(),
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

/// Takt-inspired VRAM & RAM spillover admission controller with exact non-negative,
/// non-double-counted accounting and explicit `why_waiting` diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AdmissionDecision {
    Admitted {
        lease_id: String,
        placement: String, // full_gpu | tiered_gpu_ram
        reserved_vram_gb: f64,
        reserved_ram_gb: f64,
    },
    Waiting {
        why_waiting: String,
        needed_vram_gb: f64,
        free_vram_gb: f64,
        active_leases: usize,
    },
    Rejected {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy)]
struct LeaseReservation {
    vram_gb: f64,
    ram_gb: f64,
}

#[derive(Clone)]
pub struct AdmissionController {
    total_vram_gb: f64,
    max_concurrent: usize,
    leases: Arc<Mutex<HashMap<String, LeaseReservation>>>,
}

impl AdmissionController {
    pub fn new(total_vram_gb: f64, max_concurrent: usize) -> Self {
        Self {
            total_vram_gb: if total_vram_gb.is_finite() {
                total_vram_gb.max(0.0)
            } else {
                0.0
            },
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
        if lease_id.trim().is_empty() {
            return AdmissionDecision::Rejected {
                reason: "lease_id cannot be empty.".into(),
            };
        }
        if !needed_vram_gb.is_finite() || needed_vram_gb <= 0.0 {
            return AdmissionDecision::Rejected {
                reason: format!("needed_vram_gb must be positive and finite (got {}).", needed_vram_gb),
            };
        }

        let mut map = self.leases.lock().unwrap();
        if map.contains_key(lease_id) {
            return AdmissionDecision::Rejected {
                reason: format!("Duplicate active lease_id '{}'; release before re-admitting.", lease_id),
            };
        }

        let used_vram: f64 = map.values().map(|l| l.vram_gb).sum();
        let used_ram: f64 = map.values().map(|l| l.ram_gb).sum();
        let free_vram = (self.total_vram_gb - used_vram).max(0.0);

        if map.len() >= self.max_concurrent {
            return AdmissionDecision::Waiting {
                why_waiting: format!(
                    "All {} active engine slots are busy; waiting for an in-flight model lease to release.",
                    self.max_concurrent
                ),
                needed_vram_gb,
                free_vram_gb: free_vram,
                active_leases: map.len(),
            };
        }

        if needed_vram_gb <= free_vram {
            map.insert(
                lease_id.to_string(),
                LeaseReservation {
                    vram_gb: needed_vram_gb,
                    ram_gb: 0.0,
                },
            );
            return AdmissionDecision::Admitted {
                lease_id: lease_id.to_string(),
                placement: "full_gpu".into(),
                reserved_vram_gb: needed_vram_gb,
                reserved_ram_gb: 0.0,
            };
        }

        if tiering.enabled
            && tiering.gpu_budget_gb.is_finite()
            && tiering.gpu_budget_gb >= 0.0
            && tiering.ram_spill_gb.is_finite()
            && tiering.ram_spill_gb >= 0.0
        {
            // Respect BOTH free VRAM and explicit tiering.gpu_budget_gb, AND track remaining RAM spill budget
            let gpu_part = free_vram.min(tiering.gpu_budget_gb);
            let free_ram_spill = (tiering.ram_spill_gb - used_ram).max(0.0);
            let ram_needed = (needed_vram_gb - gpu_part).max(0.0);
            if ram_needed <= free_ram_spill {
                map.insert(
                    lease_id.to_string(),
                    LeaseReservation {
                        vram_gb: gpu_part,
                        ram_gb: ram_needed,
                    },
                );
                return AdmissionDecision::Admitted {
                    lease_id: lease_id.to_string(),
                    placement: "tiered_gpu_ram".into(),
                    reserved_vram_gb: gpu_part,
                    reserved_ram_gb: ram_needed,
                };
            }
        }

        AdmissionDecision::Waiting {
            why_waiting: format!(
                "Insufficient free VRAM: needs {:.2} GB but only {:.2} GB of {:.2} GB is free ({} active leases; tiering {}).",
                needed_vram_gb,
                free_vram,
                self.total_vram_gb,
                map.len(),
                if tiering.enabled { "enabled" } else { "off" }
            ),
            needed_vram_gb,
            free_vram_gb: free_vram,
            active_leases: map.len(),
        }
    }

    pub fn release(&self, lease_id: &str) {
        self.leases.lock().unwrap().remove(lease_id);
    }
}

pub fn probe_all_engines() -> Vec<EngineProbeResult> {
    let adapters: Vec<Box<dyn EngineAdapter>> = vec![
        Box::new(LlamaCppAdapter::default()),
        Box::new(RapidMlxAdapter),
        Box::new(UzuAdapter),
        Box::new(StrataAdapter),
        Box::new(HermesAdapter),
    ];
    adapters.into_iter().map(|a| a.probe()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_http_probe_reads_loaded_vs_declared_ctx_and_never_fabricates_proxy_url() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Static probe without running server must NEVER fabricate proxy_base_url or hardcoded capabilities
        let probed = probe_all_engines();
        for p in &probed {
            assert!(p.proxy_base_url.is_none(), "static probe fabricated proxy_base_url for {}", p.engine_id);
            assert_eq!(p.capabilities.tool_calling, CapabilityState::Unprobed);
            assert_eq!(p.capabilities.vision, CapabilityState::Unprobed);
        }

        // Mock real llama-server /props + /v1/models on 127.0.0.1:0
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.starts_with("GET /props") {
                        r#"{"default_generation_settings":{"n_ctx":8192},"n_ctx_train":131072}"#
                    } else {
                        r#"{"data":[{"id":"qwen3-8b","context_length":131072}]}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let live = probe_live_http_engine("llamacpp", &format!("http://{}", addr))
            .await
            .unwrap();
        assert_eq!(live.availability, EngineAvailability::RunningHealthy);
        assert_eq!(live.loaded_ctx, Some(8192));
        assert_eq!(live.declared_ctx, Some(131072));
        assert_eq!(live.proxy_base_url.as_deref(), Some(format!("http://{}/v1", addr).as_str()));
        assert_eq!(live.capabilities.streaming, CapabilityState::Unprobed);
        assert_eq!(live.capabilities.vision, CapabilityState::Unprobed);
        assert!(probe_live_http_engine("llamacpp", "http://127.0.0.1@evil.com").await.is_err());
        assert!(probe_all_engines().iter().any(|e| e.engine_id == "strata"));
        assert!(probe_all_engines().iter().any(|e| e.engine_id == "hermes"));
    }

    #[test]
    fn admission_rejects_negative_vram_duplicates_and_respects_gpu_budget_and_ram_spill() {
        let ctrl = AdmissionController::new(16.0, 3);
        let off = TieringPolicy::default();

        // Negative / zero / NaN VRAM rejected
        assert!(matches!(ctrl.try_admit("bad1", -5.0, &off), AdmissionDecision::Rejected { .. }));
        assert!(matches!(ctrl.try_admit("bad2", 0.0, &off), AdmissionDecision::Rejected { .. }));
        assert!(matches!(ctrl.try_admit("bad3", f64::NAN, &off), AdmissionDecision::Rejected { .. }));

        // Admit lease_1 (10 GB)
        let d1 = ctrl.try_admit("lease_1", 10.0, &off);
        assert!(matches!(d1, AdmissionDecision::Admitted { reserved_vram_gb, .. } if reserved_vram_gb == 10.0));

        // Duplicate lease_id rejected (prevents double-count / overwrite)
        assert!(matches!(ctrl.try_admit("lease_1", 2.0, &off), AdmissionDecision::Rejected { .. }));

        // Tiering respects gpu_budget_gb = 4.0 (not 6.0 free) and accounts for RAM spill (6.0 GB)
        let tiered = TieringPolicy {
            enabled: true,
            gpu_budget_gb: 4.0,
            ram_spill_gb: 8.0,
            nvme_spill_gb: 0.0,
        };
        let d2 = ctrl.try_admit("lease_2", 10.0, &tiered);
        match d2 {
            AdmissionDecision::Admitted { placement, reserved_vram_gb, reserved_ram_gb, .. } => {
                assert_eq!(placement, "tiered_gpu_ram");
                assert_eq!(reserved_vram_gb, 4.0);
                assert_eq!(reserved_ram_gb, 6.0);
            }
            other => panic!("expected tiered Admitted, got {:?}", other),
        }

        // Remaining RAM spill is only 2.0 GB, remaining VRAM is 2.0 GB -> 5.0 GB request must Wait!
        let d3 = ctrl.try_admit("lease_3", 5.0, &tiered);
        assert!(matches!(d3, AdmissionDecision::Waiting { .. }));
    }

    #[test]
    fn effective_params_clamps_and_logs_honestly() {
        let p = EffectiveGenParams::resolve_and_log("llamacpp", "qwen3-8b", 3.5, 0.95, 2048, 8192);
        assert_eq!(p.requested_temperature, 3.5);
        assert_eq!(p.effective_temperature, 2.0);
        assert!(p.clamped_reason.is_some());
    }
}
