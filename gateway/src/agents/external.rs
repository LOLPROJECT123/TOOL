//! External-agent adapter registry — Pi first (issue #31).
//!
//! Provides a unified `ExternalAgentAdapter` trait + `ExternalAgentRegistry` for Pi,
//! Claude Code, Codex, and custom external agents:
//! - Routes BYOK through the local loopback gateway (`/v1`) with `env_clear()` so raw
//!   provider keys never enter child process environments.
//! - Enforces Local Only mode: blocks third-party providers and null-routes direct egress
//!   (`HTTP_PROXY=http://127.0.0.1:0`, `HTTPS_PROXY=http://127.0.0.1:0`, `PI_OFFLINE=1`).
//! - Confines Pi extensions/plugins (default-disabled via `--no-extensions` since Pi plugins
//!   are not sandboxed; opt-in paths must resolve strictly inside the workspace).
//! - Exposes a minimal Oppi/Pi tool contract strictly under 1,000 fixed tokens.

use crate::providers::is_third_party_api;
use crate::sandbox::resolve_confined_path;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Minimal Oppi/Pi 4-tool contract (<1k fixed tokens) to minimize prompt overhead.
pub fn minimal_pi_tool_contract() -> serde_json::Value {
    serde_json::json!([
        { "name": "read", "args": { "path": "str", "start_line": "int?", "end_line": "int?" } },
        { "name": "edit", "args": { "path": "str", "anchor": "line:hash", "replacement": "str" } },
        { "name": "write", "args": { "path": "str", "content": "str" } },
        { "name": "bash", "args": { "cmd": "str", "timeout_ms": "int?" } }
    ])
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionConfinementPolicy {
    /// Default false: Pi plugins/extensions are not OS-sandboxed and are disabled by default.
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
    pub adapter_id: String, // pi | claude_code | codex | custom
    pub session_id: String,
    pub resume_session_id: Option<String>,
    pub provider: String,
    pub model_id: String,
    pub local_only: bool,
    pub gateway_port: u16,
    pub workspace_dir: PathBuf,
    pub extension_policy: ExtensionConfinementPolicy,
}

/// Sanitized launch plan ready for subprocess spawn (never contains raw BYOK API keys).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SanitizedLaunchSpec {
    pub adapter_id: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub network_denied: bool,
    pub extensions_confined: bool,
    pub resume_session_id: Option<String>,
}

pub trait ExternalAgentAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn binary_name(&self) -> &'static str;
    fn supports_session_resume(&self) -> bool;
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec>;
}

fn build_base_sanitized_env(req: &ExternalAgentLaunchReq) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        env.insert("SystemRoot".into(), sys_root.clone());
        env.insert("PATH".into(), format!(r"{}\System32;{}", sys_root, sys_root));
    }
    #[cfg(not(target_os = "windows"))]
    {
        env.insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into());
    }
    env.insert("HOME".into(), req.workspace_dir.to_string_lossy().to_string());
    env.insert("DO_NOT_TRACK".into(), "1".into());
    env.insert("HF_HUB_OFFLINE".into(), "1".into());
    // Route all model calls through the local loopback gateway proxy; never pass raw BYOK keys!
    env.insert(
        "OPENAI_BASE_URL".into(),
        format!("http://127.0.0.1:{}/v1", req.gateway_port),
    );
    if req.local_only {
        // Hard deny direct external network egress in Local Only mode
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
        let p = resolve_confined_path(workspace_dir, raw)
            .map_err(|e| anyhow!("Extension path '{}' rejected by workspace confinement: {}", raw, e))?;
        resolved.push(p);
    }
    Ok(resolved)
}

/// Primary external-agent backend: Pi coding agent sidecar (sandboxed BYOK, egress-enforced,
/// session-resumable, extensions disabled/confined by default).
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

        let confined_exts = validate_and_resolve_extensions(&req.workspace_dir, &req.extension_policy)?;
        let mut args = vec![
            "--model".into(),
            req.model_id.clone(),
            "--provider".into(),
            "openai-compat".into(),
        ];

        if let Some(ref resume_id) = req.resume_session_id {
            if !resume_id.trim().is_empty() {
                args.push("--resume".into());
                args.push(resume_id.trim().to_string());
            }
        }

        if !req.extension_policy.extensions_enabled {
            // Pi plugins are NOT sandboxed — disable them by default.
            args.push("--no-extensions".into());
        } else {
            args.push("--no-default-extensions".into());
            for ext in &confined_exts {
                args.push("--extension".into());
                args.push(ext.to_string_lossy().to_string());
            }
        }

        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req),
            cwd: req.workspace_dir.clone(),
            network_denied: req.local_only,
            extensions_confined: true,
            resume_session_id: req.resume_session_id.clone(),
        })
    }
}

