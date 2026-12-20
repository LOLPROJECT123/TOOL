//! External-agent adapter registry — Pi first (issue #31).
//!
//! Provides a unified `ExternalAgentAdapter` trait, `ExternalAgentRegistry`, and
//! OS-sandboxed launcher (`spawn_sandboxed_external_agent`) for Pi, Claude Code, and Codex:
//! - Routes BYOK through the local loopback gateway (`/v1`) with sanitized env (no raw
//!   provider API keys ever enter child process environments).
//! - Sets `HOME` to a dedicated per-session sandbox home directory (never `workspace_dir`,
//!   so agent dotfiles/caches do not pollute the user's git workspace).
//! - Spawns external agents through `crate::sandbox::run_isolated` (`WindowsAppContainer`,
//!   `LinuxBubblewrap`, or `MacosSeatbelt`), failing closed if no OS sandbox is available.
//!   Advisory env vars (`PI_OFFLINE=1`, `HTTP_PROXY=http://127.0.0.1:0`) are defense-in-depth
//!   hints only; real filesystem and network isolation is enforced by the OS sandbox.
//! - Disables Pi extensions by default (`--no-extensions`). Opt-in extension paths are
//!   validated against `workspace_dir` and execute under the same OS sandbox boundary as
//!   the agent process (no separate per-extension plugin sandbox is claimed).
//! - Tool schemas and aliasing are owned by the canonical tool-call layer (issue #63 / PR #74),
//!   not duplicated here.

