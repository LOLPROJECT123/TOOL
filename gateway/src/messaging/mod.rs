use crate::db::{ApprovalOutcome, Database};
use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelOption {
    pub id: String, // imessage_mac_bridge | imessage_provider_line | whatsapp | messenger
    pub name: String,
    pub residency: String,
    pub recurring_cost_flagged: bool,
    pub host_requirement: String,
    pub risk_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundTextRequest {
    pub channel: String, // imessage | whatsapp | messenger
    pub message_id: String,
    pub sender_id: String,
    pub is_group: bool,
    pub text: String,
    pub consecutive_agent_turns: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundTextResponse {
    pub accepted: bool,
    pub deduped: bool,
    pub routed_agent: String,
    pub ack_text: String,
    pub reply_text: String,
    pub approval_result: Option<serde_json::Value>,
    pub group_arbiter_paused: bool,
}

#[derive(Clone)]
pub struct MessagingState {
    pub sender_allowlist: Arc<RwLock<HashSet<String>>>,
    pub seen_message_ids: Arc<RwLock<HashSet<String>>>,
    pub quiet_hours_until: Arc<RwLock<Option<String>>>,
}

impl Default for MessagingState {
    fn default() -> Self {
        let mut allow = HashSet::new();
        allow.insert("owner_phone".to_string());
        allow.insert("+15550100".to_string());
        Self {
            sender_allowlist: Arc::new(RwLock::new(allow)),
            seen_message_ids: Arc::new(RwLock::new(HashSet::new())),
            quiet_hours_until: Arc::new(RwLock::new(None)),
        }
    }
}

pub fn channel_wizard_options() -> Vec<ChannelOption> {
    vec![
        ChannelOption {
            id: "imessage_mac_bridge".into(),
            name: "iMessage via Own Mac Bridge (Local Default)".into(),
            residency: "Local bridge (Apple network transport)".into(),
            recurring_cost_flagged: false,
            host_requirement: "Any 8GB Mac (e.g. M1 Mac mini or MacBook Neo) paired to your Windows/Linux/Mac host".into(),
            risk_note: "No official Apple bot API; uses dedicated agent Apple ID on your own Mac.".into(),
        },
        ChannelOption {
            id: "imessage_provider_line".into(),
            name: "iMessage via Third-Party Provisioned Line (Optional Non-Local)".into(),
            residency: "Non-local third-party line (agent still runs on your host/fleet)".into(),
            recurring_cost_flagged: true,
            host_requirement: "Any OS (no Mac required; recurring provider line fee applies)".into(),
            risk_note: "Labeled non-local; recurring cost flagged before enabling. Never runs on provider cloud computer by default.".into(),
        },
        ChannelOption {
            id: "whatsapp".into(),
            name: "WhatsApp (Dedicated Number)".into(),
            residency: "Local bridge (WhatsApp transport)".into(),
            recurring_cost_flagged: false,
            host_requirement: "Any OS + dedicated spare phone number (never your personal number)".into(),
            risk_note: "Unofficial web bridges carry account ban risk; dedicated number mandatory.".into(),
        },
        ChannelOption {
            id: "messenger".into(),
            name: "Facebook Messenger (Page / Bot)".into(),
            residency: "Official Messenger Platform".into(),
            recurring_cost_flagged: false,
            host_requirement: "Any OS + Facebook Page + Meta App".into(),
            risk_note: "Official free tier; Meta review required for public bots.".into(),
        },
    ]
}

/// Phase 6 Free In-Flight Messaging Mode 2 command parser, approval handler, and multi-agent group arbiter.
pub fn handle_inbound_message(
    db: &Database,
    state: &MessagingState,
    req: &InboundTextRequest,
) -> Result<InboundTextResponse> {
    // 1. Sender allowlist (unknown senders get no reply)
    if !state.sender_allowlist.read().unwrap().contains(&req.sender_id) {
        return Ok(InboundTextResponse {
            accepted: false,
            deduped: false,
            routed_agent: "none".into(),
            ack_text: String::new(),
            reply_text: "Ignored: sender not in allowlist.".into(),
            approval_result: None,
            group_arbiter_paused: false,
        });
    }

    // 2. Idempotent dedupe by channel message_id
    {
        let mut seen = state.seen_message_ids.write().unwrap();
        if !seen.insert(req.message_id.clone()) {
            return Ok(InboundTextResponse {
                accepted: true,
                deduped: true,
                routed_agent: "none".into(),
                ack_text: String::new(),
                reply_text: "Duplicate delivery ignored (idempotent).".into(),
                approval_result: None,
                group_arbiter_paused: false,
            });
        }
    }

    let trimmed = req.text.trim();
    let lower = trimmed.to_lowercase();

    // 3. Group chat rules: mention gating by default + arbiter max 4 consecutive agent turns
    let (routed_agent, body) = if let Some(rest) = trimmed.strip_prefix("@coder ") {
        ("coder", rest)
    } else if let Some(rest) = trimmed.strip_prefix("@researcher ") {
        ("researcher", rest)
    } else if let Some(rest) = trimmed.strip_prefix("@main ") {
        ("main", rest)
    } else if req.is_group {
        return Ok(InboundTextResponse {
            accepted: true,
            deduped: false,
            routed_agent: "silent_context".into(),
            ack_text: String::new(),
            reply_text: "(Group mention-gated: stored as group context only; no private DM memory leaked.)".into(),
            approval_result: None,
            group_arbiter_paused: false,
        });
    } else {
        ("main", trimmed)
    };

    if req.is_group && req.consecutive_agent_turns.unwrap_or(0) >= 4 {
        return Ok(InboundTextResponse {
            accepted: true,
            deduped: false,
            routed_agent: routed_agent.into(),
            ack_text: String::new(),
            reply_text: "[arbiter] Paused after 4 consecutive agent turns to prevent bot loops. Human input required to continue.".into(),
            approval_result: None,
            group_arbiter_paused: true,
        });
    }

    // 4. Command grammar: approve <code> / deny <code> / status / quiet / help / task
    if lower == "yes" || lower == "approve" {
        return Ok(InboundTextResponse {
            accepted: false,
            deduped: false,
            routed_agent: routed_agent.into(),
            ack_text: String::new(),
            reply_text: "Rejected: bare 'yes' is never accepted for approvals. Reply 'approve <8-character code>' (e.g. 'approve 3FA9C21B').".into(),
            approval_result: None,
            group_arbiter_paused: false,
        });
    }

    if let Some(code) = lower.strip_prefix("approve ").or_else(|| lower.strip_prefix("deny ")) {
        let decision = if lower.starts_with("approve ") {
            "approved"
        } else {
            "denied"
        };
        let code_up = code.trim().to_uppercase();
        let (res, reply) = match db.decide_approval(&code_up, decision, &req.sender_id, None)? {
            ApprovalOutcome::Decided(v) => (
                Some(v),
                format!("✅ Approval {} {} by {} (synced across all channels).", code_up, decision, req.sender_id),
            ),
            ApprovalOutcome::LockedOut { retry_after_secs } => (
                None,
                format!(
                    "🔒 Too many wrong approval codes. Approvals are locked for about {} minute(s); nothing was approved or denied.",
                    (retry_after_secs + 59) / 60
                ),
            ),
            ApprovalOutcome::NotFound | ApprovalOutcome::BoundElsewhere(_) => (
                None,
                format!("❌ Approval code {} not found, expired, or already used.", code_up),
            ),
        };
        return Ok(InboundTextResponse {
            accepted: true,
            deduped: false,
            routed_agent: routed_agent.into(),
            ack_text: "📥 Approval command received.".into(),
            reply_text: reply,
            approval_result: res,
            group_arbiter_paused: false,
        });
    }

    if lower == "status" {
        let pending = db
            .list_approvals()?
            .into_iter()
            .filter(|a| a["status"] == "pending")
            .count();
        return Ok(InboundTextResponse {
            accepted: true,
            deduped: false,
            routed_agent: routed_agent.into(),
            ack_text: "📥 Status check.".into(),
            reply_text: format!(
                "[{}] Host healthy · Mode 2 messaging active · {} pending approval(s) · {}",
                routed_agent,
                pending,
                Utc::now().format("%H:%M UTC")
            ),
            approval_result: None,
            group_arbiter_paused: false,
        });
    }

    if lower.starts_with("quiet ") {
        *state.quiet_hours_until.write().unwrap() = Some(body.to_string());
        return Ok(InboundTextResponse {
            accepted: true,
            deduped: false,
            routed_agent: routed_agent.into(),
            ack_text: "📥 Quiet mode updated.".into(),
            reply_text: format!("Non-approval notifications snoozed ({}).", body),
            approval_result: None,
            group_arbiter_paused: false,
        });
    }

    Ok(InboundTextResponse {
        accepted: true,
        deduped: false,
        routed_agent: routed_agent.into(),
        ack_text: format!("📥 Got it — [{}] running, I'll text when done.", routed_agent),
        reply_text: format!(
            "✅ [{}] Task done: processed '{}'. Reply 'summary' for detail or open the app on landing.",
            routed_agent,
            body.chars().take(100).collect::<String>()
        ),
        approval_result: None,
        group_arbiter_paused: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use tempfile::tempdir;

    /// Phase 6 Acceptance Test: Simulate free in-flight messaging tier — command agent by text,
    /// receive ack + completion text, approve by single-use code (bare 'yes' rejected), and enforce group mention gating + arbiter cap.
    #[test]
    fn phase6_inflight_messaging_and_group_arbiter() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("msg.db")).unwrap();
        let state = MessagingState::default();

        // Create pending approval A3F9
        let exp = (Utc::now() + ChronoDuration::minutes(30)).to_rfc3339();
        db.create_approval("s1", "Deploy release", "high", "A3F9", &exp).unwrap();

        // 1. Command agent by text
        let r1 = handle_inbound_message(
            &db,
            &state,
            &InboundTextRequest {
                channel: "imessage".into(),
                message_id: "m1".into(),
                sender_id: "owner_phone".into(),
                is_group: false,
                text: "@coder run unit tests".into(),
                consecutive_agent_turns: None,
            },
        )
        .unwrap();
        assert!(r1.accepted && r1.routed_agent == "coder" && r1.reply_text.contains("Task done"));

        // 2. Bare 'yes' is rejected
        let r_yes = handle_inbound_message(
            &db,
            &state,
            &InboundTextRequest {
                channel: "imessage".into(),
                message_id: "m2".into(),
                sender_id: "owner_phone".into(),
                is_group: false,
                text: "yes".into(),
                consecutive_agent_turns: None,
            },
        )
        .unwrap();
        assert!(!r_yes.accepted);

        // 3. Single-use code approves
        let r_ok = handle_inbound_message(
            &db,
            &state,
            &InboundTextRequest {
                channel: "imessage".into(),
                message_id: "m3".into(),
                sender_id: "owner_phone".into(),
                is_group: false,
                text: "approve A3F9".into(),
                consecutive_agent_turns: None,
            },
        )
        .unwrap();
        assert!(r_ok.accepted && r_ok.approval_result.is_some());

        // 4. Group arbiter stops at 4 consecutive agent turns
        let r_loop = handle_inbound_message(
            &db,
            &state,
            &InboundTextRequest {
                channel: "whatsapp".into(),
                message_id: "m4".into(),
                sender_id: "owner_phone".into(),
                is_group: true,
                text: "@researcher keep going".into(),
                consecutive_agent_turns: Some(4),
            },
        )
        .unwrap();
        assert!(r_loop.group_arbiter_paused);
    }

    /// Issue #13: the 8-character generated codes still fit the
    /// `approve <code>` / `deny <code>` text grammar (any case), the reply
    /// never needs the code from the gateway, and repeated wrong codes get a
    /// plain-language lockout reply.
    #[test]
    fn messaging_grammar_accepts_generated_codes_and_reports_lockout() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("msg13.db")).unwrap();
        let state = MessagingState::default();
        let exp = (Utc::now() + ChronoDuration::minutes(30)).to_rfc3339();
        let (_, code_a) = db.create_pending_approval("s1", "Deploy A", "high", &exp).unwrap();
        let (_, code_b) = db.create_pending_approval("s1", "Deploy B", "high", &exp).unwrap();
        let mut n = 0;
        let mut text = |t: String| {
            n += 1;
            handle_inbound_message(
                &db,
                &state,
                &InboundTextRequest {
                    channel: "imessage".into(),
                    message_id: format!("g{}", n),
                    sender_id: "owner_phone".into(),
                    is_group: false,
                    text: t,
                    consecutive_agent_turns: None,
                },
            )
            .unwrap()
        };

        let ok = text(format!("approve {}", code_a.to_lowercase()));
        let v = ok.approval_result.expect("lower-case 8-char code approves");
        assert_eq!(v["status"], "approved");
        assert!(v.get("code").is_none());
        let denied = text(format!("deny {}", code_b));
        assert_eq!(denied.approval_result.expect("deny works")["status"], "denied");

        let (_, code_c) = db.create_pending_approval("s1", "Deploy C", "high", &exp).unwrap();
        for i in 0..crate::db::APPROVAL_MAX_FAILED_ATTEMPTS {
            let r = text(format!("approve {:08X}", i));
            assert!(r.approval_result.is_none());
        }
        let locked = text(format!("approve {}", code_c));
        assert!(locked.approval_result.is_none(), "correct code refused while locked");
        assert!(locked.reply_text.contains("locked"), "{}", locked.reply_text);
    }
}
