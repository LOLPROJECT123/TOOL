//! Finding an installed llama-server, asking it what it supports, and
//! building its arguments. Nothing here installs or downloads anything.

use super::settings::{CACHE_RAM_MAX_MIB, DEFAULT_CACHE_RAM_MIB};
use crate::model_integrity::scanner::{read_gguf_string, read_u32_le, read_u64_le, skip_gguf_value, GgufReader};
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

/// llama.cpp reads a `config.ini` before its environment and arguments, from
/// folders named by these (checked in common/arg.cpp and common.cpp at
/// e251ff1). They are left out; off Windows the user folder is then pointed at
/// an empty one of TOOL's. The system folders in `/etc` cannot be
/// moved, so a file there means no start.
const CONFIG_ENV: &[&str] = &["APPDATA", "PROGRAMDATA", "XDG_CONFIG_HOME"];

pub(super) fn system_config_dirs() -> Vec<PathBuf> {
    if cfg!(windows) {
        return Vec::new();
    }
    vec!["/etc/llama.cpp".into(), "/etc/llama".into()]
}

/// A `config.ini` in one of `dirs`, also when it cannot be told apart from one.
pub(super) fn config_file(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join("config.ini")).find(|f| f.try_exists().unwrap_or(true))
}

pub(super) fn environment(base: Vec<(String, String)>, config_home: &Path) -> Vec<(String, String)> {
    let gpu: Vec<(String, String)> = base
        .iter()
        .filter(|(k, _)| GPU_ENV.iter().any(|n| k.eq_ignore_ascii_case(n)))
        .cloned()
        .collect();
    let mut env = crate::sandbox::scrubbed_host_env(base);
    env.retain(|(k, _)| !GPU_ENV.iter().any(|n| k.eq_ignore_ascii_case(n)));
    env.extend(gpu);
    env.retain(|(k, _)| !CONFIG_ENV.iter().any(|n| k.eq_ignore_ascii_case(n)));
    if !cfg!(windows) {
        env.push(("XDG_CONFIG_HOME".into(), config_home.to_string_lossy().into_owned()));
    }
    // Search paths keep absolute folders only.
    for (k, v) in env.iter_mut() {
        if PATH_LISTS.iter().any(|n| k.eq_ignore_ascii_case(n)) {
            let absolute = std::env::split_paths(v.as_str()).filter(|p| p.is_absolute());
            *v = std::env::join_paths(absolute).ok().and_then(|j| j.into_string().ok()).unwrap_or_default();
        }
    }
    env
}

