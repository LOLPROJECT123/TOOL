//! Native sandbox policy (#56, part 1).
//!
//! One versioned schema describes what a sandboxed shell command may touch:
//! filesystem read/write/deny roots, network (only `none` exists), the exact
//! environment, and limits. The gateway derives it from `SandboxMode`
//! (`SandboxPolicy::derive`); it is never loaded from the workspace or from
//! anything a model or tool wrote. `parse_strict` exists so the schema has
//! one strict reader (unknown fields and unknown network modes are
//! rejected); no code path feeds it workspace content.
//!
//! Backends turn a validated policy into a launch with pure functions
//! (`bwrap_argv`, `seatbelt_profile`) that compile and are unit-tested on
//! every platform. A field a backend cannot enforce makes `validate` fail,
//! and the command is refused rather than run with a weaker policy.
//!
//! Written natively for this gateway; no code or policy text was copied from
//! the Apache-2.0 `@anthropic-ai/sandbox-runtime` (srt) package. See the PR
//! decision log for why srt itself is not used.

use super::{SandboxMode, SandboxTier, SandboxTierInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

pub const POLICY_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxPolicy {
    pub version: u32,
    pub filesystem: FilesystemPolicy,
    pub network: NetworkPolicy,
    /// The complete environment of the sandboxed process. Nothing else is
    /// inherited from the gateway.
    pub env: BTreeMap<String, String>,
    pub limits: Limits,
}

/// Absolute POSIX paths. Reads are allowed only under `read` and `write`
/// roots; writes only under `write`. `deny` directories are hidden (read
/// and write) even when inside an allowed root. Everything else is denied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesystemPolicy {
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub deny: Vec<String>,
}

/// Only `none` exists. Any other value fails to parse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Wall-clock limit, enforced by the gateway on every backend.
    pub timeout_secs: u64,
    /// Process-count cap. Neither bubblewrap nor sandbox-exec can enforce a
    /// per-sandbox cap, so a policy that sets it is refused on those backends.
    #[serde(default)]
    pub max_processes: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Bubblewrap,
    Seatbelt,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Backend::Bubblewrap => "bubblewrap",
            Backend::Seatbelt => "sandbox-exec (Seatbelt)",
        }
    }
}

/// System locations programs need in order to load. Read-only.
const LINUX_SYSTEM_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/alternatives",
    "/etc/localtime",
    "/etc/ssl/certs",
];

/// macOS system locations. Seatbelt matches resolved paths, so these are the
/// real (/private/...) locations. User homes, /Volumes and temp folders are
/// not listed, so they are denied by `(deny default)`.
const MACOS_SYSTEM_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library/Developer/CommandLineTools",
    "/Applications/Xcode.app/Contents/Developer",
    "/opt/homebrew",
    "/private/etc/ssl",
    "/private/var/db/timezone",
];

impl SandboxPolicy {
    /// The only way the gateway builds a policy. `workspace` must already be
    /// canonical (Seatbelt matches resolved paths).
    pub fn derive(mode: &SandboxMode, workspace: &str, backend: Backend, timeout: Duration) -> SandboxPolicy {
        let system: &[&str] = match backend {
            Backend::Bubblewrap => LINUX_SYSTEM_READ,
            Backend::Seatbelt => MACOS_SYSTEM_READ,
        };
        let mut read: Vec<String> = system.iter().map(|s| s.to_string()).collect();
        let mut write = Vec::new();
        if *mode == SandboxMode::ReadOnly {
            read.push(workspace.to_string());
        } else {
            write.push(workspace.to_string());
        }
        let path = match backend {
            Backend::Bubblewrap => "/usr/local/bin:/usr/bin:/bin",
            Backend::Seatbelt => "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
        };
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), path.to_string());
        env.insert("HOME".to_string(), workspace.to_string());
        env.insert("HF_HUB_OFFLINE".to_string(), "1".to_string());
        env.insert("DO_NOT_TRACK".to_string(), "1".to_string());
        SandboxPolicy {
            version: POLICY_VERSION,
            filesystem: FilesystemPolicy { read, write, deny: Vec::new() },
            network: NetworkPolicy::None,
            env,
            limits: Limits { timeout_secs: timeout.as_secs().max(1), max_processes: None },
        }
    }

    /// Strict reader: unknown fields, unknown network modes and a missing
    /// field are errors, then `validate` runs for `backend`.
    pub fn parse_strict(json: &str, backend: Backend) -> Result<SandboxPolicy, String> {
        let p: SandboxPolicy = serde_json::from_str(json).map_err(|e| format!("Sandbox policy rejected: {}", e))?;
        p.validate(backend)?;
        Ok(p)
    }

    /// Refuse anything the backend cannot enforce exactly.
    pub fn validate(&self, backend: Backend) -> Result<(), String> {
        if self.version != POLICY_VERSION {
            return Err(format!("Sandbox policy version {} is not supported (expected {}).", self.version, POLICY_VERSION));
        }
        let fs = &self.filesystem;
        for (kind, list) in [("read", &fs.read), ("write", &fs.write), ("deny", &fs.deny)] {
            for p in list {
                check_policy_path(p).map_err(|e| format!("Sandbox policy {} path rejected: {}", kind, e))?;
            }
        }
        for (k, v) in &self.env {
            let valid_name = !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid_name || v.contains('\0') {
                return Err(format!("Sandbox policy env entry '{}' is malformed.", k));
            }
            if super::is_secret_env_name(k) {
                return Err(format!("Sandbox policy env entry '{}' looks like a secret; secrets never enter the sandbox.", k));
            }
        }
        if self.limits.timeout_secs == 0 || self.limits.timeout_secs > 3600 {
            return Err("Sandbox policy timeout must be between 1 and 3600 seconds.".into());
        }
        if self.limits.max_processes.is_some() {
            return Err(format!(
                "Sandbox policy sets max_processes, which {} cannot enforce; refusing instead of running without it.",
                backend.name()
            ));
        }
        // network: the type has only `None`, which both backends enforce
        // (bubblewrap --unshare-all; Seatbelt (deny default) with no network allow).
        Ok(())
    }
}