use crate::egress::redact_secrets_and_pii;
use crate::providers::is_third_party_api;
use crate::sandbox::{
    active_sandbox_tier, resolve_confined_path, run_isolated, SandboxMode, SandboxTier,
    SandboxTierInfo,
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionConfinementPolicy {
    /// Default false: Pi extensions are disabled via `--no-extensions` by default.
    pub extensions_enabled: bool,
    /// Optional workspace-confined extension paths (only honored when `extensions_enabled == true`).
    pub allowed_extension_paths: Vec<String>,
}

impl Default for ExtensionConfinementPolicy {
    fn default() -> Self {
        Self {
            extensions_enabled: false,
            allowed_extension_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgentLaunchReq {
    pub adapter_id: String, // pi | claude_code | codex
    pub session_id: String,
    pub resume_session_id: Option<String>,
    pub provider: String,
    pub model_id: String,
    pub local_only: bool,
    pub gateway_port: u16,
    pub workspace_dir: PathBuf,
    /// Dedicated home directory for agent dotfiles/caches (must NOT be `workspace_dir`).
    #[serde(default)]
    pub sandbox_home_dir: Option<PathBuf>,
    #[serde(default)]
    pub extension_policy: ExtensionConfinementPolicy,
}

/// Sanitized launch plan ready for OS-sandboxed execution (never contains raw BYOK API keys).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SanitizedLaunchSpec {
    pub adapter_id: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub home_dir: PathBuf,
    pub network_denied: bool,
    pub extensions_disabled: bool,
    pub extension_isolation_note: String,
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgentAdapterInfo {
    pub id: String,
    pub display_name: String,
    pub binary_name: String,
    pub supports_session_resume: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgentRunResult {
    pub adapter_id: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub sandbox_tier: SandboxTierInfo,
    pub os_network_isolated: bool,
    pub os_filesystem_confined: bool,
}

pub trait ExternalAgentAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn binary_name(&self) -> &'static str;
    fn supports_session_resume(&self) -> bool;
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec>;
}

fn resolve_sandbox_home(req: &ExternalAgentLaunchReq) -> Result<PathBuf> {
    let home = req.sandbox_home_dir.clone().unwrap_or_else(|| {
        let safe_sid: String = req
            .session_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        std::env::temp_dir()
            .join("harnessd-agent-homes")
            .join(if safe_sid.is_empty() { "default" } else { &safe_sid })
    });
    if home == req.workspace_dir {
        return Err(anyhow!(
            "sandbox_home_dir must not equal workspace_dir (keeps agent dotfiles out of workspace)"
        ));
    }
    Ok(home)
}

fn build_base_sanitized_env(
    req: &ExternalAgentLaunchReq,
    home_dir: &Path,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        env.insert("SystemRoot".into(), sys_root.clone());
        env.insert("PATH".into(), format!(r"{}\System32;{}", sys_root, sys_root));
        env.insert("USERPROFILE".into(), home_dir.to_string_lossy().to_string());
    }
    #[cfg(not(target_os = "windows"))]
    {
        env.insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into());
    }
    env.insert("HOME".into(), home_dir.to_string_lossy().to_string());
    env.insert("DO_NOT_TRACK".into(), "1".into());
    env.insert("HF_HUB_OFFLINE".into(), "1".into());
    // Route model calls through the local loopback gateway proxy; never pass raw BYOK keys.
    env.insert(
        "OPENAI_BASE_URL".into(),
        format!("http://127.0.0.1:{}/v1", req.gateway_port),
    );
    if req.local_only {
        // Defense-in-depth advisory hints (real egress denial is enforced by the OS sandbox).
        env.insert("PI_OFFLINE".into(), "1".into());
        env.insert("HTTP_PROXY".into(), "http://127.0.0.1:0".into());
        env.insert("HTTPS_PROXY".into(), "http://127.0.0.1:0".into());
        env.insert("ALL_PROXY".into(), "http://127.0.0.1:0".into());
        env.insert("NO_PROXY".into(), "127.0.0.1,localhost".into());
    }
    env
}

fn validate_and_resolve_extensions(
    workspace_dir: &Path,
    policy: &ExtensionConfinementPolicy,
) -> Result<Vec<PathBuf>> {
    if !policy.extensions_enabled {
        return Ok(Vec::new());
    }
    let mut resolved = Vec::new();
    for raw in &policy.allowed_extension_paths {
        let p = resolve_confined_path(workspace_dir, raw).map_err(|e| {
            anyhow!(
                "Extension path '{}' rejected by workspace path validation: {}",
                raw,
                e
            )
        })?;
        resolved.push(p);
    }
    Ok(resolved)
}

/// Primary external-agent backend: Pi coding agent sidecar.
pub struct PiAdapter;

impl ExternalAgentAdapter for PiAdapter {
    fn id(&self) -> &'static str {
        "pi"
    }

    fn display_name(&self) -> &'static str {
        "Pi Coding Agent (Sidecar)"
    }

    fn binary_name(&self) -> &'static str {
        "pi"
    }

    fn supports_session_resume(&self) -> bool {
        true
    }

    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        if req.local_only && is_third_party_api(&req.provider) {
            return Err(anyhow!(
                "Local Only mode denies Pi external network provider '{}'. Switch to a local model or disable Local Only.",
                req.provider
            ));
        }

        let home_dir = resolve_sandbox_home(req)?;
        let confined_exts =
            validate_and_resolve_extensions(&req.workspace_dir, &req.extension_policy)?;

        let session_ref = req
            .resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&req.session_id);

        let mut args = vec![
            "--model".into(),
            req.model_id.clone(),
            "--provider".into(),
            "openai-compat".into(),
            "--session".into(),
            session_ref.to_string(),
            "--no-approve".into(),
        ];

        let (extensions_disabled, extension_isolation_note) = if !req.extension_policy.extensions_enabled
        {
            args.push("--no-extensions".into());
            (
                true,
                "Extensions disabled via --no-extensions.".to_string(),
            )
        } else {
            for ext in &confined_exts {
                args.push("--extension".into());
                args.push(ext.to_string_lossy().to_string());
            }
            (
                false,
                "Extension paths validated inside workspace; extensions execute inside the same OS sandbox boundary as the agent process (no separate plugin sandbox).".to_string(),
            )
        };

        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req, &home_dir),
            cwd: req.workspace_dir.clone(),
            home_dir,
            network_denied: req.local_only,
            extensions_disabled,
            extension_isolation_note,
            resume_session_id: req.resume_session_id.clone(),
        })
    }
}