pub(super) fn host_environment(config_home: &Path) -> Vec<(String, String)> {
    environment(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect(),
        config_home,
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
/// The second value counts the programs left out for that reason.
pub(super) fn find(dirs: &[PathBuf], excluded: &[PathBuf]) -> (Vec<PathBuf>, usize) {
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    let excluded: Vec<PathBuf> = excluded.iter().filter_map(|p| canon(p)).collect();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut hidden = 0;
    for dir in dirs.iter().filter(|d| d.is_absolute()) {
        let path = dir.join(PROGRAM_NAME);
        let Some(real) = canon(&path) else { continue };
        if !real.is_file() || !seen.insert(real.clone()) {
            continue;
        }
        if excluded.iter().any(|e| real.starts_with(e)) {
            hidden += 1;
            continue;
        }
        found.push(path);
    }
    (found, hidden)
}

/// Run `program arg` with the scrubbed environment in the neutral folder and
/// return stdout and stderr together. `None` on failure or after `timeout`.
/// Blocking.
fn probe(program: &Path, arg: &str, config_home: &Path, timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.arg(arg)
        .env_clear()
        .envs(host_environment(config_home))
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
pub(super) fn version(program: &Path, config_home: &Path, timeout: Duration) -> Option<String> {
    let out = probe(program, "--version", config_home, timeout)?;
    let line = out.lines().find(|l| l.contains("version")).or_else(|| out.lines().next())?;
    let line: String = line.trim().chars().take(120).collect();
    (!line.is_empty()).then_some(line)
}

/// The flags and variables named in the program's own `--help`.
pub(super) struct Help(String);

impl Help {
    pub(super) fn read(program: &Path, config_home: &Path, timeout: Duration) -> Option<Help> {
        probe(program, "--help", config_home, timeout).map(Help)
    }
    /// What follows the flag where the help lists it as an option. A flag that
    /// a description only mentions is not listed.
    fn option(&self, flag: &str) -> Option<&str> {
        self.0.lines().flat_map(option_column).find(|(f, _)| *f == flag).map(|(_, after)| after)
    }
    fn has(&self, flag: &str) -> bool {
        self.option(flag).is_some()
    }
    pub(super) fn has_cache_ram(&self) -> bool {
        self.has("--cache-ram")
    }
    /// The sampling settings, by their field names, whose flags are listed.
    pub(super) fn sampling(&self) -> Vec<&'static str> {
        SAMPLING_FLAGS.iter().filter(|(_, flag)| self.has(flag)).map(|(name, _)| *name).collect()
    }
    #[cfg(test)]
    pub(super) fn of(text: &str) -> Help {
        Help(text.to_string())
    }
    /// `--flash-attn` takes a value in newer builds. In older ones it is a
    /// switch that turns it on, so leaving it out means off.
    fn flash_takes_value(&self) -> bool {
        self.option("--flash-attn").is_some_and(|after| after.starts_with("[on|off|auto]"))
    }
    /// The server can log as JSON, so it can pick its port and say which.
    pub(super) fn logs_as_json(&self) -> bool {
        self.has("--log-jsonl")
    }
}

/// The flags at the start of a help line, such as `-fa, --flash-attn [..]`,
/// each with the text after it. Lines indented further continue a description.
fn option_column(line: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut rest = line.trim_start();
    if line.len() - rest.len() > 4 {
        return found;
    }
    while rest.starts_with('-') {
        let end = rest.find(|c: char| c.is_whitespace() || c == ',').unwrap_or(rest.len());
        let (flag, after) = rest.split_at(end);
        let after = after.trim_start();
        found.push((flag, after));
        match after.strip_prefix(',') {
            Some(next) => rest = next.trim_start(),
            None => break,
        }
    }
    found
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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FlashAttention {
    Auto,
    On,
    Off,
}

impl FlashAttention {
    fn flag_value(self) -> &'static str {
        match self {
            FlashAttention::Auto => "auto",
            FlashAttention::On => "on",
            FlashAttention::Off => "off",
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
    pub flash_attention: Option<FlashAttention>,
    #[serde(default)]
    pub kv_type_k: Option<KvType>,
    #[serde(default)]
    pub kv_type_v: Option<KvType>,
    /// Prompt cache in RAM, MiB. `None`: TOOL's default.
    #[serde(default)]
    pub cache_ram_mib: Option<u32>,
    /// Sampling defaults of the server, for requests that bring none of their
    /// own. `None`: as the server has it. Left out of what is written when not
    /// set, so what was recorded before these existed still reads the same.
    /// No temperature: TOOL sends its own with each message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_penalty: Option<f64>,
    /// SHA-256 of the model file as the caller saw it. A file with another
    /// hash is not started. Not passed to the program.
    #[serde(default)]
    pub sha256: Option<String>,
    /// SHA-256 of the vision file beside the model file. `None`: the server is
    /// not given one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_sha256: Option<String>,
}

pub const CONTEXT_RANGE: std::ops::RangeInclusive<u32> = 256..=1_048_576;
pub const GPU_LAYERS_MAX: u32 = 999;
pub const PARALLEL_RANGE: std::ops::RangeInclusive<u32> = 1..=16;
pub const TOP_K_RANGE: std::ops::RangeInclusive<i64> = 0..=1000;
/// For top-p and min-p.
pub const SHARE_RANGE: std::ops::RangeInclusive<f64> = 0.0..=1.0;
pub const REPEAT_PENALTY_RANGE: std::ops::RangeInclusive<f64> = 0.5..=2.0;

/// The sampling settings and the flag each one is.
const SAMPLING_FLAGS: [(&str, &str); 4] =
    [("top_k", "--top-k"), ("top_p", "--top-p"), ("min_p", "--min-p"), ("repeat_penalty", "--repeat-penalty")];

fn check_sampling(r: &StartRequest) -> Result<(), String> {
    if r.top_k.is_some_and(|k| !TOP_K_RANGE.contains(&k)) {
        return Err(format!("Top-k must be between {} and {}.", TOP_K_RANGE.start(), TOP_K_RANGE.end()));
    }
    for (name, value, range) in [
        ("Top-p", r.top_p, SHARE_RANGE),
        ("Min-p", r.min_p, SHARE_RANGE),
        ("Repeat penalty", r.repeat_penalty, REPEAT_PENALTY_RANGE),
    ] {
        if value.is_some_and(|v| !range.contains(&v)) {
            return Err(format!("{name} must be between {} and {}.", range.start(), range.end()));
        }
    }
    Ok(())
}

/// A V cache that llama.cpp can only use with flash attention on.
fn quantized_v(r: &StartRequest) -> bool {
    matches!(r.kv_type_v, Some(KvType::Q8_0 | KvType::Q4_0))
}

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
    if r.cache_ram_mib.is_some_and(|c| c > CACHE_RAM_MAX_MIB) {
        return Err(format!("Prompt cache in RAM must be between 0 and {CACHE_RAM_MAX_MIB} MiB."));
    }
    if quantized_v(r) && r.flash_attention == Some(FlashAttention::Off) {
        return Err("A quantized V cache needs flash attention. Set flash attention to auto or on, or use f16 for V.".into());
    }
    check_sampling(r)
}

pub(super) struct Arguments {
    pub args: Vec<String>,
    /// The server was told to serve `/metrics`.
    pub metrics: bool,
    /// Prompt cache the server was told to use; `None`: it was not told.
    pub cache_ram_mib: Option<u32>,
}

/// Build the whole command line. Every flag used must be in the program's own
/// help; a missing safety flag means no start. Port 0: the server picks one and
/// names it in its JSON log, for a program that `logs_as_json`.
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
    // A switch, so it has no value to pass to `set`.
    let log_as_json = port == 0;
    if let Some(c) = r.context {
        set("--ctx-size", c.to_string())?;
    }
    if let Some(g) = r.gpu_layers {
        set("--n-gpu-layers", g.to_string())?;
    }
    set("--parallel", r.parallel.unwrap_or(1).to_string())?;
    if let Some(f) = r.flash_attention {
        if help.flash_takes_value() {
            set("--flash-attn", f.flag_value().into())?;
        } else if f != FlashAttention::Auto {
            // Auto passes nothing to such a build, which leaves it off.
            return Err(missing("--flash-attn [on|off|auto]"));
        }
    }
    if quantized_v(r) && !help.flash_takes_value() {
        return Err(missing("--flash-attn [on|off|auto] (needed for a quantized V cache)"));
    }
    if let Some(k) = r.kv_type_k {
        set("--cache-type-k", k.flag_value().into())?;
    }
    if let Some(v) = r.kv_type_v {
        set("--cache-type-v", v.flag_value().into())?;
    }
    // A chosen size must be possible. TOOL's default is left out for a build
    // that has no such setting, which would otherwise not start at all.
    let cache_ram_mib = r.cache_ram_mib.or_else(|| help.has("--cache-ram").then_some(DEFAULT_CACHE_RAM_MIB));
    if let Some(mib) = cache_ram_mib {
        set("--cache-ram", mib.to_string())?;
    }
    if let Some(k) = r.top_k {
        set("--top-k", k.to_string())?;
    }
    for (flag, value) in [("--top-p", r.top_p), ("--min-p", r.min_p), ("--repeat-penalty", r.repeat_penalty)] {
        if let Some(v) = value {
            set(flag, v.to_string())?;
        }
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
    if log_as_json {
        args.push("--log-jsonl".into());
    }
    let metrics = help.has("--metrics");
    if metrics {
        args.push("--metrics".into());
    }
    Ok(Arguments { args, metrics, cache_ram_mib })
}

/// The arguments that give the server its vision file.
pub(super) fn vision_arguments(help: &Help, file: &str) -> Result<[String; 2], String> {
    if !help.has("--mmproj") {
        return Err("This llama-server does not list --mmproj in its help, so TOOL will not start it with a vision \
                    file. Update llama.cpp, or set the vision file to Off."
            .to_string());
    }
    Ok(["--mmproj".to_string(), file.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_counts_only_where_the_help_lists_it_as_an_option() {
        let help = Help(
            [
                "----- common params -----",
                "-fa,   --flash-attn [on|off|auto]      set Flash Attention use",
                "--host HOST                            see --cache-ram, --metrics and --offline",
                "                                       --no-slots, --no-agent turn these off",
                "--ui, --webui, --no-ui, --no-webui     the web page",
            ]
            .join("\r\n"),
        );
        for flag in ["-fa", "--flash-attn", "--host", "--ui", "--no-webui"] {
            assert!(help.has(flag), "{flag}");
        }
        for flag in ["--cache-ram", "--metrics", "--offline", "--no-slots", "--no-agent", "HOST"] {
            assert!(!help.has(flag), "{flag}");
        }
        assert!(help.flash_takes_value());
        let switch = Help("-fa, --flash-attn   enable it; newer: --flash-attn [on|off|auto]".to_string());
        assert!(switch.has("--flash-attn") && !switch.flash_takes_value());
    }
}

/// `name-00001-of-00003.gguf`: one part of a model split over several files.
pub(crate) fn split_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".gguf") else { return false };
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = stem.rsplit('-');
    matches!((parts.next(), parts.next(), parts.next()), (Some(n), Some("of"), Some(i)) if digits(n) && digits(i))
}

/// The `split.count` in the file's header, if it has one.
pub(super) fn split_count(path: &Path) -> std::io::Result<Option<u64>> {
    header_number(path, |key| key == "split.count")
}

/// The context length the model file's header names, if it can be read.
pub(super) fn context_length(path: &Path) -> Option<u64> {
    header_number(path, |key| key.ends_with(".context_length")).ok().flatten().filter(|n| *n > 0)
}

/// The first integer in the header whose key is `wanted`. Reads the metadata
/// only, and no more entries than a real model has.
fn header_number(path: &Path, wanted: impl Fn(&str) -> bool) -> std::io::Result<Option<u64>> {
    const MAX_KV: u64 = 4096;
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let mut r = GgufReader::open(path)?;
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    let version = read_u32_le(&mut r)?;
    let _tensors = read_u64_le(&mut r)?;
    let entries = read_u64_le(&mut r)?;
    if &magic != b"GGUF" || !matches!(version, 2 | 3) || entries > MAX_KV {
        return Err(bad());
    }
    for _ in 0..entries {
        let key = read_gguf_string(&mut r, 4096)?.ok_or_else(bad)?;
        let kind = read_u32_le(&mut r)?;
        if !wanted(&key) {
            skip_gguf_value(&mut r, kind)?;
            continue;
        }
        // Little-endian integers of any width.
        let width = match kind {
            0 | 1 => 1,
            2 | 3 => 2,
            4 | 5 => 4,
            10 | 11 => 8,
            _ => return Err(bad()),
        };
        let mut value = [0u8; 8];
        r.read_exact(&mut value[..width])?;
        return Ok(Some(u64::from_le_bytes(value)));
    }
    Ok(None)
}
