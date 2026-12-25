pub mod autotuner;
pub mod fit;
#[cfg(test)]
pub(crate) mod probe_tests;

use crate::providers::model_origin;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use sysinfo::{Disks, System};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    High,
    Medium,
    Low,
    Unknown,
}

/// Every detected hardware/software capability carries value + provenance + confidence + timestamp.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityField<T> {
    pub value: T,
    pub source: String,
    pub confidence: Confidence,
    pub timestamp: String,
}

impl<T> CapabilityField<T> {
    pub fn new(value: T, source: impl Into<String>, confidence: Confidence) -> Self {
        Self {
            value,
            source: source.into(),
            confidence,
            timestamp: Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsInfo {
    pub family: String,   // windows | macos | linux
    pub name: String,     // e.g. Ubuntu 24.04, Windows 11, macOS 15
    pub version: String,
    pub kernel: String,
    pub arch: String,     // x86_64 | aarch64
    pub is_wsl2: bool,
    pub recommended_channel: String,
    pub topology_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuInfo {
    pub brand: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub simd_features: Vec<String>,
    pub recommended_decode_threads: usize,
    pub recommended_prefill_threads: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryInfo {
    pub total_gb: f64,
    pub available_gb: f64,
    pub swap_total_gb: f64,
    pub swap_used_gb: f64,
    pub unified_memory: bool,
    pub usable_for_models_gb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuDevice {
    pub vendor: String, // NVIDIA | AMD | Apple | Intel | Unknown
    pub name: String,
    pub vram_total_gb: f64,
    pub vram_free_gb: f64,
    /// False when the free memory could not be read; `vram_free_gb` is then 0
    /// and means nothing.
    #[serde(default = "known")]
    pub vram_free_known: bool,
    pub unified: bool,
    pub primary_backend: String,  // CUDA | Metal/MLX | ROCm | Vulkan | OpenVINO/SYCL | CPU
    pub fallback_backend: String,
    pub driver_version: Option<String>,
    pub est_bandwidth_gbps: f64,
}

fn known() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageInfo {
    pub model_dir: String,
    pub free_gb: f64,
    pub total_gb: f64,
    pub disk_kind: String, // NVMe/SSD | HDD | Unknown
    pub est_read_gbps: f64,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedRuntime {
    pub id: String,       // llamacpp | ollama | lmstudio | mlx | vllm | sglang
    pub name: String,
    pub license: String,
    pub status: String,   // running | installed | not_found
    pub endpoint: Option<String>,
    pub version: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedLocalModel {
    pub id: String,
    pub name: String,
    pub source_runtime: String, // ollama | lmstudio | llamacpp_dir | hf_cache | vllm | mlx
    pub format: String,         // GGUF | MLX | safetensors | Ollama
    pub quant: String,
    pub size_gb: f64,
    pub est_params_b: f64,
    pub path_or_ref: String,
    pub license_hint: String,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiProviderStatus {
    pub provider: String, // claude | gemini | openai | openrouter
    pub display_name: String,
    pub configured: bool,
    pub auth_source: String, // env_var | keychain_store | not_configured
    pub residency_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemDiscoveryReport {
    pub detected_at: String,
    pub probe_duration_ms: u128,
    pub os: CapabilityField<OsInfo>,
    pub cpu: CapabilityField<CpuInfo>,
    pub memory: CapabilityField<MemoryInfo>,
    pub gpus: CapabilityField<Vec<GpuDevice>>,
    pub storage: CapabilityField<StorageInfo>,
    pub runtimes: Vec<DetectedRuntime>,
    pub local_models: Vec<DetectedLocalModel>,
    pub api_providers: Vec<ApiProviderStatus>,
    pub recommendations: fit::AutoConfigPlan,
    pub never_auto_changed: Vec<String>,
}

/// Run a sacrificial subprocess probe with a strict timeout so a bad GPU driver never crashes the daemon.
///
/// Every probe starts in a neutral folder with a scrubbed environment, is
/// started by absolute path (see `find_program`) and is ended if it outlives
/// its timeout.
pub(crate) async fn run_isolated_probe(program: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    run_probe_with_env(program, args, timeout_ms, host_env()).await
}

/// `vars_os`: a variable that is not valid Unicode is left out, not a panic.
pub(crate) fn host_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// `run_isolated_probe` with the environment to scrub passed in.
async fn run_probe_with_env(
    program: &str,
    args: &[&str],
    timeout_ms: u64,
    base: Vec<(String, String)>,
) -> Option<String> {
    let env = probe_env(program, base);
    launch(program, args, timeout_ms, env).await
}

async fn launch(program: &str, args: &[&str], timeout_ms: u64, env: Vec<(String, String)>) -> Option<String> {
    #[cfg(test)]
    if let Some(stand_in) = probe_tests::stand_in() {
        return stand_in(program, args, &env, timeout_ms);
    }
    let path = find_program(program, std::env::consts::OS, &env)?;
    let mut std_cmd = std::process::Command::new(path);
    std_cmd.current_dir(probe_dir(&env)).env_clear().envs(env);
    let mut cmd = Command::from(std_cmd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let child = cmd.spawn().ok()?;
    match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await {
        Ok(Ok(output)) if output.status.success() => {
            Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
        }
        _ => None,
    }
}

fn env_value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn system_root(env: &[(String, String)]) -> PathBuf {
    env_value(env, "SYSTEMROOT")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// The absolute paths where `program` is looked for, in order.
///
/// The programs that read the hardware have fixed places on Windows and macOS.
/// Everything else is looked for in the absolute folders of `PATH`; nothing is
/// ever looked for in the current folder.
fn program_candidates(program: &str, os: &str, env: &[(String, String)]) -> Vec<PathBuf> {
    match (os, program) {
        ("windows", "nvidia-smi") => {
            let mut found = vec![system_root(env).join("System32").join("nvidia-smi.exe")];
            // Where drivers before the current packaging put it.
            if let Some(files) = env_value(env, "ProgramW6432").or_else(|| env_value(env, "ProgramFiles")) {
                let nvsmi = Path::new(files).join("NVIDIA Corporation").join("NVSMI");
                found.push(nvsmi.join("nvidia-smi.exe"));
            }
            found.retain(|p| p.is_absolute());
            found
        }
        ("windows", "powershell") => {
            vec![system_root(env).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe")]
        }
        ("macos", "sysctl") => vec![PathBuf::from("/usr/sbin/sysctl")],
        _ => {
            let file = if os == "windows" { format!("{program}.exe") } else { program.to_string() };
            let mut folders: Vec<PathBuf> =
                env_value(env, "PATH").map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
            if program == "nvidia-smi" {
                // The usual places, also under WSL and NixOS.
                folders.extend(["/usr/bin", "/usr/local/bin", "/usr/lib/wsl/lib", "/run/current-system/sw/bin"].map(PathBuf::from));
            }
            folders.into_iter().filter(|f| f.is_absolute()).map(|f| f.join(&file)).collect()
        }
    }
}

/// Whether `path` is a file that can be started: not a folder, and on Linux
/// and macOS one with execute permission.
pub(crate) fn is_program(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    // Windows app aliases are links that `is_file` cannot follow.
    #[cfg(not(unix))]
    {
        std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir())
    }
}

/// The program to start, or `None` when it is not installed where TOOL looks.
pub(crate) fn find_program(program: &str, os: &str, env: &[(String, String)]) -> Option<PathBuf> {
    let given = Path::new(program);
    if given.is_absolute() {
        return Some(given.to_path_buf()).filter(|p| is_program(p));
    }
    if program.contains(['/', '\\']) {
        return None;
    }
    program_candidates(program, os, env).into_iter().find(|p| is_program(p))
}

/// Ask `nvidia-smi`. On Linux it first runs without `LD_LIBRARY_PATH`; only
/// when that gives no answer and the owner's environment has one does it run
/// again with its absolute entries.
pub(crate) async fn nvidia_smi(args: &[&str], base: Vec<(String, String)>, linux: bool, timeout_ms: u64) -> Option<String> {
    let plain = probe_env("nvidia-smi", base.clone());
    if let Some(out) = launch("nvidia-smi", args, timeout_ms, plain).await {
        return Some(out);
    }
    if !linux {
        return None;
    }
    let with_libraries = probe_env("nvidia-smi+libraries", base);
    env_value(&with_libraries, "LD_LIBRARY_PATH")?;
    launch("nvidia-smi", args, timeout_ms, with_libraries).await
}

/// Run a probe from code that is not async, on a thread of its own.
pub(crate) fn probe_blocking<F>(probe: impl FnOnce() -> F + Send) -> Option<String>
where
    F: std::future::Future<Output = Option<String>>,
{
    #[cfg(test)]
    let stand_in = probe_tests::stand_in();
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                #[cfg(test)]
                probe_tests::set_stand_in(stand_in);
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
                runtime.block_on(probe())
            })
            .join()
            .ok()
            .flatten()
    })
}

/// Variables one probe needs on top of the toolchain allowlist, by exact name.
fn probe_extra_env(program: &str) -> &'static [&'static str] {
    match program {
        // Engines built against libraries (CUDA, ROCm) outside the loader's default folders.
        "llama-server" | "basalt" | "magnitude" => &["LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"],
        // Only for the second try in `nvidia_smi`.
        "nvidia-smi+libraries" => &["LD_LIBRARY_PATH"],
        _ => &[],
    }
}

/// The environment a probe gets: the gateway's scrubbed host environment plus
/// `probe_extra_env`. Search paths keep only absolute folders.
fn probe_env(program: &str, base: Vec<(String, String)>) -> Vec<(String, String)> {
    let extra: Vec<(String, String)> = base
        .iter()
        .filter(|(k, _)| probe_extra_env(program).iter().any(|name| k.eq_ignore_ascii_case(name)))
        .cloned()
        .collect();
    let mut env = crate::sandbox::scrubbed_host_env(base);
    env.extend(extra);
    for (k, v) in env.iter_mut() {
        if ["PATH", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"].iter().any(|n| k.eq_ignore_ascii_case(n)) {
            let absolute = std::env::split_paths(v.as_str()).filter(|p| p.is_absolute());
            *v = std::env::join_paths(absolute)
                .ok()
                .and_then(|joined| joined.into_string().ok())
                .unwrap_or_default();
        }
    }
    // An empty library path says nothing; leave the variable out.
    env.retain(|(k, v)| !v.is_empty() || !k.to_ascii_uppercase().ends_with("LD_LIBRARY_PATH"));
    env
}

/// A current folder for probes that ordinary users cannot write to.
fn probe_dir(env: &[(String, String)]) -> PathBuf {
    if !cfg!(windows) {
        return PathBuf::from("/");
    }
    system_root(env)
}

/// Exits 0 and prints `ok` when the module named by the first argument is
/// installed. It looks the module up without importing it, after dropping empty
/// and relative entries from the import path (using only the built-in `sys`).
const MODULE_INSTALLED_SCRIPT: &str = r"import sys
sys.path[:] = [p for p in sys.path if (p[1:3] in (':\\', ':/') or p.startswith('\\\\') if sys.platform == 'win32' else p.startswith('/'))]
import importlib.util
if importlib.util.find_spec(sys.argv[1]) is None:
    sys.exit(1)
print('ok')
";

fn module_probe_args(module: &str) -> [&str; 3] {
    ["-c", MODULE_INSTALLED_SCRIPT, module]
}

pub async fn discover_system(
    model_dir: &Path,
    configured_providers: &[String],
) -> SystemDiscoveryReport {
    let start = Instant::now();
    let mut sys = System::new_all();
    sys.refresh_all();

    let os_cap = detect_os();
    let cpu_cap = detect_cpu(&sys);
    let mem_cap = detect_memory(&sys, &os_cap.value);
    let gpus_cap = detect_gpus(&os_cap.value, &mem_cap.value).await;
    let storage_cap = detect_storage(model_dir);

    let (runtimes, local_models) = detect_runtimes_and_models(model_dir, &os_cap.value).await;
    let api_providers = detect_api_providers(configured_providers);

    let recommendations = fit::build_auto_config_plan(
        &os_cap.value,
        &cpu_cap.value,
        &mem_cap.value,
        &gpus_cap.value,
        &storage_cap.value,
        &local_models,
    );

    SystemDiscoveryReport {
        detected_at: Utc::now().to_rfc3339(),
        probe_duration_ms: start.elapsed().as_millis(),
        os: os_cap,
        cpu: cpu_cap,
        memory: mem_cap,
        gpus: gpus_cap,
        storage: storage_cap,
        runtimes,
        local_models,
        api_providers,
        recommendations,
        never_auto_changed: vec![
            "BIOS/UEFI settings & ReBAR".into(),
            "GPU overclock/undervolt & driver versions".into(),
            "OS global power plan & sleep/update policies".into(),
            "macOS iogpu.wired_limit_mb".into(),
            "Firewall rules & other apps' configs".into(),
        ],
    }
}

fn detect_os() -> CapabilityField<OsInfo> {
    let family = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    }
    .to_string();

    let name = System::long_os_version()
        .or_else(System::name)
        .unwrap_or_else(|| family.clone());
    let version = System::os_version().unwrap_or_else(|| "unknown".into());
    let kernel = System::kernel_version().unwrap_or_else(|| "unknown".into());
    let arch = std::env::consts::ARCH.to_string();
    let is_wsl2 = family == "linux"
        && (kernel.to_lowercase().contains("microsoft")
            || std::path::Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists());

    let (recommended_channel, topology_note) = match family.as_str() {
        "macos" => (
            "iMessage (primary) + WhatsApp (backup)".to_string(),
            "macOS host supports Metal/MLX unified-memory inference and native iMessage bridge.".to_string(),
        ),
        "windows" => (
            "WhatsApp (dedicated number) or Messenger; pair a small Mac for iMessage".to_string(),
            "Windows host excels at NVIDIA CUDA / Vulkan inference. Pair any 8GB Mac (e.g. M1 Mac mini or MacBook Neo) if you want iMessage.".to_string(),
        ),
        _ => (
            "WhatsApp (dedicated number) or Messenger; pair a small Mac for iMessage".to_string(),
            if is_wsl2 {
                "WSL2 detected: store GGUF models on ext4 (never /mnt/c) to avoid a 3-5x I/O cliff.".to_string()
            } else {
                "Linux host is ideal for always-on daemon, CUDA/ROCm/Vulkan inference, and subnet-router/exit-node duties.".to_string()
            },
        ),
    };

    CapabilityField::new(
        OsInfo {
            family,
            name,
            version,
            kernel,
            arch,
            is_wsl2,
            recommended_channel,
            topology_note,
        },
        "sysinfo+os_consts",
        Confidence::High,
    )
}

fn detect_cpu(sys: &System) -> CapabilityField<CpuInfo> {
    let brand = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{} CPU", std::env::consts::ARCH));
    let logical_cores = sys.cpus().len().max(1);
    let physical_cores = sys.physical_core_count().unwrap_or(logical_cores).max(1);

    let mut simd = Vec::new();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            simd.push("AVX2".to_string());
        }
        if std::arch::is_x86_feature_detected!("fma") {
            simd.push("FMA".to_string());
        }
        if std::arch::is_x86_feature_detected!("avx512f") {
            simd.push("AVX-512".to_string());
        }
        if std::arch::is_x86_feature_detected!("avx512vnni") {
            simd.push("AVX-512-VNNI".to_string());
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        simd.push("NEON".to_string());
    }

    // Physical cores for decode (avoid SMT bandwidth contention), more for prefill
    let recommended_decode_threads = physical_cores.clamp(1, 16);
    let recommended_prefill_threads = logical_cores.clamp(1, 32);

    CapabilityField::new(
        CpuInfo {
            brand,
            physical_cores,
            logical_cores,
            simd_features: simd,
            recommended_decode_threads,
            recommended_prefill_threads,
        },
        "sysinfo+cpufeatures",
        Confidence::High,
    )
}

fn detect_memory(sys: &System, os: &OsInfo) -> CapabilityField<MemoryInfo> {
    let total_gb = sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let available_gb = sys.available_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let swap_total_gb = sys.total_swap() as f64 / (1024.0 * 1024.0 * 1024.0);
    let swap_used_gb = sys.used_swap() as f64 / (1024.0 * 1024.0 * 1024.0);
    let unified_memory = os.family == "macos" && os.arch == "aarch64";

    // Apple Silicon unified memory: ~70% usable before swapping; discrete RAM: leave >= 4GB OS headroom (or 25% on small machines)
    let usable_for_models_gb = if unified_memory {
        (total_gb * 0.70).min(available_gb * 0.92).max(1.0)
    } else {
        let reserve = (total_gb * 0.20).clamp(2.0, 6.0);
        (available_gb - reserve * 0.5).max((total_gb - reserve).min(available_gb)).max(1.0)
    };

    CapabilityField::new(
        MemoryInfo {
            total_gb: round2(total_gb),
            available_gb: round2(available_gb),
            swap_total_gb: round2(swap_total_gb),
            swap_used_gb: round2(swap_used_gb),
            unified_memory,
            usable_for_models_gb: round2(usable_for_models_gb),
        },
        "sysinfo",
        Confidence::High,
    )
}

async fn detect_gpus(os: &OsInfo, mem: &MemoryInfo) -> CapabilityField<Vec<GpuDevice>> {
    detect_gpus_in(os, mem, Path::new("/sys/class/drm")).await
}

/// AMD graphics cards as the Linux kernel lists them (no program needed).
fn amd_sysfs_gpus(drm: &Path) -> Vec<GpuDevice> {
    let mut devices = Vec::new();
    let Ok(entries) = std::fs::read_dir(drm) else {
        return devices;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if !fname.starts_with("card") || fname.contains('-') {
            continue;
        }
        let dev_dir = entry.path().join("device");
        let vendor_id = std::fs::read_to_string(dev_dir.join("vendor")).unwrap_or_default();
        if vendor_id.trim() != "0x1002" {
            continue;
        }
        let gb = |name: &str| {
            std::fs::read_to_string(dev_dir.join(name))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0))
        };
        let total = gb("mem_info_vram_total");
        let free = total.zip(gb("mem_info_vram_used")).map(|(t, used)| (t - used).max(0.0));
        devices.push(GpuDevice {
            vendor: "AMD".into(),
            name: format!("AMD Radeon ({})", fname),
            vram_total_gb: round2(total.unwrap_or(0.0)),
            vram_free_gb: round2(free.unwrap_or(0.0)),
            vram_free_known: free.is_some(),
            unified: false,
            primary_backend: "Vulkan".into(),
            fallback_backend: "ROCm".into(),
            driver_version: None,
            est_bandwidth_gbps: 384.0,
        });
    }
    devices
}

async fn detect_gpus_in(os: &OsInfo, mem: &MemoryInfo, drm: &Path) -> CapabilityField<Vec<GpuDevice>> {
    let mut devices = Vec::new();
    let mut sources = Vec::new();
    // Said when no card is found, so that "none" is not read as "there is none".
    let mut unanswered = Vec::new();

    // 1. NVIDIA probe via isolated nvidia-smi subprocess
    let nvidia = nvidia_smi(
        &[
            "--query-gpu=name,memory.total,memory.free,driver_version",
            "--format=csv,noheader,nounits",
        ],
        host_env(),
        os.family == "linux",
        800,
    )
    .await;
    if nvidia.is_none() {
        unanswered.push("no answer from nvidia-smi (not found, or it failed)");
    }
    if let Some(out) = nvidia {
        for line in out.lines() {
            let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
            if parts.len() >= 4 {
                let name = parts[0].to_string();
                let total_mb: f64 = parts[1].parse().unwrap_or(0.0);
                // `[N/A]`, for one, when the driver cannot say.
                let free_mb: Option<f64> = parts[2].parse().ok();
                let driver = parts[3].to_string();
                let est_bw = estimate_nvidia_bandwidth(&name);
                devices.push(GpuDevice {
                    vendor: "NVIDIA".into(),
                    name,
                    vram_total_gb: round2(total_mb / 1024.0),
                    vram_free_gb: round2(free_mb.unwrap_or(0.0) / 1024.0),
                    vram_free_known: free_mb.is_some(),
                    unified: false,
                    primary_backend: "CUDA".into(),
                    fallback_backend: "Vulkan".into(),
                    driver_version: Some(driver),
                    est_bandwidth_gbps: est_bw,
                });
            }
        }
        if !devices.is_empty() {
            sources.push("nvidia-smi");
        }
    }

    // 2. Apple Silicon unified GPU probe
    if os.family == "macos" && os.arch == "aarch64" {
        let chip = run_isolated_probe("sysctl", &["-n", "machdep.cpu.brand_string"], 500).await;
        if chip.is_none() {
            sources.push("chip name unknown: no answer from sysctl");
        }
        let chip = chip.unwrap_or_else(|| "Apple Silicon GPU".into());
        let est_bw = estimate_apple_bandwidth(&chip);
        devices.push(GpuDevice {
            vendor: "Apple".into(),
            name: chip,
            vram_total_gb: mem.usable_for_models_gb,
            vram_free_gb: mem.usable_for_models_gb,
            vram_free_known: true,
            unified: true,
            primary_backend: "Metal/MLX".into(),
            fallback_backend: "CPU".into(),
            driver_version: Some(os.version.clone()),
            est_bandwidth_gbps: est_bw,
        });
        sources.push("macos-sysctl-metal");
    }

    // 3. AMD Linux DRM sysfs probe (works even without ROCm installed)
    if os.family == "linux" {
        let amd = amd_sysfs_gpus(drm);
        if !amd.is_empty() {
            sources.push("linux-amdgpu-sysfs");
        }
        devices.extend(amd);
    }

    // 4. Windows PowerShell/CIM GPU probe fallback if nvidia-smi wasn't present
    if os.family == "windows" && devices.is_empty() {
        let cim = run_isolated_probe(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_VideoController | Select-Object -Property Name,AdapterRAM,DriverVersion | ConvertTo-Csv -NoTypeInformation",
            ],
            1000,
        )
        .await;
        if cim.is_none() {
            unanswered.push("no answer from the Windows graphics query (PowerShell)");
        }
        if let Some(out) = cim {
            for line in out.lines().skip(1) {
                let cleaned = line.replace('"', "");
                let parts: Vec<&str> = cleaned.split(',').collect();
                if parts.len() >= 3 {
                    let name = parts[0].trim().to_string();
                    let ram_bytes: f64 = parts[1].trim().parse().unwrap_or(0.0);
                    let drv = parts[2].trim().to_string();
                    let (vendor, primary, fallback) = if name.to_lowercase().contains("nvidia") {
                        ("NVIDIA", "CUDA", "Vulkan")
                    } else if name.to_lowercase().contains("amd") || name.to_lowercase().contains("radeon") {
                        ("AMD", "Vulkan", "CPU")
                    } else if name.to_lowercase().contains("intel") {
                        ("Intel", "OpenVINO/SYCL", "Vulkan")
                    } else {
                        ("Unknown", "Vulkan", "CPU")
                    };
                    devices.push(GpuDevice {
                        vendor: vendor.into(),
                        name,
                        vram_total_gb: round2(ram_bytes / (1024.0 * 1024.0 * 1024.0)),
                        vram_free_gb: round2((ram_bytes * 0.85) / (1024.0 * 1024.0 * 1024.0)),
                        vram_free_known: true,
                        unified: vendor == "Intel",
                        primary_backend: primary.into(),
                        fallback_backend: fallback.into(),
                        driver_version: Some(drv),
                        est_bandwidth_gbps: 256.0,
                    });
                }
            }
            if !devices.is_empty() {
                sources.push("windows-cim");
            }
        }
    }

    let confidence = if devices.is_empty() {
        sources.push("cpu-fallback");
        sources.extend(unanswered);
        Confidence::Low
    } else {
        Confidence::High
    };

    CapabilityField::new(devices, sources.join("+"), confidence)
}

fn estimate_nvidia_bandwidth(name: &str) -> f64 {
    let n = name.to_lowercase();
    if n.contains("5090") {
        1792.0
    } else if n.contains("4090") || n.contains("3090") {
        1008.0
    } else if n.contains("4080") {
        716.0
    } else if n.contains("4070") && n.contains("laptop") {
        256.0
    } else if n.contains("4070") {
        504.0
    } else if n.contains("4060") || n.contains("3060") {
        288.0
    } else if n.contains("a100") || n.contains("h100") {
        2000.0
    } else {
        360.0
    }
}

fn estimate_apple_bandwidth(chip: &str) -> f64 {
    let c = chip.to_lowercase();
    if c.contains("ultra") {
        800.0
    } else if c.contains("max") {
        480.0
    } else if c.contains("pro") {
        250.0
    } else {
        120.0
    }
}

fn detect_storage(model_dir: &Path) -> CapabilityField<StorageInfo> {
    let disks = Disks::new_with_refreshed_list();
    let target_str = model_dir.to_string_lossy().to_string();

    // Pick the disk with the longest matching mount point
    let mut best_disk = None;
    let mut best_len = 0usize;
    for d in disks.list() {
        let mp = d.mount_point().to_string_lossy();
        if target_str.starts_with(mp.as_ref()) && mp.len() >= best_len {
            best_len = mp.len();
            best_disk = Some(d);
        }
    }

    let (free_gb, total_gb, kind) = if let Some(d) = best_disk.or_else(|| disks.list().first()) {
        let free = d.available_space() as f64 / (1024.0 * 1024.0 * 1024.0);
        let total = d.total_space() as f64 / (1024.0 * 1024.0 * 1024.0);
        let kind = match d.kind() {
            sysinfo::DiskKind::SSD => "NVMe/SSD".to_string(),
            sysinfo::DiskKind::HDD => "HDD".to_string(),
            _ => "Unknown (SSD assumed)".to_string(),
        };
        (round2(free), round2(total), kind)
    } else {
        (0.0, 0.0, "Unknown".to_string())
    };

    let est_read_gbps = if kind.contains("HDD") { 0.15 } else { 3.5 };
    let warning = if total_gb > 0.0 && (free_gb / total_gb) < 0.15 {
        Some("Disk is >85% full — keep >=15% free for NVMe SLC cache and SSD wear health.".into())
    } else if kind.contains("HDD") {
        Some("Rotational HDD detected — model loading and KV restore will be slow; prefer internal NVMe.".into())
    } else {
        None
    };

    CapabilityField::new(
        StorageInfo {
            model_dir: target_str,
            free_gb,
            total_gb,
            disk_kind: kind,
            est_read_gbps,
            warning,
        },
        "sysinfo-disks",
        Confidence::High,
    )
}

async fn detect_runtimes_and_models(
    model_dir: &Path,
    os: &OsInfo,
) -> (Vec<DetectedRuntime>, Vec<DetectedLocalModel>) {
    let mut runtimes = Vec::new();
    let mut models = Vec::new();

    // No proxy, no redirects. If that client cannot be built, skip the
    // engine probes: never fall back to a default client (it would follow
    // redirects and use HTTP_PROXY).
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(500))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e.without_url(), "could not build the engine probe client; skipping engine probes");
            scan_model_dirs(model_dir, &mut models);
            return (runtimes, models);
        }
    };

    // 1. Ollama (127.0.0.1:11434)
    let ollama_ver = client
        .get("http://127.0.0.1:11434/api/version")
        .send()
        .await
        .ok();
    if let Some(resp) = ollama_ver.filter(|r| r.status().is_success()) {
        let v_json: serde_json::Value = resp.json().await.unwrap_or_default();
        let ver = v_json["version"].as_str().map(|s| s.to_string());
        runtimes.push(DetectedRuntime {
            id: "ollama".into(),
            name: "Ollama".into(),
            license: "MIT".into(),
            status: "running".into(),
            endpoint: Some("http://127.0.0.1:11434".into()),
            version: ver,
            note: "Local daemon detected; models can be used in place without copying.".into(),
        });
        if let Ok(tags_resp) = client.get("http://127.0.0.1:11434/api/tags").send().await {
            if let Ok(tags_json) = tags_resp.json::<serde_json::Value>().await {
                let (found, elsewhere) = ollama_local_models(&tags_json);
                models.extend(found);
                if let (Some(note), Some(rt)) = (elsewhere_note(elsewhere), runtimes.last_mut()) {
                    rt.note = format!("{} {}", rt.note, note);
                }
            }
        }
    } else {
        let installed = run_isolated_probe("ollama", &["--version"], 400).await;
        runtimes.push(DetectedRuntime {
            id: "ollama".into(),
            name: "Ollama".into(),
            license: "MIT".into(),
            status: if installed.is_some() { "installed" } else { "not_found" }.into(),
            endpoint: None,
            version: installed,
            note: "Optional local runner; start `ollama serve` to auto-connect.".into(),
        });
    }

    // 2. llama.cpp (`llama-server` on PATH or running on :8080)
    let llama_ver = run_isolated_probe("llama-server", &["--version"], 400).await;
    let llama_running = client
        .get("http://127.0.0.1:8080/health")
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    runtimes.push(DetectedRuntime {
        id: "llamacpp".into(),
        name: "llama.cpp (llama-server)".into(),
        license: "MIT".into(),
        status: if llama_running {
            "running"
        } else if llama_ver.is_some() {
            "installed"
        } else {
            "not_found"
        }
        .into(),
        endpoint: if llama_running {
            Some("http://127.0.0.1:8080/v1".into())
        } else {
            None
        },
        version: llama_ver,
        note: "Primary recommended portable engine (GGUF, CUDA/Metal/Vulkan/ROCm/CPU, q8 KV).".into(),
    });

    // 3. LM Studio (proprietary — detect/import in place only, never bundle)
    let lms_resp = client
        .get("http://127.0.0.1:1234/v1/models")
        .send()
        .await
        .ok();
    if let Some(resp) = lms_resp.filter(|r| r.status().is_success()) {
        runtimes.push(DetectedRuntime {
            id: "lmstudio".into(),
            name: "LM Studio".into(),
            license: "Proprietary (detect/import only, never bundled)".into(),
            status: "running".into(),
            endpoint: Some("http://127.0.0.1:1234/v1".into()),
            version: None,
            note: "Detected running local server; models referenced in place.".into(),
        });
        if let Ok(j) = resp.json::<serde_json::Value>().await {
            if let Some(arr) = j["data"].as_array() {
                for m in arr {
                    let mid = m["id"].as_str().unwrap_or("unknown").to_string();
                    models.push(DetectedLocalModel {
                        id: format!("lmstudio:{}", mid),
                        name: mid.clone(),
                        source_runtime: "lmstudio".into(),
                        format: "GGUF/MLX".into(),
                        quant: infer_quant(&mid),
                        size_gb: 0.0,
                        est_params_b: parse_params_b(&mid, 4.5),
                        path_or_ref: mid,
                        license_hint: "Check model card".into(),
                        endpoint: Some("http://127.0.0.1:1234/v1".into()),
                    });
                }
            }
        }
    } else {
        runtimes.push(DetectedRuntime {
            id: "lmstudio".into(),
            name: "LM Studio".into(),
            license: "Proprietary (detect/import only)".into(),
            status: "not_found".into(),
            endpoint: None,
            version: None,
            note: "Optional user-installed endpoint; never bundled.".into(),
        });
    }

    // 4. vLLM (127.0.0.1:8000)
    let vllm_running = client
        .get("http://127.0.0.1:8000/v1/models")
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    runtimes.push(DetectedRuntime {
        id: "vllm".into(),
        name: "vLLM".into(),
        license: "Apache-2.0".into(),
        status: if vllm_running { "running" } else { "not_found" }.into(),
        endpoint: if vllm_running {
            Some("http://127.0.0.1:8000/v1".into())
        } else {
            None
        },
        version: None,
        note: "Best for multi-user Linux GPU serving & continuous batching.".into(),
    });

    // 5. Basalt (NVIDIA Blackwell NVFP4 / STQ-Trellis engine on :8080 or `basalt` binary)
    let basalt_ver = run_isolated_probe("basalt", &["--version"], 400).await;
    runtimes.push(DetectedRuntime {
        id: "basalt".into(),
        name: "Basalt (NVIDIA Blackwell NVFP4 / STQ)".into(),
        license: "MIT".into(),
        status: if basalt_ver.is_some() { "installed" } else { "not_found" }.into(),
        endpoint: Some("http://127.0.0.1:8080/v1".into()),
        version: basalt_ver,
        note: "Ultra-fast NVFP4/STQ-Trellis engine + speculative drafters on NVIDIA Blackwell GPUs.".into(),
    });

    // 6. Magnitude (Universal GPU + RAM + NVMe SSD GGUF streaming engine on :11435)
    let mag_ver = run_isolated_probe("magnitude", &["--version"], 400).await;
    let mag_running = client
        .get("http://127.0.0.1:11435/v1/models")
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    runtimes.push(DetectedRuntime {
        id: "magnitude".into(),
        name: "Magnitude (GPU + RAM + SSD Streaming)".into(),
        license: "Apache-2.0".into(),
        status: if mag_running {
            "running"
        } else if mag_ver.is_some() {
            "installed"
        } else {
            "not_found"
        }
        .into(),
        endpoint: if mag_running {
            Some("http://127.0.0.1:11435/v1".into())
        } else {
            None
        },
        version: mag_ver,
        note: "Runs models larger than VRAM across Apple Silicon, NVIDIA, AMD, Intel, or CPU.".into(),
    });

    // 7. MLX on Apple Silicon
    if os.family == "macos" && os.arch == "aarch64" {
        let mlx_ok = run_isolated_probe("python3", &module_probe_args("mlx_lm"), 600)
            .await
            .is_some();
        runtimes.push(DetectedRuntime {
            id: "mlx".into(),
            name: "MLX / mlx-lm".into(),
            license: "MIT".into(),
            status: if mlx_ok { "installed" } else { "not_found" }.into(),
            endpoint: None,
            version: None,
            note: "Fastest native backend on Apple Silicon unified memory.".into(),
        });
    }

    // 8. Scan local directories for GGUF and .basalt files (LM Studio cache, HF cache, ~/models, harness model_dir)
    scan_model_dirs(model_dir, &mut models);

    (runtimes, models)
}

