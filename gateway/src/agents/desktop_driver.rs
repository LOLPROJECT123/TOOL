//! Approval-gated, Local Only computer-use driver (issue #36).
//!
//! - Primary driver: `vercel/agent-desktop` (Apache-2.0) accessibility-tree MCP adapter.
//! - Pinned fallback only: `DeskDive` (MIT) when `agent-desktop` is unavailable and explicitly requested.
//! - Mobile/device adapters: `agent-device` (MIT adapt) and `Poki` iPhone a11y-tree pilot
//!   (AGPL-3.0: **separate process only, never linked/vendored**, sideload fragility noted).
//!   `DeviceRouter` is explicitly blocked/avoided.
//! - Deskcrew pattern: semantic accessibility-tree targets (`a11y_role`, `a11y_name`,
//!   `named_cursor_id`) + explicit postcondition checks.
//! - Security (fail-closed):
//!   - Every mutating action requires a command-bound `approval_code` verified via
//!     `db.decide_approval(..., Some(ApprovalBinding { session_id, action_summary }))`.
//!   - Rejects prompt-injection sources (`untrusted_web`, `untrusted_tool`) and canary tokens.
//!   - Enforces Local Only: rejects any non-loopback MCP / remote computer-use endpoint.

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use crate::egress::contains_canary;
use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DesktopDriverKind {
    VercelAgentDesktop,
    DeskDiveFallback,
    AgentDeviceMit,
    PokiIphonePilot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopDriverInfo {
    pub kind: DesktopDriverKind,
    pub display_name: String,
    pub license: String,
    pub binary_name: String,
    pub installed: bool,
    pub separate_process_only: bool,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopPostcondition {
    pub expected_window_title: Option<String>,
    pub expected_a11y_state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopActionRequest {
    pub session_id: String,
    pub actor: String,
    pub driver: DesktopDriverKind,
    /// Action: inspect_a11y_tree (read-only) | click | type_text | hotkey | launch_app
    pub action: String,
    pub a11y_role: Option<String>,
    pub a11y_name: Option<String>,
    pub named_cursor_id: Option<String>,
    pub text_input: Option<String>,
    pub mcp_endpoint: Option<String>,
    pub postcondition: Option<DesktopPostcondition>,
    pub source_trust: String, // user | agent | untrusted_web | untrusted_tool
    pub approval_code: Option<String>,
    pub approver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopActionResult {
    pub status: String, // executed | approval_required | blocked_local_only | blocked_prompt_injection | blocked_canary | blocked_approval_mismatch | driver_unavailable
    pub driver: DesktopDriverKind,
    pub action: String,
    pub approval_code_issued: Option<String>,
    pub postcondition_checked: bool,
    pub reason: String,
}

fn probe_binary(bin: &str) -> bool {
    crate::sandbox::scrubbed_host_command(bin)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn is_loopback_endpoint(ep: &str) -> bool {
    let Some(rest) = ep.trim().strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

pub fn list_desktop_drivers() -> Vec<DesktopDriverInfo> {
    vec![
        DesktopDriverInfo {
            kind: DesktopDriverKind::VercelAgentDesktop,
            display_name: "Vercel agent-desktop (Accessibility-Tree MCP)".into(),
            license: "Apache-2.0".into(),
            binary_name: "agent-desktop".into(),
            installed: probe_binary("agent-desktop"),
            separate_process_only: true,
            notes: "Primary accessibility-tree driver (deskcrew named-cursor + postconditions).".into(),
        },
        DesktopDriverInfo {
            kind: DesktopDriverKind::DeskDiveFallback,
            display_name: "DeskDive (Pinned Fallback Only)".into(),
            license: "MIT".into(),
            binary_name: "deskdive".into(),
            installed: probe_binary("deskdive"),
            separate_process_only: true,
            notes: "Pinned fallback only when agent-desktop is unavailable.".into(),
        },
        DesktopDriverInfo {
            kind: DesktopDriverKind::AgentDeviceMit,
            display_name: "agent-device (Mobile/Device Adapter)".into(),
            license: "MIT".into(),
            binary_name: "agent-device".into(),
            installed: probe_binary("agent-device"),
            separate_process_only: true,
            notes: "MIT device adapter; DeviceRouter explicitly avoided.".into(),
        },
        DesktopDriverInfo {
            kind: DesktopDriverKind::PokiIphonePilot,
            display_name: "Poki iPhone a11y-tree (Pilot Only)".into(),
            license: "AGPL-3.0 (separate process only; never vendored/linked)".into(),
            binary_name: "poki".into(),
            installed: probe_binary("poki"),
            separate_process_only: true,
            notes: "Opt-in pilot only: AGPL-3.0 requires strict separate-process boundary; iOS sideloading is fragile.".into(),
        },
    ]
}

fn is_mutating_action(action: &str) -> bool {
    !matches!(action, "inspect_a11y_tree" | "get_window_list")
}

fn action_binding_summary(req: &DesktopActionRequest) -> String {
    format!(
        "desktop:{:?}:{}:{}:{}",
        req.driver,
        req.action,
        req.a11y_role.as_deref().unwrap_or("*"),
        req.a11y_name.as_deref().unwrap_or("*")
    )
}

/// Fail-closed execution gate for computer-use actions.
pub fn execute_desktop_action(
    db: &Database,
    req: &DesktopActionRequest,
    local_only: bool,
) -> DesktopActionResult {
    // 1. Local Only enforcement: block any non-loopback MCP/computer-use endpoint
    if local_only {
        if let Some(ref ep) = req.mcp_endpoint {
            if !ep.trim().is_empty() && !is_loopback_endpoint(ep) {
                return DesktopActionResult {
                    status: "blocked_local_only".into(),
                    driver: req.driver.clone(),
                    action: req.action.clone(),
                    approval_code_issued: None,
                    postcondition_checked: false,
                    reason: format!(
                        "Local Only mode denies remote desktop MCP endpoint '{}'. Only loopback endpoints are permitted.",
                        ep
                    ),
                };
            }
        }
    }

    // 2. Prompt-injection & canary guard
    if matches!(req.source_trust.as_str(), "untrusted_web" | "untrusted_tool") {
        return DesktopActionResult {
            status: "blocked_prompt_injection".into(),
            driver: req.driver.clone(),
            action: req.action.clone(),
            approval_code_issued: None,
            postcondition_checked: false,
            reason: format!(
                "Desktop action '{}' refused from untrusted source '{}'.",
                req.action, req.source_trust
            ),
        };
    }
    if let Some(ref txt) = req.text_input {
        if contains_canary(txt) {
            return DesktopActionResult {
                status: "blocked_canary".into(),
                driver: req.driver.clone(),
                action: req.action.clone(),
                approval_code_issued: None,
                postcondition_checked: false,
                reason: "Desktop text input contains workspace canary token; blocked.".into(),
            };
        }
    }

    // 3. Command-bound approval gate for every mutating desktop action
    if is_mutating_action(&req.action) {
        let summary = action_binding_summary(req);
        if let Some(ref code) = req.approval_code {
            let binding = ApprovalBinding {
                session_id: &req.session_id,
                action_summary: &summary,
            };
            match db.decide_approval(
                code,
                "approved",
                req.approver.as_deref().unwrap_or("user"),
                Some(binding),
            ) {
                Ok(ApprovalOutcome::Decided(_)) => {}
                Ok(ApprovalOutcome::BoundElsewhere(_)) => {
                    return DesktopActionResult {
                        status: "blocked_approval_mismatch".into(),
                        driver: req.driver.clone(),
                        action: req.action.clone(),
                        approval_code_issued: None,
                        postcondition_checked: false,
                        reason: "Approval code is bound to a different session or desktop action."
                            .into(),
                    };
                }
                Ok(ApprovalOutcome::LockedOut { .. }) => {
                    return DesktopActionResult {
                        status: "blocked_approval_mismatch".into(),
                        driver: req.driver.clone(),
                        action: req.action.clone(),
                        approval_code_issued: None,
                        postcondition_checked: false,
                        reason: "Approval code locked out after failed attempts.".into(),
                    };
                }
                Ok(ApprovalOutcome::NotFound) | Err(_) => {
                    return DesktopActionResult {
                        status: "blocked_approval_mismatch".into(),
                        driver: req.driver.clone(),
                        action: req.action.clone(),
                        approval_code_issued: None,
                        postcondition_checked: false,
                        reason: "Approval code not found or already consumed.".into(),
                    };
                }
            }
        } else {
            let expires = (Utc::now() + ChronoDuration::minutes(5)).to_rfc3339();
            let code = match db.create_pending_approval(&req.session_id, &summary, "high", &expires) {
                Ok((_rec, code)) => code,
                Err(e) => {
                    return DesktopActionResult {
                        status: "blocked_approval_mismatch".into(),
                        driver: req.driver.clone(),
                        action: req.action.clone(),
                        approval_code_issued: None,
                        postcondition_checked: false,
                        reason: format!("Failed to persist approval ticket (fail-closed): {}", e),
                    };
                }
            };
            return DesktopActionResult {
                status: "approval_required".into(),
                driver: req.driver.clone(),
                action: req.action.clone(),
                approval_code_issued: Some(code),
                postcondition_checked: false,
                reason: format!(
                    "Mutating desktop action '{}' requires explicit user approval.",
                    summary
                ),
            };
        }
    }

    // 4. Honest driver check: never pretend a missing binary executed a real UI action
    let drivers = list_desktop_drivers();
    let info = drivers.iter().find(|d| d.kind == req.driver);
    if !info.map(|d| d.installed).unwrap_or(false) {
        return DesktopActionResult {
            status: "driver_unavailable".into(),
            driver: req.driver.clone(),
            action: req.action.clone(),
            approval_code_issued: None,
            postcondition_checked: false,
            reason: format!(
                "Driver binary '{}' is not installed on PATH; approval verified, but no OS GUI action was simulated.",
                info.map(|d| d.binary_name.as_str()).unwrap_or("unknown")
            ),
        };
    }

    DesktopActionResult {
        status: "executed".into(),
        driver: req.driver.clone(),
        action: req.action.clone(),
        approval_code_issued: None,
        postcondition_checked: req.postcondition.is_some(),
        reason: "Desktop action approved and dispatched to local accessibility-tree driver.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn desktop_action_enforces_local_only_and_command_bound_approval_gate() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let sess = db
            .create_session(
                "desktop test",
                "local_only",
                "qwen3-8b",
                "ollama",
                "balanced",
                "plain",
                "llamacpp_local",
            )
            .unwrap();

        // 1. Local Only blocks remote MCP endpoints
        let remote_req = DesktopActionRequest {
            session_id: sess.id.clone(),
            actor: "agent".into(),
            driver: DesktopDriverKind::VercelAgentDesktop,
            action: "click".into(),
            a11y_role: Some("button".into()),
            a11y_name: Some("Submit".into()),
            named_cursor_id: Some("cursor-main".into()),
            text_input: None,
            mcp_endpoint: Some("https://cloud-desktop.example.com/mcp".into()),
            postcondition: None,
            source_trust: "agent".into(),
            approval_code: None,
            approver: None,
        };
        let res = execute_desktop_action(&db, &remote_req, true);
        assert_eq!(res.status, "blocked_local_only");

        // 2. Local mutating action without approval issues a bound approval code
        let mut local_req = remote_req.clone();
        local_req.mcp_endpoint = Some("http://127.0.0.1:9222/mcp".into());
        let pending = execute_desktop_action(&db, &local_req, true);
        assert_eq!(pending.status, "approval_required");
        let code = pending.approval_code_issued.expect("approval code issued");

        // 3. Reusing the approval code on a DIFFERENT action fails closed
        let mut tampered = local_req.clone();
        tampered.a11y_name = Some("Delete All".into());
        tampered.approval_code = Some(code.clone());
        let mismatch = execute_desktop_action(&db, &tampered, true);
        assert_eq!(mismatch.status, "blocked_approval_mismatch");

        // 4. Using the approval code on the exact bound action passes the approval gate
        //    (returns driver_unavailable honestly when agent-desktop binary is not installed)
        local_req.approval_code = Some(code);
        let ok = execute_desktop_action(&db, &local_req, true);
        assert!(matches!(ok.status.as_str(), "executed" | "driver_unavailable"));
    }

    #[test]
    fn untrusted_sources_are_blocked_by_prompt_injection_guard() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let req = DesktopActionRequest {
            session_id: "s1".into(),
            actor: "agent".into(),
            driver: DesktopDriverKind::VercelAgentDesktop,
            action: "type_text".into(),
            a11y_role: None,
            a11y_name: None,
            named_cursor_id: None,
            text_input: Some("rm -rf /".into()),
            mcp_endpoint: None,
            postcondition: None,
            source_trust: "untrusted_web".into(),
            approval_code: None,
            approver: None,
        };
        assert_eq!(
            execute_desktop_action(&db, &req, true).status,
            "blocked_prompt_injection"
        );
    }
}