pub struct ClaudeCodeAdapter;
impl ExternalAgentAdapter for ClaudeCodeAdapter {
    fn id(&self) -> &'static str { "claude_code" }
    fn display_name(&self) -> &'static str { "Claude Code (External)" }
    fn binary_name(&self) -> &'static str { "claude" }
    fn supports_session_resume(&self) -> bool { true }
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        if req.local_only && is_third_party_api(&req.provider) {
            return Err(anyhow!("Local Only mode denies external API provider '{}'.", req.provider));
        }
        let mut args = vec!["--model".into(), req.model_id.clone()];
        if let Some(ref r) = req.resume_session_id {
            args.push("--resume".into());
            args.push(r.clone());
        }
        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req),
            cwd: req.workspace_dir.clone(),
            network_denied: req.local_only,
            extensions_confined: true,
            resume_session_id: req.resume_session_id.clone(),
        })
    }
}

pub struct CodexAdapter;
impl ExternalAgentAdapter for CodexAdapter {
    fn id(&self) -> &'static str { "codex" }
    fn display_name(&self) -> &'static str { "Codex CLI (External)" }
    fn binary_name(&self) -> &'static str { "codex" }
    fn supports_session_resume(&self) -> bool { true }
    fn build_launch_spec(&self, req: &ExternalAgentLaunchReq) -> Result<SanitizedLaunchSpec> {
        if req.local_only && is_third_party_api(&req.provider) {
            return Err(anyhow!("Local Only mode denies external API provider '{}'.", req.provider));
        }
        let mut args = vec!["--model".into(), req.model_id.clone()];
        if let Some(ref r) = req.resume_session_id {
            args.push("resume".into());
            args.push(r.clone());
        }
        Ok(SanitizedLaunchSpec {
            adapter_id: self.id().into(),
            program: self.binary_name().into(),
            args,
            env: build_base_sanitized_env(req),
            cwd: req.workspace_dir.clone(),
            network_denied: req.local_only,
            extensions_confined: true,
            resume_session_id: req.resume_session_id.clone(),
        })
    }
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
            ],
        }
    }
}

impl ExternalAgentRegistry {
    pub fn list_ids(&self) -> Vec<&'static str> {
        self.adapters.iter().map(|a| a.id()).collect()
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
    fn local_only_denies_pi_network_and_third_party_providers() {
        let dir = tempdir().unwrap();
        let reg = ExternalAgentRegistry::default();
        assert_eq!(reg.list_ids()[0], "pi");
        assert!(PiAdapter.display_name().contains("Pi"));
        assert!(PiAdapter.supports_session_resume());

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
            extension_policy: ExtensionConfinementPolicy::default(),
        });
        assert!(denied.is_err());

        // 2. Local model under Local Only succeeds with network null-routed, no raw keys,
        //    --no-extensions enabled by default, and session resume wired.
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
                extension_policy: ExtensionConfinementPolicy::default(),
            })
            .unwrap();
        assert!(spec.network_denied);
        assert_eq!(spec.env.get("PI_OFFLINE").map(String::as_str), Some("1"));
        assert_eq!(spec.env.get("HTTPS_PROXY").map(String::as_str), Some("http://127.0.0.1:0"));
        assert!(!spec.env.contains_key("OPENAI_API_KEY"));
        assert!(!spec.env.contains_key("ANTHROPIC_API_KEY"));
        assert!(spec.args.contains(&"--no-extensions".to_string()));
        assert!(spec.args.contains(&"--resume".to_string()));
        assert!(spec.args.contains(&"pi-sess-42".to_string()));
    }

    #[test]
    fn pi_extension_confinement_blocks_workspace_escapes() {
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
            extension_policy: ExtensionConfinementPolicy {
                extensions_enabled: true,
                allowed_extension_paths: vec!["../evil-plugin.js".into()],
            },
        });
        assert!(escaped.is_err());

        // Workspace-confined extension path is accepted
        let ext_file = ws.join("plugins").join("safe.js");
        std::fs::create_dir_all(ext_file.parent().unwrap()).unwrap();
        std::fs::write(&ext_file, "// safe").unwrap();
        let ok = reg.plan_launch(&ExternalAgentLaunchReq {
            adapter_id: "pi".into(),
            session_id: "s2".into(),
            resume_session_id: None,
            provider: "ollama".into(),
            model_id: "qwen3-8b".into(),
            local_only: true,
            gateway_port: 7700,
            workspace_dir: ws,
            extension_policy: ExtensionConfinementPolicy {
                extensions_enabled: true,
                allowed_extension_paths: vec!["plugins/safe.js".into()],
            },
        });
        assert!(ok.is_ok());
    }

    #[test]
    fn minimal_pi_tool_contract_stays_under_1000_tokens() {
        let json = minimal_pi_tool_contract().to_string();
        let est_tokens = json.len() / 4;
        assert!(
            est_tokens < 1000,
            "minimal Pi tool contract exceeded 1k token budget: ~{} tokens",
            est_tokens
        );
    }
}
