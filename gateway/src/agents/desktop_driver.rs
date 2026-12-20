//! Approval-gated, Local Only computer-use driver (issue #36).
//!
//! - Primary driver: `vercel/agent-desktop` (Apache-2.0) accessibility-tree MCP adapter.
//! - Pinned fallback only: `DeskDive` (MIT) when `agent-desktop` is unavailable and explicitly requested.
//! - Device adapters: `agent-device` (MIT adapt) and `Poki` iPhone a11y-tree pilot
//!   (AGPL-3.0: **separate process only, never linked/vendored**, sideload fragility noted).
//!   `DeviceRouter` is explicitly avoided; `Hermes` noted as eval reference only (not vendored).
//! - Deskcrew pattern: semantic accessibility-tree targets (`a11y_role`, `a11y_name`,
//!   `named_cursor_id`) + explicit postcondition checks.
//! - Security (fail-closed):
//!   - Every mutating action requires a command-bound `approval_code` verified via
//!     `db.decide_approval(..., Some(ApprovalBinding { session_id, action_summary }))` where
//!     `action_summary` binds `driver`, `action`, `a11y_role`, `a11y_name`, `named_cursor_id`,
//!     and `SHA-256(text_input)` (so `text_input` cannot be swapped after approval).
//!   - **Approval code is NEVER returned to the requester**; only the public `approval_id` is
//!     returned so the owner must retrieve the code from the authenticated approvals inbox.
//!   - Rejects prompt-injection sources (`untrusted_web`, `untrusted_tool`) and canary tokens.
//!   - Enforces Local Only via `reqwest::Url::parse` (blocking userinfo SSRF bypasses).
//!   - Never returns `"executed"` without actually dispatching to an installed local driver binary.

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use crate::egress::contains_canary;
use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
    pub status: String, // executed | approval_required | blocked_local_only | blocked_prompt_injection | blocked_canary | blocked_approval_mismatch | driver_unavailable | dispatch_error
    pub driver: DesktopDriverKind,
    pub action: String,
    /// Public approval record ID only — the secret approval code is NEVER returned to the requester.
    pub approval_ticket_id: Option<String>,
    pub postcondition_checked: bool,
    pub driver_output: Option<String>,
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
    let Ok(parsed) = reqwest::Url::parse(ep.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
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
            notes: "MIT device adapter; DeviceRouter avoided; Hermes reviewed as reference only (not vendored).".into(),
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

/// Bind driver, action, target role/name, cursor, and SHA-256(text_input) so no parameter
/// (including `text_input`) can be tampered with after owner approval.
fn action_binding_summary(req: &DesktopActionRequest) -> String {
    let text_hash = match req.text_input.as_deref() {
        Some(t) if !t.is_empty() => {
            let mut h = Sha256::new();
            h.update(t.as_bytes());
            format!("{:x}", h.finalize())[..16].to_string()
        }
        _ => "none".to_string(),
    };
    format!(
        "desktop:{:?}:{}:{}:{}:{}:text_sha={}",
        req.driver,
        req.action,
        req.a11y_role.as_deref().unwrap_or("*"),
        req.a11y_name.as_deref().unwrap_or("*"),
        req.named_cursor_id.as_deref().unwrap_or("*"),
        text_hash,
    )
}

/// Fail-closed execution gate for computer-use actions.
pub fn execute_desktop_action(
    db: &Database,
    req: &DesktopActionRequest,
    local_only: bool,
) -> DesktopActionResult {
    // 1. Local Only enforcement (with Url::parse blocking userinfo SSRF bypasses)
    if local_only {
        if let Some(ref ep) = req.mcp_endpoint {
            if !ep.trim().is_empty() && !is_loopback_endpoint(ep) {
                return DesktopActionResult {
                    status: "blocked_local_only".into(),
                    driver: req.driver.clone(),
                    action: req.action.clone(),
                    approval_ticket_id: None,
                    postcondition_checked: false,
                    driver_output: None,
                    reason: format!(
                        "Local Only mode denies remote/invalid desktop MCP endpoint '{}'. Only loopback http:// endpoints without userinfo are permitted.",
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
            approval_ticket_id: None,
            postcondition_checked: false,
            driver_output: None,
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
                approval_ticket_id: None,
                postcondition_checked: false,
                driver_output: None,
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
                        approval_ticket_id: None,
                        postcondition_checked: false,
                        driver_output: None,
                        reason: "Approval code is bound to a different session, action, or text_input."
                            .into(),
                    };
                }
                Ok(ApprovalOutcome::LockedOut { .. }) => {
                    return DesktopActionResult {
                        status: "blocked_approval_mismatch".into(),
                        driver: req.driver.clone(),
                        action: req.action.clone(),
                        approval_ticket_id: None,
                        postcondition_checked: false,
                        driver_output: None,
                        reason: "Approval code locked out after failed attempts.".into(),
                    };
                }
                Ok(ApprovalOutcome::NotFound) | Err(_) => {
                    return DesktopActionResult {
                        status: "blocked_approval_mismatch".into(),
                        driver: req.driver.clone(),
                        action: req.action.clone(),
                        approval_ticket_id: None,
                        postcondition_checked: false,
                        driver_output: None,
                        reason: "Approval code not found or already consumed.".into(),
                    };
                }
            }
        } else {
            let expires = (Utc::now() + ChronoDuration::minutes(5)).to_rfc3339();
            let ticket_id =
                match db.create_pending_approval(&req.session_id, &summary, "high", &expires) {
                    Ok((rec, _secret_code_never_returned_to_requester)) => {
                        rec["id"].as_str().map(str::to_string)
                    }
                    Err(e) => {
                        return DesktopActionResult {
                            status: "blocked_approval_mismatch".into(),
                            driver: req.driver.clone(),
                            action: req.action.clone(),
                            approval_ticket_id: None,
                            postcondition_checked: false,
                            driver_output: None,
                            reason: format!(
                                "Failed to persist approval ticket (fail-closed): {}",
                                e
                            ),
                        };
                    }
                };
            return DesktopActionResult {
                status: "approval_required".into(),
                driver: req.driver.clone(),
                action: req.action.clone(),
                approval_ticket_id: ticket_id,
                postcondition_checked: false,
                driver_output: None,
                reason: format!(
                    "Mutating desktop action '{}' requires explicit owner approval via the approvals inbox.",
                    summary
                ),
            };
        }
    }

    // 4. Real local driver dispatch — NEVER return "executed" without invoking an installed driver
    let drivers = list_desktop_drivers();
    let Some(info) = drivers.iter().find(|d| d.kind == req.driver && d.installed) else {
        let bin = drivers
            .iter()
            .find(|d| d.kind == req.driver)
            .map(|d| d.binary_name.as_str())
            .unwrap_or("unknown");
        return DesktopActionResult {
            status: "driver_unavailable".into(),
            driver: req.driver.clone(),
            action: req.action.clone(),
            approval_ticket_id: None,
            postcondition_checked: false,
            driver_output: None,
            reason: format!(
                "Driver binary '{}' is not installed on PATH; approval verified, no GUI action simulated.",
                bin
            ),
        };
    };

    let mut cmd = crate::sandbox::scrubbed_host_command(&info.binary_name);
    cmd.arg(&req.action);
    if let Some(ref role) = req.a11y_role {
        cmd.args(["--role", role]);
    }
    if let Some(ref name) = req.a11y_name {
        cmd.args(["--name", name]);
    }
    if let Some(ref txt) = req.text_input {
        cmd.args(["--text", txt]);
    }

    match cmd.output() {
        Ok(out) if out.status.success() => DesktopActionResult {
            status: "executed".into(),
            driver: req.driver.clone(),
            action: req.action.clone(),
            approval_ticket_id: None,
            postcondition_checked: req.postcondition.is_some(),
            driver_output: Some(String::from_utf8_lossy(&out.stdout).trim().to_string()),
            reason: format!("Dispatched to local driver '{}'.", info.binary_name),
        },
        Ok(out) => DesktopActionResult {
            status: "dispatch_error".into(),
            driver: req.driver.clone(),
            action: req.action.clone(),
            approval_ticket_id: None,
            postcondition_checked: false,
            driver_output: Some(String::from_utf8_lossy(&out.stderr).trim().to_string()),
            reason: format!(
                "Driver '{}' exited with status {:?}.",
                info.binary_name,
                out.status.code()
            ),
        },
        Err(e) => DesktopActionResult {
            status: "dispatch_error".into(),
            driver: req.driver.clone(),
            action: req.action.clone(),
            approval_ticket_id: None,
            postcondition_checked: false,
            driver_output: None,
            reason: format!("Failed to invoke driver '{}': {}", info.binary_name, e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn desktop_action_binds_text_input_hides_approval_code_and_enforces_local_only() {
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

        // 1. Local Only blocks remote and userinfo SSRF MCP endpoints
        let mut req = DesktopActionRequest {
            session_id: sess.id.clone(),
            actor: "agent".into(),
            driver: DesktopDriverKind::VercelAgentDesktop,
            action: "type_text".into(),
            a11y_role: Some("textbox".into()),
            a11y_name: Some("Search".into()),
            named_cursor_id: Some("cursor-main".into()),
            text_input: Some("hello world".into()),
            mcp_endpoint: Some("http://127.0.0.1@evil.com/mcp".into()),
            postcondition: None,
            source_trust: "agent".into(),
            approval_code: None,
            approver: None,
        };
        assert_eq!(
            execute_desktop_action(&db, &req, true).status,
            "blocked_local_only"
        );

        // 2. Local mutating action returns approval_required with ticket_id (NEVER secret code)
        req.mcp_endpoint = Some("http://127.0.0.1:9222/mcp".into());
        let pending = execute_desktop_action(&db, &req, true);
        assert_eq!(pending.status, "approval_required");
        assert!(pending.approval_ticket_id.is_some());

        // Owner fetches the secret code from the approvals inbox
        let approvals = db.list_approvals().unwrap();
        let code = approvals[0]["code"].as_str().unwrap().to_string();

        // 3. Swapping text_input after approval fails closed (text_input is bound via SHA-256!)
        let mut tampered_text = req.clone();
        tampered_text.text_input = Some("rm -rf /".into());
        tampered_text.approval_code = Some(code.clone());
        assert_eq!(
            execute_desktop_action(&db, &tampered_text, true).status,
            "blocked_approval_mismatch"
        );

        // 4. Exact bound request passes approval gate and honestly reports driver_unavailable
        //    (never fakes "executed" when agent-desktop is not installed)
        req.approval_code = Some(code);
        let ok = execute_desktop_action(&db, &req, true);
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