pub struct ClaudeCodeAdapter;
impl ExternalAgentAdapter for ClaudeCodeAdapter {
    fn id(&self) -> &'static str {
        "claude_code"
    }
    fn display_name(&self) -> &'static str {
        "Claude Code (External)"
    }
    fn binary_name(&self) -> &'static str {
        "claude"
    }
    fn supports_session_resume(&self) -> bool {
        true
    }
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        if req.local_only && is_third_party_api(&req.provider) {
            return Err(anyhow!(
                "Local Only mode denies external API provider '{}'.",
                req.provider
            ));
        }
        let home_dir = resolve_sandbox_home(req)?;
        let mut args = vec!["--model".into(), req.model_id.clone()];
        if let Some(ref r) = req.resume_session_id {
            if !r.trim().is_empty() {
                args.push("--resume".into());
                args.push(r.trim().to_string());
            }
        }
        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req, &home_dir),
            cwd: req.workspace_dir.clone(),
            home_dir,
            network_denied: req.local_only,
            extensions_disabled: true,
            extension_isolation_note: "External adapter runs inside OS sandbox boundary.".into(),
            resume_session_id: req.resume_session_id.clone(),
        })
    }
}

pub struct CodexAdapter;
impl ExternalAgentAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }
    fn display_name(&self) -> &'static str {
        "Codex CLI (External)"
    }
    fn binary_name(&self) -> &'static str {
        "codex"
    }
    fn supports_session_resume(&self) -> bool {
        true
    }
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        if req.local_only && is_third_party_api(&req.provider) {
            return Err(anyhow!(
                "Local Only mode denies external API provider '{}'.",
                req.provider
            ));
        }
        let home_dir = resolve_sandbox_home(req)?;
        let mut args = vec!["--model".into(), req.model_id.clone()];
        if let Some(ref r) = req.resume_session_id {
            if !r.trim().is_empty() {
                args.push("resume".into());
                args.push(r.trim().to_string());
            }
        }
        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req, &home_dir),
            cwd: req.workspace_dir.clone(),
            home_dir,
            network_denied: req.local_only,
            extensions_disabled: true,
            extension_isolation_note: "External adapter runs inside OS sandbox boundary.".into(),
            resume_session_id: req.resume_session_id.clone(),
        })
    }
}

pub struct ZalyAdapter;
impl ExternalAgentAdapter for ZalyAdapter {
    fn id(&self) -> &'static str {
        "zaly"
    }
    fn display_name(&self) -> &'static str {
        "Zaly Coding Agent (External)"
    }
    fn binary_name(&self) -> &'static str {
        "zaly"
    }
    fn supports_session_resume(&self) -> bool {
        true
    }
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        if req.local_only && is_third_party_api(&req.provider) {
            return Err(anyhow!(
                "Local Only mode denies Zaly external API provider '{}'.",
                req.provider
            ));
        }
        let home_dir = resolve_sandbox_home(req)?;
        let session_ref = req
            .resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&req.session_id);
        let args = vec![
            "--model".into(),
            req.model_id.clone(),
            "--session".into(),
            session_ref.to_string(),
        ];
        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req, &home_dir),
            cwd: req.workspace_dir.clone(),
            home_dir,
            network_denied: req.local_only,
            extensions_disabled: true,
            extension_isolation_note: "Zaly adapter runs inside OS sandbox boundary.".into(),
            resume_session_id: req.resume_session_id.clone(),
        })
    }
}

/// Spawn a `SanitizedLaunchSpec` inside the real OS sandbox (`crate::sandbox::run_isolated`).
///
/// Fails closed if no OS sandbox tier is available (`SandboxTier::PolicyOnlyFallback`),
/// ensuring external agents never execute unconfined on the host.
pub async fn spawn_sandboxed_external_agent(
    spec: &SanitizedLaunchSpec,
    timeout: Duration,
) -> Result<ExternalAgentRunResult> {
    let tier_info = active_sandbox_tier();
    if tier_info.tier == SandboxTier::PolicyOnlyFallback {
        return Err(anyhow!(
            "Refusing to launch external agent '{}': no OS sandbox available on this host ({}).",
            spec.adapter_id,
            tier_info.notes
        ));
    }
    if spec.network_denied && !tier_info.network_isolated {
        return Err(anyhow!(
            "Refusing to launch external agent '{}' in Local Only mode: OS sandbox tier {:?} does not enforce network isolation.",
            spec.adapter_id,
            tier_info.tier
        ));
    }

    let mut owned_parts: Vec<String> = Vec::with_capacity(1 + spec.args.len());
    owned_parts.push(spec.program.clone());
    owned_parts.extend(spec.args.iter().cloned());
    let part_refs: Vec<&str> = owned_parts.iter().map(String::as_str).collect();

    let out = run_isolated(
        &tier_info.tier,
        &SandboxMode::WorkspaceWrite,
        &spec.cwd,
        &part_refs,
        timeout,
    )
    .await
    .map_err(|e| anyhow!("Sandboxed external agent launch failed: {}", e))?;

    let (clean_stdout, _) = redact_secrets_and_pii(&String::from_utf8_lossy(&out.stdout));
    let (clean_stderr, _) = redact_secrets_and_pii(&String::from_utf8_lossy(&out.stderr));

    Ok(ExternalAgentRunResult {
        adapter_id: spec.adapter_id.clone(),
        exit_code: out.exit_code,
        timed_out: out.timed_out,
        stdout: clean_stdout,
        stderr: clean_stderr,
        os_network_isolated: tier_info.network_isolated,
        os_filesystem_confined: tier_info.filesystem_confined,
        sandbox_tier: tier_info,
    })
}

