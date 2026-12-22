//! Finding an installed llama-server, asking it what it supports, and
//! building its arguments. Nothing here installs or downloads anything.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const PROGRAM_NAME: &str = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
/// `--help` of a full build is tens of KB.
const PROBE_OUTPUT_CAP: u64 = 512 * 1024;

/// GPU and library variables an installed build may need, on top of the
/// gateway's scrubbed environment. `LLAMA_ARG_*` is never passed on: those
/// variables are llama-server options.
const GPU_ENV: &[&str] = &[
    "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "CUDA_VISIBLE_DEVICES", "CUDA_DEVICE_ORDER", "CUDA_PATH",
    "HIP_VISIBLE_DEVICES", "ROCR_VISIBLE_DEVICES", "HSA_OVERRIDE_GFX_VERSION", "GGML_VK_VISIBLE_DEVICES",
    "VK_ICD_FILENAMES", "VK_DRIVER_FILES", "ONEAPI_DEVICE_SELECTOR", "ZE_AFFINITY_MASK", "XDG_RUNTIME_DIR",
];
const PATH_LISTS: &[&str] = &["PATH", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"];

pub(super) fn environment(base: Vec<(String, String)>) -> Vec<(String, String)> {
    let gpu: Vec<(String, String)> = base
        .iter()
        .filter(|(k, _)| GPU_ENV.iter().any(|n| k.eq_ignore_ascii_case(n)))
        .cloned()
        .collect();
    let mut env = crate::sandbox::scrubbed_host_env(base);
    env.retain(|(k, _)| !GPU_ENV.iter().any(|n| k.eq_ignore_ascii_case(n)));
    env.extend(gpu);
    // Search paths keep absolute folders only.
    for (k, v) in env.iter_mut() {
        if PATH_LISTS.iter().any(|n| k.eq_ignore_ascii_case(n)) {
            let absolute = std::env::split_paths(v.as_str()).filter(|p| p.is_absolute());
            *v = std::env::join_paths(absolute).ok().and_then(|j| j.into_string().ok()).unwrap_or_default();
        }
    }
    env
}

pub(super) fn host_environment() -> Vec<(String, String)> {
    environment(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect(),
    )
}

/// A current folder ordinary users cannot write to.
pub(super) fn neutral_dir() -> PathBuf {
    if !cfg!(windows) {
        return PathBuf::from("/");
    }
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Folders searched when the caller gives none: absolute PATH entries and the
/// usual places llama.cpp is put.
pub(super) fn default_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Programs").join("llama.cpp"));
        }
    } else {
        dirs.push("/usr/local/bin".into());
        dirs.push("/opt/homebrew/bin".into());
    }
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join("llama.cpp").join("build").join("bin"));
    }
    dirs
}

/// Every llama-server in `dirs`. A folder that is relative, inside one of
/// `excluded` (TOOL's data and working folders, where agents write) is skipped.
pub(super) fn find(dirs: &[PathBuf], excluded: &[PathBuf]) -> Vec<PathBuf> {
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    let excluded: Vec<PathBuf> = excluded.iter().filter_map(|p| canon(p)).collect();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for dir in dirs.iter().filter(|d| d.is_absolute()) {
        let path = dir.join(PROGRAM_NAME);
        let Some(real) = canon(&path) else { continue };
        if !real.is_file() || excluded.iter().any(|e| real.starts_with(e)) || !seen.insert(real) {
            continue;
        }
        found.push(path);
    }
    found
}