/// The models in Ollama's `/api/tags` answer that run on this computer, and
/// how many it lists that run elsewhere (those are not local models).
fn ollama_local_models(tags: &serde_json::Value) -> (Vec<DetectedLocalModel>, usize) {
    let mut models = Vec::new();
    let mut elsewhere = 0;
    for m in tags["models"].as_array().into_iter().flatten() {
        let name = m["name"].as_str().unwrap_or("unknown").to_string();
        if model_origin::names_a_remote(m) || model_origin::is_forwarded_name(&name) {
            elsewhere += 1;
            continue;
        }
        let size_gb = m["size"].as_f64().unwrap_or(0.0) / (1024.0 * 1024.0 * 1024.0);
        let quant = m["details"]["quantization_level"]
            .as_str()
            .unwrap_or("Q4_K_M")
            .to_string();
        let params_b = parse_params_b(
            m["details"]["parameter_size"].as_str().unwrap_or(&name),
            size_gb,
        );
        models.push(DetectedLocalModel {
            id: format!("ollama:{}", name),
            name: name.clone(),
            source_runtime: "ollama".into(),
            format: "Ollama/GGUF".into(),
            quant,
            size_gb: round2(size_gb),
            est_params_b: params_b,
            path_or_ref: name,
            license_hint: "Check model card".into(),
            endpoint: Some("http://127.0.0.1:11434/v1".into()),
        });
    }
    (models, elsewhere)
}