/// Registry of external-agent adapters (Pi first, plus Claude Code & Codex).
pub struct ExternalAgentRegistry {
    adapters: Vec<Box<dyn ExternalAgentAdapter>>,
}

impl Default for ExternalAgentRegistry {
    fn default() -> Self {
        Self {
            adapters: vec![
                Box::new(PiAdapter),
                Box::new(ClaudeCodeAdapter),
                Box::new(CodexAdapter),
                Box::new(ZalyAdapter),
            ],
        }
    }
}

impl ExternalAgentRegistry {
    pub fn list_adapters(&self) -> Vec<ExternalAgentAdapterInfo> {
        self.adapters
            .iter()
            .map(|a| ExternalAgentAdapterInfo {
                id: a.id().into(),
                display_name: a.display_name().into(),
                binary_name: a.binary_name().into(),
                supports_session_resume: a.supports_session_resume(),
            })
            .collect()
    }

    pub fn plan_launch(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        let adapter = self
            .adapters
            .iter()
            .find(|a| a.id() == req.adapter_id)
            .ok_or_else(|| anyhow!("Unknown external agent adapter '{}'.", req.adapter_id))?;
        adapter.build_launch_spec(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn local_only_denies_third_party_providers_and_uses_correct_pi_flags_and_separate_home() {
        let dir = tempdir().unwrap();
        let reg = ExternalAgentRegistry::default();
        let list = reg.list_adapters();
        assert_eq!(list[0].id, "pi");
        assert!(list.iter().any(|a| a.id == "zaly"));
        assert!(list[0].supports_session_resume);

        // 1. Third-party provider under Local Only is hard-denied
        let denied = reg.plan_launch(&ExternalAgentLaunchReq {
            adapter_id: "pi".into(),
            session_id: "s1".into(),
            resume_session_id: None,
            provider: "claude".into(),
            model_id: "claude-sonnet".into(),
            local_only: true,
            gateway_port: 7700,
            workspace_dir: dir.path().to_path_buf(),
            sandbox_home_dir: None,
            extension_policy: ExtensionConfinementPolicy::default(),
        });
        assert!(denied.is_err());

        // 2. Setting sandbox_home_dir == workspace_dir is rejected
        let bad_home = reg.plan_launch(&ExternalAgentLaunchReq {
            adapter_id: "pi".into(),
            session_id: "s1".into(),
            resume_session_id: None,
            provider: "ollama".into(),
            model_id: "qwen3-8b".into(),
            local_only: true,
            gateway_port: 7700,
            workspace_dir: dir.path().to_path_buf(),
            sandbox_home_dir: Some(dir.path().to_path_buf()),
            extension_policy: ExtensionConfinementPolicy::default(),
        });
        assert!(bad_home.is_err());

        // 3. Valid Local Only Pi launch uses --session, --no-approve, --no-extensions, separate HOME
        let spec = reg
            .plan_launch(&ExternalAgentLaunchReq {
                adapter_id: "pi".into(),
                session_id: "s1".into(),
                resume_session_id: Some("pi-sess-42".into()),
                provider: "ollama".into(),
                model_id: "qwen3-8b".into(),
                local_only: true,
                gateway_port: 7700,
                workspace_dir: dir.path().to_path_buf(),
                sandbox_home_dir: None,
                extension_policy: ExtensionConfinementPolicy::default(),
            })
            .unwrap();
        assert!(spec.network_denied);
        assert!(spec.extensions_disabled);
        assert_ne!(spec.home_dir, dir.path());
        assert_ne!(
            spec.env.get("HOME").map(String::as_str),
            Some(dir.path().to_string_lossy().as_ref())
        );
        assert!(!spec.env.contains_key("OPENAI_API_KEY"));
        assert!(!spec.env.contains_key("ANTHROPIC_API_KEY"));
        assert!(spec.args.contains(&"--session".to_string()));
        assert!(spec.args.contains(&"pi-sess-42".to_string()));
        assert!(spec.args.contains(&"--no-approve".to_string()));
        assert!(spec.args.contains(&"--no-extensions".to_string()));
    }

    #[test]
    fn pi_extension_path_validation_blocks_workspace_escapes_and_reports_honest_note() {
        let parent = tempdir().unwrap();
        let ws = parent.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let reg = ExternalAgentRegistry::default();

        // Escaping extension path is refused
        let escaped = reg.plan_launch(&ExternalAgentLaunchReq {
            adapter_id: "pi".into(),
            session_id: "s2".into(),
            resume_session_id: None,
            provider: "ollama".into(),
            model_id: "qwen3-8b".into(),
            local_only: true,
            gateway_port: 7700,
            workspace_dir: ws.clone(),
            sandbox_home_dir: None,
            extension_policy: ExtensionConfinementPolicy {
                extensions_enabled: true,
                allowed_extension_paths: vec!["../evil-plugin.js".into()],
            },
        });
        assert!(escaped.is_err());

        // Workspace-confined extension path is accepted with honest isolation note
        let ext_file = ws.join("plugins").join("safe.js");
        std::fs::create_dir_all(ext_file.parent().unwrap()).unwrap();
        std::fs::write(&ext_file, "// safe").unwrap();
        let spec = reg
            .plan_launch(&ExternalAgentLaunchReq {
                adapter_id: "pi".into(),
                session_id: "s2".into(),
                resume_session_id: None,
                provider: "ollama".into(),
                model_id: "qwen3-8b".into(),
                local_only: true,
                gateway_port: 7700,
                workspace_dir: ws,
                sandbox_home_dir: None,
                extension_policy: ExtensionConfinementPolicy {
                    extensions_enabled: true,
                    allowed_extension_paths: vec!["plugins/safe.js".into()],
                },
            })
            .unwrap();
        assert!(!spec.extensions_disabled);
        assert!(spec.extension_isolation_note.contains("no separate plugin sandbox"));
    }

    #[tokio::test]
    async fn spawn_sandboxed_external_agent_executes_inside_real_os_sandbox() {
        let ws = tempdir().unwrap();
        let home = tempdir().unwrap();
        let tier = active_sandbox_tier();
        if tier.tier == SandboxTier::PolicyOnlyFallback {
            // Host has no OS sandbox; verify fail-closed refusal
            let spec = SanitizedLaunchSpec {
                adapter_id: "pi".into(),
                program: "echo".into(),
                args: vec!["hello".into()],
                env: BTreeMap::new(),
                cwd: ws.path().to_path_buf(),
                home_dir: home.path().to_path_buf(),
                network_denied: true,
                extensions_disabled: true,
                extension_isolation_note: "disabled".into(),
                resume_session_id: None,
            };
            assert!(spawn_sandboxed_external_agent(&spec, Duration::from_secs(5))
                .await
                .is_err());
            return;
        }

        #[cfg(target_os = "windows")]
        let (prog, args) = ("cmd", vec!["/C".into(), "echo".into(), "sandboxed_ok".into()]);
        #[cfg(not(target_os = "windows"))]
        let (prog, args) = ("echo", vec!["sandboxed_ok".into()]);

        let spec = SanitizedLaunchSpec {
            adapter_id: "pi".into(),
            program: prog.into(),
            args,
            env: BTreeMap::new(),
            cwd: ws.path().to_path_buf(),
            home_dir: home.path().to_path_buf(),
            network_denied: true,
            extensions_disabled: true,
            extension_isolation_note: "disabled".into(),
            resume_session_id: None,
        };

        let res = spawn_sandboxed_external_agent(&spec, Duration::from_secs(10))
            .await
            .expect("OS-sandboxed spawn succeeds");
        assert_eq!(res.exit_code, Some(0));
        assert!(res.stdout.contains("sandboxed_ok"));
        assert!(res.os_network_isolated);
        assert!(res.os_filesystem_confined);
    }
}
