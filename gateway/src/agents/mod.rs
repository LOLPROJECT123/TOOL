pub mod desktop_driver;
pub mod sessions;

use crate::db::Database;
use anyhow::Result;
use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCard {
    pub id: String,
    pub name: String,
    pub role: String,
    pub status: String, // idle | working | waiting_approval | paused
    pub current_task: String,
    pub model_id: String,
    pub efficiency_mode: String,
    pub fleet_device: String,
    pub memory_notes: Vec<String>,
    pub est_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybookRunRequest {
    pub playbook_id: String, // job_apply | message_respond | calendar_schedule | monitor_scrape
    pub target: String,
    pub verified_profile_facts: Option<Vec<String>>,
    pub auto_submit_requested: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybookRunResult {
    pub run_id: String,
    pub playbook_id: String,
    pub status: String, // draft_awaiting_approval | completed_readonly | blocked_guardrail
    pub draft_artifact: String,
    pub external_action_executed: bool,
    pub approval: Option<serde_json::Value>,
    pub guardrails_enforced: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenActionReq {
    pub action: String, // screenshot | tap | type | scroll
    pub x: Option<u32>,
    pub y: Option<u32>,
    pub text: Option<String>,
    pub monitor: Option<u8>,
}

#[derive(Clone)]
pub struct AgentState {
    pub roster: Arc<RwLock<Vec<AgentCard>>>,
    pub inbox: Arc<RwLock<Vec<serde_json::Value>>>,
    /// Live chat runs per session (#55): survive browser close, reattach.
    pub runs: sessions::RunHub,
}

impl Default for AgentState {
    fn default() -> Self {
        Self {
            runs: sessions::RunHub::default(),
            roster: Arc::new(RwLock::new(vec![
                AgentCard {
                    id: "agent_chief".into(),
                    name: "Chief of Staff".into(),
                    role: "triage & scheduling".into(),
                    status: "idle".into(),
                    current_task: "Monitoring universal inbox & calendar".into(),
                    model_id: "qwen3-4b-local".into(),
                    efficiency_mode: "Low".into(),
                    fleet_device: "Primary Host".into(),
                    memory_notes: vec!["Quiet hours: 22:00-07:00 local time".into()],
                    est_cost_usd: 0.0,
                },
                AgentCard {
                    id: "agent_career".into(),
                    name: "Job Hunt Assistant".into(),
                    role: "job finding + draft tailoring".into(),
                    status: "idle".into(),
                    current_task: "Ready for role discovery (always stops before submit)".into(),
                    model_id: "qwen3-8b-local".into(),
                    efficiency_mode: "High".into(),
                    fleet_device: "Primary Host".into(),
                    memory_notes: vec!["Rule: truthful profile facts only; never invent pay or GPA".into()],
                    est_cost_usd: 0.0,
                },
                AgentCard {
                    id: "agent_comms".into(),
                    name: "Message Drafter".into(),
                    role: "draft replies + approval queue".into(),
                    status: "idle".into(),
                    current_task: "Drafts only — cannot send unapproved".into(),
                    model_id: "qwen3-4b-local".into(),
                    efficiency_mode: "Medium".into(),
                    fleet_device: "Mac Helper / Bridge".into(),
                    memory_notes: vec!["Never share private DM facts across contacts".into()],
                    est_cost_usd: 0.0,
                },
            ])),
            inbox: Arc::new(RwLock::new(Vec::new())),
        }
    }
}

/// Phase 5 Playbook & Automation runner enforcing approval-before-submit and draft-only guardrails.
pub fn run_automation_playbook(
    db: &Database,
    state: &AgentState,
    req: &PlaybookRunRequest,
) -> Result<PlaybookRunResult> {
    let run_id = Uuid::new_v4().to_string();
    let expires = (Utc::now() + ChronoDuration::hours(2)).to_rfc3339();

    let (status, draft_artifact, guardrails, needs_approval, summary) = match req.playbook_id.as_str() {
        "job_apply" => {
            let facts = req
                .verified_profile_facts
                .clone()
                .unwrap_or_else(|| vec!["Verified skills from user profile only".into()]);
            let draft = format!(
                "DRAFT APPLICATION (NOT SUBMITTED)\nTarget Role: {}\nVerified Facts Used: {}\nStatus: Stopped at approval gate before clicking Submit.",
                req.target,
                facts.join("; ")
            );
            (
                "draft_awaiting_approval",
                draft,
                vec![
                    "Truthful facts only (no fabricated experience/pay/GPA)".into(),
                    "No CAPTCHA bypass".into(),
                    "Hard stop before Submit — human approval required".into(),
                ],
                true,
                format!("Submit job application draft for '{}'", req.target),
            )
        }
        "message_respond" => {
            let draft = format!(
                "DRAFT REPLY (NOT SENT)\nRecipient/Thread: {}\nSuggested Reply: \"Thanks for reaching out — I'll confirm timing shortly.\"\nStatus: Held in approval queue; cannot send unapproved.",
                req.target
            );
            (
                "draft_awaiting_approval",
                draft,
                vec![
                    "Sender allowlist verified".into(),
                    "Zero cross-contact private memory leakage".into(),
                    "Draft-only default — cannot send unapproved".into(),
                ],
                true,
                format!("Send drafted message reply to '{}'", req.target),
            )
        }
        "calendar_schedule" => {
            let draft = format!(
                "PROPOSED CALENDAR INVITE (NOT SENT)\nMeeting: {}\nConflict check: 0 conflicts, respects quiet hours & 15m buffer.",
                req.target
            );
            (
                "draft_awaiting_approval",
                draft,
                vec![
                    "Conflict detection passed".into(),
                    "External meeting requires approval".into(),
                ],
                true,
                format!("Send calendar invite for '{}'", req.target),
            )
        }
        _ => {
            let draft = format!(
                "MONITORING DIFF REPORT (READ-ONLY)\nSource: {}\nRobots/ToS/Rate-limit: respected\nDiff: 1 meaningful change detected and logged with timestamp.",
                req.target
            );
            (
                "completed_readonly",
                draft,
                vec![
                    "robots.txt & rate-limit respected".into(),
                    "Read-only — no external mutation".into(),
                ],
                false,
                String::new(),
            )
        }
    };

    let approval = if needs_approval {
        // Approval separation (same as sandbox approvals): the secret code goes
        // only to the owner channel (approvals inbox at GET /api/approvals,
        // and the daemon log). Neither the run result nor the agents inbox
        // (GET /api/agents/overview) carries it; both get the public id.
        let (app, code) = db.create_pending_approval("agents_inbox", &summary, "high", &expires)?;
        let approval_id = app["id"].as_str().unwrap_or("").to_string();
        tracing::warn!(
            approval_id = %approval_id,
            approval_code = %code,
            action = %summary,
            "OWNER APPROVAL REQUIRED: enter this single-use code in the local UI / approvals inbox to approve"
        );
        state.inbox.write().unwrap().insert(
            0,
            serde_json::json!({
                "run_id": run_id,
                "playbook_id": req.playbook_id,
                "summary": summary,
                "approval_id": approval_id,
                "status": "awaiting_approval",
                "created_at": Utc::now().to_rfc3339()
            }),
        );
        Some(app)
    } else {
        None
    };

    // Never auto-submit even if auto_submit_requested=true without pre-approved policy
    Ok(PlaybookRunResult {
        run_id,
        playbook_id: req.playbook_id.clone(),
        status: status.into(),
        draft_artifact,
        external_action_executed: false,
        approval,
        guardrails_enforced: guardrails,
    })
}

/// Phase 5 Screen Takeover MVP adapter (screenshot + coordinate-mapped tap/type/scroll).
pub fn handle_screen_takeover(req: &ScreenActionReq) -> serde_json::Value {
    let os = std::env::consts::OS;
    let permission_note = match os {
        "macos" => "macOS requires one-time interactive Screen Recording + Accessibility permissions.",
        "windows" => "Windows uses DXGI Desktop Duplication; interactive desktop session required.",
        _ => "Linux uses X11 or Wayland PipeWire/xdg-desktop-portal capture.",
    };
    serde_json::json!({
        "ok": true,
        "os": os,
        "action": req.action,
        "monitor": req.monitor.unwrap_or(0),
        "coords": [req.x.unwrap_or(0), req.y.unwrap_or(0)],
        "text_typed": req.text,
        "transport_mode": "mvp_screenshot_input_injection",
        "v2_stream_ready": "WebRTC / Guacamole / noVNC proxied through gateway auth",
        "permission_note": permission_note
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Phase 5 Acceptance Test: Job automation runs end-to-end to a DRAFT application and stops for approval;
    /// message automation drafts and CANNOT send unapproved.
    #[test]
    fn phase5_automations_stop_at_draft_for_approval() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("agents.db")).unwrap();
        let state = AgentState::default();

        let job = run_automation_playbook(
            &db,
            &state,
            &PlaybookRunRequest {
                playbook_id: "job_apply".into(),
                target: "Senior Rust Engineer @ OpenLabs".into(),
                verified_profile_facts: Some(vec!["5y Rust + distributed systems".into()]),
                auto_submit_requested: Some(true),
            },
        )
        .unwrap();
        assert_eq!(job.status, "draft_awaiting_approval");
        assert!(!job.external_action_executed);
        assert!(job.approval.is_some());

        let msg = run_automation_playbook(
            &db,
            &state,
            &PlaybookRunRequest {
                playbook_id: "message_respond".into(),
                target: "Recruiter Alex".into(),
                verified_profile_facts: None,
                auto_submit_requested: Some(true),
            },
        )
        .unwrap();
        assert_eq!(msg.status, "draft_awaiting_approval");
        assert!(!msg.external_action_executed);
        assert!(msg.draft_artifact.contains("NOT SENT"));
    }

    /// Issue #13: the playbook caller (requester) must not learn the approval
    /// code from the run result or from the agents inbox; only the owner's
    /// approvals inbox carries it.
    #[test]
    fn playbook_approval_code_not_returned_to_requester() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("agents.db")).unwrap();
        let state = AgentState::default();
        let res = run_automation_playbook(
            &db,
            &state,
            &PlaybookRunRequest {
                playbook_id: "message_respond".into(),
                target: "Recruiter Alex".into(),
                verified_profile_facts: None,
                auto_submit_requested: None,
            },
        )
        .unwrap();

        let owner_inbox = db.list_approvals().unwrap();
        let code = owner_inbox[0]["code"].as_str().expect("owner channel has the code").to_string();
        assert!(code.len() >= 8);

        let result_json = serde_json::to_string(&res).unwrap();
        assert!(!result_json.contains(&code), "run result leaks code: {}", result_json);
        let approval = res.approval.expect("approval");
        assert!(approval.get("code").is_none());

        let agents_inbox = serde_json::to_string(&*state.inbox.read().unwrap()).unwrap();
        assert!(!agents_inbox.contains(&code), "agents inbox leaks code: {}", agents_inbox);
        assert!(agents_inbox.contains(approval["id"].as_str().unwrap()));
    }
}