fn elsewhere_note(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 Ollama model runs elsewhere and isn't listed as local.".into()),
        n => Some(format!("{n} Ollama models run elsewhere and aren't listed as local.")),
    }
}

fn scan_model_dirs(model_dir: &Path, models: &mut Vec<DetectedLocalModel>) {
    let mut scan_dirs: Vec<(PathBuf, &str)> = vec![(model_dir.to_path_buf(), "llamacpp_dir")];
    if let Some(home) = dirs::home_dir() {
        scan_dirs.push((home.join("models"), "llamacpp_dir"));
        scan_dirs.push((home.join(".lmstudio/models"), "lmstudio"));
        scan_dirs.push((home.join(".cache/huggingface/hub"), "hf_cache"));
    }
    if let Ok(extra) = std::env::var("HARNESS_MODEL_DIRS") {
        for p in extra.split(':').filter(|s| !s.is_empty()) {
            scan_dirs.push((PathBuf::from(p), "llamacpp_dir"));
        }
    }

    for (dir, source_tag) in scan_dirs {
        scan_gguf_dir(&dir, source_tag, 0, models);
    }
}

fn scan_gguf_dir(dir: &Path, source_tag: &str, depth: usize, out: &mut Vec<DetectedLocalModel>) {
    if depth > 4 || !dir.exists() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_gguf_dir(&path, source_tag, depth + 1, out);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let is_gguf = ext.eq_ignore_ascii_case("gguf");
            let is_basalt = ext.eq_ignore_ascii_case("basalt");
            if is_gguf || is_basalt {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("model.gguf")
                    .to_string();
                let size_gb = entry
                    .metadata()
                    .map(|m| m.len() as f64 / (1024.0 * 1024.0 * 1024.0))
                    .unwrap_or(0.0);
                let quant = if is_basalt { "NVFP4/STQ".to_string() } else { infer_quant(&fname) };
                let est_params_b = parse_params_b(&fname, size_gb);
                out.push(DetectedLocalModel {
                    id: format!("file:{}", fname),
                    name: fname
                        .trim_end_matches(".gguf")
                        .trim_end_matches(".basalt")
                        .to_string(),
                    source_runtime: if is_basalt { "basalt".into() } else { source_tag.into() },
                    format: if is_basalt { "Basalt NVFP4".into() } else { "GGUF".into() },
                    quant,
                    size_gb: round2(size_gb),
                    est_params_b,
                    path_or_ref: path.to_string_lossy().to_string(),
                    license_hint: "Verify model metadata / model card".into(),
                    endpoint: None,
                });
            }
        }
    }
}

