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
    /// The checks behind this value that gave no answer, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unanswered: Vec<String>,
}

impl<T> CapabilityField<T> {
    pub fn new(value: T, source: impl Into<String>, confidence: Confidence) -> Self {
        Self {
            value,
            source: source.into(),
            confidence,
            timestamp: Utc::now().to_rfc3339(),
            unanswered: Vec::new(),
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
    pub topology_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuInfo {
    pub brand: String,
    /// Both counts are 0 when the system does not say.
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub simd_features: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryInfo {
    /// 0 when it could not be read.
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
    /// 0 when it could not be read.
    pub vram_total_gb: f64,
    pub vram_free_gb: f64,
    /// False when the free memory could not be read; `vram_free_gb` is then 0
    /// and means nothing.
    #[serde(default = "known")]
    pub vram_free_known: bool,
    pub unified: bool,
    pub driver_version: Option<String>,
}

fn known() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageInfo {
    pub model_dir: String,
    /// Both sizes are 0 when the disk holding the folder was not found.
    pub free_gb: f64,
    pub total_gb: f64,
    pub disk_kind: String, // SSD | HDD | Unknown
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedRuntime {
    pub id: String,       // llamacpp | ollama | lmstudio | mlx | vllm | sglang
    pub name: String,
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
    /// "unknown" when nothing says.
    pub quant: String,
    /// `None` when nothing says.
    pub size_gb: Option<f64>,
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
    pub recommendations: fit::ComputeBudget,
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

    let recommendations = fit::compute_budget(&mem_cap.value, &gpus_cap.value);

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

    // Only what detection found; empty means the page shows no line.
    let topology_note = if is_wsl2 { "WSL2 detected." } else { "" }.to_string();

    CapabilityField::new(
        OsInfo {
            family,
            name,
            version,
            kernel,
            arch,
            is_wsl2,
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
    let (physical_cores, logical_cores) = core_counts(sys.physical_core_count(), sys.cpus().len());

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

    CapabilityField::new(
        CpuInfo {
            brand,
            physical_cores,
            logical_cores,
            simd_features: simd,
        },
        "sysinfo+cpufeatures",
        Confidence::High,
    )
}

/// (physical, logical). A count the system does not give stays 0: not known.
fn core_counts(physical: Option<usize>, logical: usize) -> (usize, usize) {
    (physical.unwrap_or(0), logical)
}

fn detect_memory(sys: &System, os: &OsInfo) -> CapabilityField<MemoryInfo> {
    let total_gb = sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let available_gb = sys.available_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let swap_total_gb = sys.total_swap() as f64 / (1024.0 * 1024.0 * 1024.0);
    let swap_used_gb = sys.used_swap() as f64 / (1024.0 * 1024.0 * 1024.0);
    let unified_memory = os.family == "macos" && os.arch == "aarch64";

    let usable_for_models_gb = usable_for_models(total_gb, available_gb, unified_memory);
    let confidence = if total_gb > 0.0 { Confidence::High } else { Confidence::Unknown };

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
        confidence,
    )
}

/// An estimate of the memory models may use; 0 when the size was not read.
fn usable_for_models(total_gb: f64, available_gb: f64, unified_memory: bool) -> f64 {
    if total_gb <= 0.0 {
        return 0.0;
    }
    // Apple Silicon unified memory: ~70% usable before swapping; discrete RAM: leave >= 4GB OS headroom (or 25% on small machines)
    if unified_memory {
        (total_gb * 0.70).min(available_gb * 0.92).max(1.0)
    } else {
        let reserve = (total_gb * 0.20).clamp(2.0, 6.0);
        (available_gb - reserve * 0.5).max((total_gb - reserve).min(available_gb)).max(1.0)
    }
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
            driver_version: None,
        });
    }
    devices
}

async fn detect_gpus_in(os: &OsInfo, mem: &MemoryInfo, drm: &Path) -> CapabilityField<Vec<GpuDevice>> {
    let mut devices = Vec::new();
    let mut sources = Vec::new();
    // Said when no card is found, so that "none" is not read as "there is none".
    let mut unanswered = Vec::new();
    // The same checks by name, also when another one found a card.
    let mut silent = Vec::new();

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
        silent.push("nvidia-smi".to_string());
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
                devices.push(GpuDevice {
                    vendor: "NVIDIA".into(),
                    name,
                    vram_total_gb: round2(total_mb / 1024.0),
                    vram_free_gb: round2(free_mb.unwrap_or(0.0) / 1024.0),
                    vram_free_known: free_mb.is_some(),
                    unified: false,
                    driver_version: Some(driver),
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
        devices.push(GpuDevice {
            vendor: "Apple".into(),
            name: chip,
            vram_total_gb: mem.usable_for_models_gb,
            vram_free_gb: mem.usable_for_models_gb,
            vram_free_known: true,
            unified: true,
            driver_version: None,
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
            silent.push("windows-device-list".to_string());
        }
        if let Some(out) = cim {
            for line in out.lines().skip(1) {
                let cleaned = line.replace('"', "");
                let parts: Vec<&str> = cleaned.split(',').collect();
                if parts.len() >= 3 {
                    let name = parts[0].trim().to_string();
                    let ram_bytes: f64 = parts[1].trim().parse().unwrap_or(0.0);
                    let drv = parts[2].trim().to_string();
                    let vendor = if name.to_lowercase().contains("nvidia") {
                        "NVIDIA"
                    } else if name.to_lowercase().contains("amd") || name.to_lowercase().contains("radeon") {
                        "AMD"
                    } else if name.to_lowercase().contains("intel") {
                        "Intel"
                    } else {
                        "Unknown"
                    };
                    devices.push(GpuDevice {
                        vendor: vendor.into(),
                        name,
                        vram_total_gb: round2(ram_bytes / (1024.0 * 1024.0 * 1024.0)),
                        // The device list says nothing about free memory.
                        vram_free_gb: 0.0,
                        vram_free_known: false,
                        unified: vendor == "Intel",
                        driver_version: Some(drv),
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

    let mut field = CapabilityField::new(devices, sources.join("+"), confidence);
    field.unanswered = silent;
    field
}

fn detect_storage(model_dir: &Path) -> CapabilityField<StorageInfo> {
    let disks: Vec<DiskFigures> = Disks::new_with_refreshed_list()
        .list()
        .iter()
        .map(|d| DiskFigures {
            mount: d.mount_point().to_path_buf(),
            free_bytes: d.available_space(),
            total_bytes: d.total_space(),
            kind: match d.kind() {
                sysinfo::DiskKind::SSD => "SSD",
                sysinfo::DiskKind::HDD => "HDD",
                _ => "Unknown",
            },
        })
        .collect();
    let info = storage_info(model_dir, &disks);
    let confidence = if info.total_gb > 0.0 { Confidence::High } else { Confidence::Unknown };
    CapabilityField::new(info, "sysinfo-disks", confidence)
}

/// What the system says about one disk.
struct DiskFigures {
    mount: PathBuf,
    free_bytes: u64,
    total_bytes: u64,
    kind: &'static str,
}

/// The figures of the disk that holds `model_dir`. Where no mount point holds
/// it they are unknown: another disk's figures are never given for it.
fn storage_info(model_dir: &Path, disks: &[DiskFigures]) -> StorageInfo {
    // `./data` is under no mount point as written. This reads only the name of
    // the working folder, not the disk.
    let folder = std::path::absolute(model_dir).unwrap_or_else(|_| model_dir.to_path_buf());
    let disk = disks
        .iter()
        .filter(|d| folder.starts_with(&d.mount))
        .max_by_key(|d| d.mount.components().count());
    let gb = |bytes: u64| round2(bytes as f64 / (1024.0 * 1024.0 * 1024.0));
    let (free_gb, total_gb, kind) =
        disk.map_or((0.0, 0.0, "Unknown"), |d| (gb(d.free_bytes), gb(d.total_bytes), d.kind));
    let warning = if total_gb > 0.0 && (free_gb / total_gb) < 0.15 {
        Some("Less than 15% of this disk is free.".into())
    } else if kind == "HDD" {
        Some("This is a spinning disk, so models load slowly from it.".into())
    } else {
        None
    };
    StorageInfo {
        model_dir: model_dir.to_string_lossy().to_string(),
        free_gb,
        total_gb,
        disk_kind: kind.to_string(),
        warning,
    }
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
            status: "running".into(),
            endpoint: Some("http://127.0.0.1:11434".into()),
            version: ver,
            note: "Answers at 127.0.0.1:11434.".into(),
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
        let note = if installed.is_some() {
            "Its program answered. Start Ollama to use its models.".into()
        } else {
            not_seen("ollama.com")
        };
        runtimes.push(DetectedRuntime {
            id: "ollama".into(),
            name: "Ollama".into(),
            status: if installed.is_some() { "installed" } else { "not_found" }.into(),
            endpoint: None,
            version: installed,
            note,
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
    let note = if llama_running {
        "A server answers at 127.0.0.1:8080. TOOL takes it for llama.cpp.".into()
    } else if llama_ver.is_some() {
        "Its program answered a version check.".into()
    } else {
        not_seen("github.com/ggml-org/llama.cpp")
    };
    runtimes.push(DetectedRuntime {
        id: "llamacpp".into(),
        name: "llama.cpp (llama-server)".into(),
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
        note,
    });

    // 3. LM Studio (proprietary — detect/import in place only, never bundle)
    // Only its local server is looked for.
    let lms_resp = client
        .get("http://127.0.0.1:1234/v1/models")
        .send()
        .await
        .ok();
    if let Some(resp) = lms_resp.filter(|r| r.status().is_success()) {
        runtimes.push(DetectedRuntime {
            id: "lmstudio".into(),
            name: "LM Studio".into(),
            status: "running".into(),
            endpoint: Some("http://127.0.0.1:1234/v1".into()),
            version: None,
            note: "A server answers at 127.0.0.1:1234. TOOL takes it for LM Studio.".into(),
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
                        size_gb: None,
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
            status: "not_found".into(),
            endpoint: None,
            version: None,
            note: format!("No local server answers at 127.0.0.1:1234. {}", official_site("lmstudio.ai")),
        });
    }

    // 4. vLLM (127.0.0.1:8000)
    let vllm_running = client
        .get("http://127.0.0.1:8000/v1/models")
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    let note = if vllm_running {
        "A server answers at 127.0.0.1:8000. TOOL takes it for vLLM.".into()
    } else {
        format!("No server answers at 127.0.0.1:8000. {}", official_site("docs.vllm.ai"))
    };
    runtimes.push(DetectedRuntime {
        id: "vllm".into(),
        name: "vLLM".into(),
        status: if vllm_running { "running" } else { "not_found" }.into(),
        endpoint: if vllm_running {
            Some("http://127.0.0.1:8000/v1".into())
        } else {
            None
        },
        version: None,
        note,
    });

    // 5. Basalt: only its program is looked for.
    let basalt_ver = run_isolated_probe("basalt", &["--version"], 400).await;
    runtimes.push(DetectedRuntime {
        id: "basalt".into(),
        name: "Basalt".into(),
        status: if basalt_ver.is_some() { "installed" } else { "not_found" }.into(),
        endpoint: None,
        note: if basalt_ver.is_some() { "Its program answered a version check." } else { NOT_SEEN }.into(),
        version: basalt_ver,
    });

    // 6. Magnitude, on :11435
    let mag_ver = run_isolated_probe("magnitude", &["--version"], 400).await;
    let mag_running = client
        .get("http://127.0.0.1:11435/v1/models")
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    let note = if mag_running {
        "A server answers at 127.0.0.1:11435. TOOL takes it for Magnitude."
    } else if mag_ver.is_some() {
        "Its program answered a version check."
    } else {
        NOT_SEEN
    };
    runtimes.push(DetectedRuntime {
        id: "magnitude".into(),
        name: "Magnitude".into(),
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
        note: note.into(),
    });

    // 7. MLX on Apple Silicon
    if os.family == "macos" && os.arch == "aarch64" {
        let mlx_ok = run_isolated_probe("python3", &module_probe_args("mlx_lm"), 600)
            .await
            .is_some();
        runtimes.push(DetectedRuntime {
            id: "mlx".into(),
            name: "MLX / mlx-lm".into(),
            status: if mlx_ok { "installed" } else { "not_found" }.into(),
            endpoint: None,
            version: None,
            note: if mlx_ok {
                "Python finds the mlx_lm module.".into()
            } else {
                not_seen("github.com/ml-explore/mlx-lm")
            },
        });
    }

    // 8. Scan local directories for GGUF and .basalt files (LM Studio cache, HF cache, ~/models, harness model_dir)
    scan_model_dirs(model_dir, &mut models);

    (runtimes, models)
}

const NOT_SEEN: &str = "Not found, or it did not answer.";

/// Where to get an engine, in words. TOOL fetches and runs no installer.
pub(crate) fn official_site(site: &str) -> String {
    format!("Its official site is {site}. TOOL does not download or install engines.")
}

fn not_seen(site: &str) -> String {
    format!("{NOT_SEEN} {}", official_site(site))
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
        let size_gb = m["size"]
            .as_f64()
            .filter(|bytes| *bytes > 0.0)
            .map(|bytes| round2(bytes / (1024.0 * 1024.0 * 1024.0)));
        let quant = m["details"]["quantization_level"]
            .as_str()
            .filter(|q| !q.is_empty())
            .unwrap_or(UNKNOWN_QUANT)
            .to_string();
        models.push(DetectedLocalModel {
            id: format!("ollama:{}", name),
            name: name.clone(),
            source_runtime: "ollama".into(),
            format: "Ollama/GGUF".into(),
            quant,
            size_gb,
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
    if let Some(extra) = std::env::var_os("HARNESS_MODEL_DIRS") {
        scan_dirs.extend(extra_model_dirs(&extra).into_iter().map(|p| (p, "llamacpp_dir")));
    }

    for (dir, source_tag) in scan_dirs {
        scan_gguf_dir(&dir, source_tag, 0, models);
    }
}

/// The folders `HARNESS_MODEL_DIRS` names, written as `PATH` is on this system.
fn extra_model_dirs(value: &std::ffi::OsStr) -> Vec<PathBuf> {
    std::env::split_paths(value).filter(|p| !p.as_os_str().is_empty()).collect()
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
                // Of the file itself, also where the name here is a link to it.
                let size_gb = std::fs::metadata(&path)
                    .ok()
                    .map(|m| round2(m.len() as f64 / (1024.0 * 1024.0 * 1024.0)));
                let quant = infer_quant(&fname);
                out.push(DetectedLocalModel {
                    id: format!("file:{}", fname),
                    name: fname
                        .trim_end_matches(".gguf")
                        .trim_end_matches(".basalt")
                        .to_string(),
                    source_runtime: if is_basalt { "basalt".into() } else { source_tag.into() },
                    format: if is_basalt { "Basalt".into() } else { "GGUF".into() },
                    quant,
                    size_gb,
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

const UNKNOWN_QUANT: &str = "unknown";

/// The quantisation tag written in a name, or "unknown".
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
    UNKNOWN_QUANT.to_string()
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

#[cfg(test)]
mod unknown_tests {
    use super::*;

    #[test]
    fn a_name_without_a_tag_has_an_unknown_quantisation() {
        assert_eq!(infer_quant("llama3:8b"), "unknown");
        assert_eq!(infer_quant("tiny-q8_0.gguf"), "Q8_0");
    }

    #[test]
    fn what_ollama_does_not_say_is_unknown() {
        let tags = serde_json::json!({ "models": [
            { "name": "a:1b" },
            { "name": "b:1b", "size": 0, "details": { "quantization_level": "" } },
        ]});
        for model in ollama_local_models(&tags).0 {
            assert_eq!((model.quant.as_str(), model.size_gb), ("unknown", None), "{}", model.name);
        }
    }

    #[test]
    fn memory_that_was_not_read_is_not_made_up() {
        for unified in [false, true] {
            assert_eq!(usable_for_models(0.0, 0.0, unified), 0.0);
            assert!(usable_for_models(16.0, 8.0, unified) > 0.0);
        }
    }

    #[test]
    fn extra_model_folders_are_written_like_path() {
        let folders = if cfg!(windows) { [r"C:\models", r"D:\more"] } else { ["/srv/models", "/opt/more"] };
        let joined = std::env::join_paths(folders).unwrap();
        assert_eq!(extra_model_dirs(&joined), folders.map(PathBuf::from));
        assert!(extra_model_dirs(std::ffi::OsStr::new("")).is_empty());
    }

    #[test]
    fn a_core_count_the_system_does_not_give_is_not_made_up() {
        assert_eq!(core_counts(None, 0), (0, 0));
        assert_eq!(core_counts(None, 8), (0, 8));
        assert_eq!(core_counts(Some(4), 8), (4, 8));
        // A system that was never asked for its processors lists none.
        assert_eq!(detect_cpu(&System::new()).value.logical_cores, 0);
    }

    #[test]
    fn storage_figures_are_those_of_the_disk_holding_the_folder_or_none() {
        const GB: u64 = 1024 * 1024 * 1024;
        let here = std::env::current_dir().unwrap();
        let disk = |mount: PathBuf, free: u64, kind| DiskFigures { mount, free_bytes: free * GB, total_bytes: 100 * GB, kind };
        // Another disk, nearly full and spinning: nothing of it is said.
        let other = [disk(here.join("elsewhere"), 1, "HDD")];
        let none = storage_info(Path::new("./data"), &other);
        assert_eq!((none.free_gb, none.total_gb, none.disk_kind.as_str()), (0.0, 0.0, "Unknown"));
        assert_eq!(none.warning, None);
        // A relative folder is found on its own disk, the closest mount point.
        let root = here.ancestors().last().unwrap().to_path_buf();
        let disks = [disk(root, 90, "HDD"), disk(here, 10, "SSD")];
        let found = storage_info(Path::new("./data"), &disks);
        assert_eq!((found.free_gb, found.total_gb, found.disk_kind.as_str()), (10.0, 100.0, "SSD"));
        assert!(found.warning.unwrap().contains("15%"));
        assert_eq!(found.model_dir, "./data");
    }

    #[test]
    fn a_model_file_has_its_own_size_and_tag() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::File::create(dir.path().join("plain.gguf")).unwrap().set_len(1 << 29).unwrap();
        let mut found = Vec::new();
        scan_gguf_dir(dir.path(), "llamacpp_dir", 0, &mut found);
        assert_eq!((found[0].quant.as_str(), found[0].size_gb), ("unknown", Some(0.5)));
    }
}

#[cfg(test)]
mod stored_report_tests {
    use super::*;

    /// A report saved while `recommended_channel` existed can still be read.
    #[test]
    fn an_old_os_answer_with_a_channel_still_reads() {
        let old = serde_json::json!({
            "family": "linux", "name": "l", "version": "1", "kernel": "1", "arch": "x86_64",
            "is_wsl2": false, "recommended_channel": "WhatsApp", "topology_note": "n"
        });
        let info: OsInfo = serde_json::from_value(old).unwrap();
        assert_eq!(info.family, "linux");
        assert!(serde_json::to_value(&info).unwrap().get("recommended_channel").is_none());
    }

    /// Answers holding the fields that are gone still read.
    #[test]
    fn an_older_answer_with_more_fields_still_reads() {
        let gpu: GpuDevice = serde_json::from_value(serde_json::json!({
            "vendor": "AMD", "name": "g", "vram_total_gb": 8.0, "vram_free_gb": 6.0, "unified": false,
            "primary_backend": "Vulkan", "fallback_backend": "ROCm", "driver_version": null,
            "est_bandwidth_gbps": 384.0
        }))
        .unwrap();
        assert!(gpu.vram_free_known);
        let model: DetectedLocalModel = serde_json::from_value(serde_json::json!({
            "id": "i", "name": "n", "source_runtime": "ollama", "format": "GGUF", "quant": "Q4_K_M",
            "size_gb": 1.0, "est_params_b": 4.0, "path_or_ref": "n", "license_hint": "", "endpoint": null
        }))
        .unwrap();
        assert_eq!(model.size_gb, Some(1.0));
        let budget: fit::ComputeBudget = serde_json::from_value(serde_json::json!({
            "default_profile": "Balanced", "selected_backend": "CPU", "usable_compute_gb": 8.0,
            "est_memory_bandwidth_gbps": 50.0, "picks": [], "profiles": [], "summary_plain_language": ""
        }))
        .unwrap();
        assert_eq!(budget.usable_compute_gb, 8.0);
    }
}