/// Absolute, normalized, printable, never `/` itself, and free of the
/// characters SBPL string literals would need escaped. Refused, not
/// rewritten: a silently changed path would confine the wrong place.
fn check_policy_path(p: &str) -> Result<(), String> {
    if !p.starts_with('/') {
        return Err(format!("'{}' is not an absolute path", p));
    }
    if p == "/" {
        return Err("the filesystem root cannot be a policy root".into());
    }
    if p.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err(format!("'{}' contains a control character, quote or backslash", p.escape_debug()));
    }
    if p.ends_with('/') || p.contains("//") || p.split('/').any(|c| c == "." || c == "..") {
        return Err(format!("'{}' is not a normalized path", p));
    }
    Ok(())
}

/// bubblewrap argv (program `bwrap` first). Pure: no filesystem access.
/// Mount order: private /proc, /dev and /tmp first (so a workspace under
/// /tmp is not hidden), then read roots, then write roots, then deny.
pub fn bwrap_argv(p: &SandboxPolicy, workspace: &str, program: &str, args: &[&str]) -> Result<Vec<String>, String> {
    p.validate(Backend::Bubblewrap)?;
    let fs = &p.filesystem;
    if !fs.read.iter().chain(fs.write.iter()).any(|r| r == workspace) {
        return Err("The workspace is not a policy root; refusing.".into());
    }
    let mut v: Vec<String> = ["bwrap", "--unshare-all", "--die-with-parent", "--new-session"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut push = |a: &[&str]| v.extend(a.iter().map(|s| s.to_string()));
    push(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    for r in &fs.read {
        // System roots may be absent on some distributions; the workspace must exist.
        let op = if r == workspace { "--ro-bind" } else { "--ro-bind-try" };
        push(&[op, r, r]);
    }
    for w in &fs.write {
        push(&["--bind", w, w]);
    }
    for d in &fs.deny {
        push(&["--tmpfs", d, "--remount-ro", d]);
    }
    push(&["--chdir", workspace, "--", program]);
    push(args);
    Ok(v)
}

/// Deny-by-default SBPL profile. Pure: no filesystem access.
pub fn seatbelt_profile(p: &SandboxPolicy) -> Result<String, String> {
    p.validate(Backend::Seatbelt)?;
    let fs = &p.filesystem;
    let mut s = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec)\n\
         (allow process-fork)\n\
         (allow signal (target same-sandbox))\n\
         (allow process-info* (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow file-read-metadata)\n\
         (allow mach-lookup (global-name \"com.apple.system.opendirectoryd.libinfo\"))\n\
         (allow file-read* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/random\") (literal \"/dev/urandom\"))\n\
         (allow file-write-data (literal \"/dev/null\"))\n",
    );
    for r in &fs.read {
        s.push_str(&format!("(allow file-read* (subpath \"{}\"))\n", r));
    }
    for w in &fs.write {
        s.push_str(&format!("(allow file-read* file-write* (subpath \"{}\"))\n", w));
    }
    // Later rules win in SBPL, so deny comes last.
    for d in &fs.deny {
        s.push_str(&format!("(deny file-read* file-write* (subpath \"{}\"))\n", d));
    }
    Ok(s)
}

/// sandbox-exec argv (program `/usr/bin/sandbox-exec` first). Pure.
pub fn seatbelt_argv(p: &SandboxPolicy, program: &str, args: &[&str]) -> Result<Vec<String>, String> {
    let profile = seatbelt_profile(p)?;
    let mut v = vec!["/usr/bin/sandbox-exec".to_string(), "-p".to_string(), profile, program.to_string()];
    v.extend(args.iter().map(|s| s.to_string()));
    Ok(v)
}

/// What the host offers. Injectable so tier selection (and refusal) is
/// tested on every platform.
#[derive(Debug, Clone)]
pub struct HostProbe {
    pub os: String,
    pub has_bwrap: bool,
    pub has_seatbelt: bool,
}

impl HostProbe {
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub fn current() -> HostProbe {
        let os = std::env::consts::OS.to_string();
        let has_bwrap = os == "linux"
            && std::process::Command::new("bwrap")
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        let has_seatbelt = os == "macos" && Path::new("/usr/bin/sandbox-exec").exists();
        HostProbe { os, has_bwrap, has_seatbelt }
    }
}

const REFUSED_NOTE: &str = "Shell commands are refused on this host, never run unconfined. The built-in file read/write/edit/search tools still work; they run in the gateway and are confined by path checks.";

/// Tier for non-Windows hosts (Windows always uses AppContainer; see
/// `active_sandbox_tier`). Without an OS sandbox the tier is
/// `PolicyOnlyFallback`, under which `run_isolated` refuses every command.
pub fn select_tier(probe: &HostProbe) -> SandboxTierInfo {
    let fallback = |why: &str| SandboxTierInfo {
        tier: SandboxTier::PolicyOnlyFallback,
        platform: probe.os.clone(),
        filesystem_confined: false,
        network_isolated: false,
        verified_on_platform: false,
        notes: format!("{} {}", why, REFUSED_NOTE),
    };
    match probe.os.as_str() {
        "linux" if probe.has_bwrap => SandboxTierInfo {
            tier: SandboxTier::LinuxBubblewrap,
            platform: "linux".into(),
            filesystem_confined: true,
            network_isolated: true,
            verified_on_platform: false, // Untested: no Linux host was available
            notes: "UNTESTED: Linux bubblewrap (--unshare-all, so no network). Only the workspace plus read-only system directories (/usr, /bin, /sbin, /lib*, a few /etc files) are mounted, so home directories are not visible; writes only in the workspace (none in read-only mode) and a private /tmp. If bubblewrap fails to start, the command fails; it is never retried unconfined. This profile has not been run on Linux yet.".into(),
        },
        "linux" => fallback("bubblewrap (bwrap) was not found in PATH, so there is no OS sandbox. Install it (for example `sudo apt install bubblewrap`) to run shell commands."),
        "macos" if probe.has_seatbelt => SandboxTierInfo {
            tier: SandboxTier::MacosSeatbelt,
            platform: "macos".into(),
            filesystem_confined: true,
            network_isolated: true,
            verified_on_platform: false, // Untested: no macOS host was available
            notes: "UNTESTED: macOS Seatbelt (sandbox-exec) with a deny-by-default profile. File contents are readable only in the workspace and system folders (/usr, /bin, /sbin, /System, developer tools, Homebrew); writes only in the workspace (none in read-only mode); no network. File names and sizes elsewhere stay visible so path lookups work. This profile has not been run on macOS yet.".into(),
        },
        "macos" => fallback("/usr/bin/sandbox-exec was not found, so there is no OS sandbox."),
        _ => fallback("There is no OS sandbox for this platform."),
    }
}

/// Build the launch for the bubblewrap / Seatbelt tiers from the derived
/// policy. Any other tier (including `PolicyOnlyFallback`) is refused here:
/// nothing runs without an OS sandbox.
pub(crate) fn isolated_command(
    tier: &SandboxTier,
    mode: &SandboxMode,
    workspace_dir: &Path,
    parts: &[&str],
    extra_env: &[(String, String)],
    timeout: Duration,
) -> Result<tokio::process::Command, String> {
    let backend = match tier {
        SandboxTier::LinuxBubblewrap => Backend::Bubblewrap,
        SandboxTier::MacosSeatbelt => Backend::Seatbelt,
        SandboxTier::PolicyOnlyFallback => {
            return Err(format!("Not run: there is no OS sandbox on this host. {}", REFUSED_NOTE))
        }
        SandboxTier::WindowsAppContainer => {
            return Err("Not run: the AppContainer tier is launched separately and is not available here.".into())
        }
    };
    let ws = std::fs::canonicalize(workspace_dir)
        .map_err(|e| format!("Not run: workspace unavailable: {}", e))?
        .to_string_lossy()
        .into_owned();
    let mut policy = SandboxPolicy::derive(mode, &ws, backend, timeout);
    // Extra entries (git hardening) go through the same validation as the
    // rest of the environment.
    policy.env.extend(extra_env.iter().cloned());
    let argv = match backend {
        Backend::Bubblewrap => bwrap_argv(&policy, &ws, parts[0], &parts[1..]),
        Backend::Seatbelt => seatbelt_argv(&policy, parts[0], &parts[1..]),
    }
    .map_err(|e| format!("Not run: {}", e))?;
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&ws)
        .env_clear()
        .envs(&policy.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}