fn detect_api_providers(configured_in_store: &[String]) -> Vec<ApiProviderStatus> {
    let specs = [
        ("claude", "Anthropic Claude (BYOK)", &["ANTHROPIC_API_KEY"][..]),
        ("gemini", "Google Gemini (BYOK)", &["GEMINI_API_KEY_V2", "GEMINI_API_KEY", "GOOGLE_API_KEY"][..]),
        ("openai", "OpenAI (BYOK)", &["OPENAI_API_KEY"][..]),
        ("openrouter", "OpenRouter (BYOK)", &["OPENROUTER_API_KEY"][..]),
        ("opencode", "OpenCode Zen / Go (BYOK)", &["OPENCODE_API_KEY_RAW", "OPENCODE_API_KEY_V3", "OPENCODE_API_KEY_V2", "OPENCODE_API_KEY"][..]),
        ("deepseek", "DeepSeek Official API (BYOK)", &["DEEPSEEK_API_KEY"][..]),
        ("minimax", "MiniMax Official API (BYOK)", &["MINIMAX_API_KEY"][..]),
        ("qwen", "Alibaba Qwen DashScope (BYOK)", &["DASHSCOPE_API_KEY", "QWEN_API_KEY"][..]),
        ("bedrock", "Amazon Bedrock (BYOK)", &["AWS_BEARER_TOKEN_BEDROCK", "BEDROCK_API_KEY"][..]),
        ("azure_foundry", "Azure AI Foundry (BYOK)", &["AZURE_AI_FOUNDRY_API_KEY", "AZURE_OPENAI_API_KEY"][..]),
        ("databricks", "Databricks Mosaic AI (BYOK)", &["DATABRICKS_TOKEN"][..]),
        ("openai_compat", "Custom OpenAI-Compatible (MiMo/Groq/LiteLLM)", &["CUSTOM_OPENAI_API_KEY"][..]),
    ];

    specs
        .iter()
        .map(|(id, display, env_vars)| {
            let in_env = if *id == "openrouter" {
                env_vars
                    .iter()
                    .any(|k| std::env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false))
                    || std::env::var("OPENCODE_API_KEY_RAW")
                        .map(|v| v.trim().starts_with("sk-or-v1-"))
                        .unwrap_or(false)
            } else {
                env_vars
                    .iter()
                    .any(|k| std::env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false))
            };
            let in_store = configured_in_store.iter().any(|p| p == id);
            let (configured, auth_source) = if in_store {
                (true, "keychain_store")
            } else if in_env {
                (true, "env_var")
            } else {
                (false, "not_configured")
            };
            ApiProviderStatus {
                provider: (*id).to_string(),
                display_name: (*display).to_string(),
                configured,
                auth_source: auth_source.to_string(),
                residency_label: "Third-party API (data leaves device)".to_string(),
            }
        })
        .collect()
}