/// Run `program arg` with the scrubbed environment in the neutral folder and
/// return stdout and stderr together. `None` on failure or after `timeout`.
/// Blocking.
fn probe(program: &Path, arg: &str, timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.arg(arg)
        .env_clear()
        .envs(host_environment())
        .current_dir(neutral_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    super::process::hide_window(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let pipes: [Box<dyn Read + Send>; 2] = [Box::new(child.stdout.take()?), Box::new(child.stderr.take()?)];
    for pipe in pipes {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(PROBE_OUTPUT_CAP).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    if !status?.success() {
        return None;
    }
    let mut out = Vec::new();
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(500);
        out.extend(rx.recv_timeout(left).ok()?);
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// What the program says its version is. Unverified. Blocking.
pub(super) fn version(program: &Path, timeout: Duration) -> Option<String> {
    let out = probe(program, "--version", timeout)?;
    let line = out.lines().find(|l| l.contains("version")).or_else(|| out.lines().next())?;
    let line: String = line.trim().chars().take(120).collect();
    (!line.is_empty()).then_some(line)
}

/// The flags and variables named in the program's own `--help`.
pub(super) struct Help(String);

impl Help {
    pub(super) fn read(program: &Path, timeout: Duration) -> Option<Help> {
        probe(program, "--help", timeout).map(Help)
    }
    fn has(&self, flag: &str) -> bool {
        self.0.split(|c: char| c.is_whitespace() || c == ',').any(|t| t == flag)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum KvType {
    F16,
    Q8_0,
    Q4_0,
}

impl KvType {
    fn flag_value(self) -> &'static str {
        match self {
            KvType::F16 => "f16",
            KvType::Q8_0 => "q8_0",
            KvType::Q4_0 => "q4_0",
        }
    }
}

/// The only things a caller can choose. Unknown fields are refused, so there
/// is no way to pass an argument of one's own.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRequest {
    /// Absolute path of one of the programs found on this computer.
    pub program: String,
    /// Id of a model file TOOL has recorded.
    pub model_id: String,
    #[serde(default)]
    pub context: Option<u32>,
    #[serde(default)]
    pub gpu_layers: Option<u32>,
    #[serde(default)]
    pub parallel: Option<u32>,
    #[serde(default)]
    pub kv_type: Option<KvType>,
}

pub const CONTEXT_RANGE: std::ops::RangeInclusive<u32> = 256..=1_048_576;
pub const GPU_LAYERS_MAX: u32 = 999;
pub const PARALLEL_RANGE: std::ops::RangeInclusive<u32> = 1..=16;

pub(super) fn check_ranges(r: &StartRequest) -> Result<(), String> {
    if r.context.is_some_and(|c| !CONTEXT_RANGE.contains(&c)) {
        return Err(format!("Context size must be between {} and {}.", CONTEXT_RANGE.start(), CONTEXT_RANGE.end()));
    }
    if r.gpu_layers.is_some_and(|g| g > GPU_LAYERS_MAX) {
        return Err(format!("GPU layers must be between 0 and {GPU_LAYERS_MAX}."));
    }
    if r.parallel.is_some_and(|p| !PARALLEL_RANGE.contains(&p)) {
        return Err(format!("Parallel slots must be between {} and {}.", PARALLEL_RANGE.start(), PARALLEL_RANGE.end()));
    }
    Ok(())
}

pub(super) struct Arguments {
    pub args: Vec<String>,
    /// The server was told to serve `/metrics`.
    pub metrics: bool,
}

/// Build the whole command line. Every flag used must be in the program's own
/// help; a missing safety flag means no start.
pub(super) fn arguments(
    help: &Help,
    r: &StartRequest,
    model: &str,
    model_name: &str,
    port: u16,
) -> Result<Arguments, String> {
    let missing = |what: &str| {
        format!("This llama-server does not list {what} in its help, so TOOL will not start it. Update llama.cpp.")
    };
    if !help.0.contains("LLAMA_API_KEY") {
        return Err(missing("the LLAMA_API_KEY variable (needed to require a key)"));
    }
    let web_off = ["--no-ui", "--no-webui"]
        .into_iter()
        .find(|f| help.has(f))
        .ok_or_else(|| missing("--no-webui (needed to turn the web page off)"))?;
    let mut args: Vec<String> = vec![web_off.into()];
    let mut set = |flag: &str, value: String| -> Result<(), String> {
        if !help.has(flag) {
            return Err(missing(flag));
        }
        args.push(flag.into());
        args.push(value);
        Ok(())
    };
    set("--host", "127.0.0.1".into())?;
    set("--port", port.to_string())?;
    set("--model", model.into())?;
    if let Some(c) = r.context {
        set("--ctx-size", c.to_string())?;
    }
    if let Some(g) = r.gpu_layers {
        set("--n-gpu-layers", g.to_string())?;
    }
    set("--parallel", r.parallel.unwrap_or(1).to_string())?;
    if let Some(k) = r.kv_type {
        set("--cache-type-k", k.flag_value().into())?;
        set("--cache-type-v", k.flag_value().into())?;
    }
    // The name chats use. A comma would be read as two names.
    if help.has("--alias") && !model_name.contains(',') && !model_name.starts_with('-') {
        set("--alias", model_name.into())?;
    }
    // Off by default; said explicitly where the program has a switch for it.
    for off in ["--no-agent", "--no-ui-mcp-proxy", "--no-webui-mcp-proxy", "--no-slots", "--offline"] {
        if help.has(off) {
            args.push(off.into());
        }
    }
    let metrics = help.has("--metrics");
    if metrics {
        args.push("--metrics".into());
    }
    Ok(Arguments { args, metrics })
}