pub fn infer_quant(name: &str) -> String {
    let upper = name.to_uppercase();
    for q in [
        "Q8_0", "Q6_K", "Q5_K_M", "Q5_K_S", "Q4_K_M", "Q4_K_S", "IQ4_XS", "Q3_K_M", "FP8", "BF16",
        "F16",
    ] {
        if upper.contains(q) {
            return q.to_string();
        }
    }
    "Q4_K_M".to_string()
}

pub fn parse_params_b(name: &str, size_gb: f64) -> f64 {
    let lower = name.to_lowercase();
    for token in lower.split(|c: char| !c.is_alphanumeric() && c != '.') {
        if let Some(num_str) = token.strip_suffix('b') {
            if let Ok(v) = num_str.parse::<f64>() {
                if (0.3..=1000.0).contains(&v) {
                    return v;
                }
            }
        }
    }
    if size_gb > 0.1 {
        round2(size_gb / 0.61)
    } else {
        4.0
    }
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod ollama_tags_tests {
    use super::*;

    #[test]
    fn models_that_run_elsewhere_are_not_listed_as_local() {
        let tags = serde_json::json!({ "models": [
            { "name": "llama3:8b", "size": 1024, "remote_host": "" },
            { "name": "a:latest", "remote_model": "a" },
            { "name": "b:latest", "remote_host": "https://cloud.invalid" },
            { "name": "c:120b-cloud" },
            { "name": "cloudy:7b" },
        ]});
        let (models, elsewhere) = ollama_local_models(&tags);
        let names: Vec<&str> = models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["llama3:8b", "cloudy:7b"]);
        assert_eq!(elsewhere, 3);
        assert_eq!(elsewhere_note(0), None);
        assert_eq!(elsewhere_note(3).unwrap(), "3 Ollama models run elsewhere and aren't listed as local.");
    }
}
