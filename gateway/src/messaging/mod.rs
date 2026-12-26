//! Text commands for approvals. No messaging app is connected: the gateway
//! sends nothing, and the answer goes back to whoever made the request.

use crate::db::{ApprovalOutcome, Database};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

/// Who sent the text is not part of the request: the caller's sign-in says
/// who decides. Unknown fields, such as `sender_id`, are ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundTextRequest {
    pub channel: String,
    pub message_id: String,
    pub is_group: bool,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundTextResponse {
    pub accepted: bool,
    pub deduped: bool,
    pub reply_text: String,
    pub approval_result: Option<serde_json::Value>,
}

#[derive(Clone, Default)]
pub struct MessagingState {
    pub seen_message_ids: Arc<RwLock<HashSet<String>>>,
}

/// The messaging apps this gateway is connected to: none.
pub fn channel_list() -> serde_json::Value {
    serde_json::json!({
        "channels": [],
        "note": "No messaging app is connected: the gateway cannot send or receive iMessage, WhatsApp or Messenger messages."
    })
}

const COMMANDS: &str = "The words that work are 'approve <code>', 'deny <code>' and 'status'.";

fn answer(accepted: bool, reply_text: String) -> InboundTextResponse {
    InboundTextResponse { accepted, deduped: false, reply_text, approval_result: None }
}

/// Answers one text. `by` is the signed-in caller, recorded on a decision.
pub fn handle_inbound_message(
    db: &Database,
    state: &MessagingState,
    by: &str,
    req: &InboundTextRequest,
) -> Result<InboundTextResponse> {
    if !state.seen_message_ids.write().unwrap().insert(req.message_id.clone()) {
        let mut res = answer(true, "This message id was already received. Nothing more was done.".into());
        res.deduped = true;
        return Ok(res);
    }

    if req.is_group {
        return Ok(answer(false, "Nothing was done: group messages are not acted on.".into()));
    }

    let lower = req.text.trim().to_lowercase();

    if lower == "yes" || lower == "approve" {
        return Ok(answer(
            false,
            "Rejected: bare 'yes' is never accepted for approvals. Reply 'approve <8-character code>' (e.g. 'approve 3FA9C21B').".into(),
        ));
    }

    if let Some(code) = lower.strip_prefix("approve ").or_else(|| lower.strip_prefix("deny ")) {
        let decision = if lower.starts_with("approve ") { "approved" } else { "denied" };
        let code_up = code.trim().to_uppercase();
        let (result, reply) = match db.decide_approval(&code_up, decision, by, None)? {
            ApprovalOutcome::Decided(v) => (Some(v), format!("Approval {}.", decision)),
            ApprovalOutcome::LockedOut { retry_after_secs } => (
                None,
                format!(
                    "Too many wrong approval codes. Approvals are locked for about {} minute(s); nothing was approved or denied.",
                    (retry_after_secs + 59) / 60
                ),
            ),
            // Without a binding, only OpenSpec approvals come back here.
            ApprovalOutcome::BoundElsewhere(_) => (
                None,
                "Change proposals are approved in the Change proposals panel, which shows the exact text. Nothing was approved; 'deny <code>' still works.".into(),
            ),
            ApprovalOutcome::NotFound => (None, format!("Approval code {} not found, expired, or already used.", code_up)),
        };
        let mut res = answer(true, reply);
        res.approval_result = result;
        return Ok(res);
    }

    if lower == "status" {
        let waiting = db.list_open_approvals()?.len();
        return Ok(answer(true, format!("{} approval(s) waiting.", waiting)));
    }

    Ok(answer(false, format!("Nothing was done. {}", COMMANDS)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::tempdir;

    fn open(dir: &tempfile::TempDir) -> Database {
        Database::open(&dir.path().join("msg.db")).unwrap()
    }

    fn later(minutes: i64) -> String {
        (Utc::now() + ChronoDuration::minutes(minutes)).to_rfc3339()
    }

    /// One direct message with a fresh id each time.
    fn say(db: &Database, state: &MessagingState, text: &str) -> InboundTextResponse {
        let id = uuid::Uuid::new_v4().to_string();
        send(db, state, &id, false, text)
    }

    fn send(db: &Database, state: &MessagingState, id: &str, is_group: bool, text: &str) -> InboundTextResponse {
        let req = InboundTextRequest {
            channel: "imessage".into(),
            message_id: id.into(),
            is_group,
            text: text.into(),
        };
        handle_inbound_message(db, state, "owner", &req).unwrap()
    }

    fn status_of(db: &Database) -> String {
        db.list_approvals().unwrap()[0]["status"].as_str().unwrap().to_string()
    }

    #[test]
    fn other_text_runs_nothing_and_says_which_words_work() {
        let dir = tempdir().unwrap();
        let db = open(&dir);
        let state = MessagingState::default();
        for text in ["@coder run unit tests", "summary", "quiet 2h", "help"] {
            let r = say(&db, &state, text);
            assert!(!r.accepted, "{text}");
            assert_eq!(r.reply_text, format!("Nothing was done. {COMMANDS}"), "{text}");
        }
    }

    #[test]
    fn a_bare_yes_group_message_or_repeat_decides_nothing() {
        let dir = tempdir().unwrap();
        let db = open(&dir);
        let state = MessagingState::default();
        db.create_approval("s1", "Deploy release", "high", "A3F9", &later(30)).unwrap();

        let r = say(&db, &state, "yes");
        assert!(!r.accepted && r.reply_text.contains("bare 'yes'"), "{}", r.reply_text);
        for text in ["approve A3F9", "@main approve A3F9", "deny A3F9"] {
            let r = send(&db, &state, text, true, text);
            assert!(!r.accepted && r.approval_result.is_none(), "{text}");
            assert_eq!(r.reply_text, "Nothing was done: group messages are not acted on.", "{text}");
        }
        assert_eq!(status_of(&db), "pending");

        send(&db, &state, "once", false, "hello");
        let repeat = send(&db, &state, "once", false, "approve A3F9");
        assert!(repeat.deduped);
        assert_eq!(status_of(&db), "pending");

        let ok = say(&db, &state, "approve A3F9");
        assert_eq!(ok.approval_result.expect("approves")["status"], "approved");
    }

    #[test]
    fn status_counts_only_approvals_still_waiting() {
        let dir = tempdir().unwrap();
        let db = open(&dir);
        let state = MessagingState::default();
        db.create_approval("s1", "Deploy A", "high", "AAAA1111", &later(30)).unwrap();
        db.create_approval("s1", "Deploy B", "high", "BBBB2222", &later(-1)).unwrap();
        assert_eq!(say(&db, &state, "status").reply_text, "1 approval(s) waiting.");
    }

    #[test]
    fn an_expired_code_and_a_change_proposal_are_not_approved() {
        let dir = tempdir().unwrap();
        let db = open(&dir);
        let state = MessagingState::default();
        db.create_approval("s1", "Deploy old", "high", "DEAD0001", &later(-1)).unwrap();
        assert!(say(&db, &state, "approve DEAD0001").approval_result.is_none());

        let risk = crate::workspace_collab::openspec::OPENSPEC_RISK;
        db.create_approval("s1", "Apply a change", risk, "0BEC0002", &later(30)).unwrap();
        let refused = say(&db, &state, "approve 0BEC0002");
        assert!(refused.approval_result.is_none());
        assert!(refused.reply_text.contains("Change proposals"), "{}", refused.reply_text);
        let denied = say(&db, &state, "deny 0BEC0002");
        assert_eq!(denied.approval_result.expect("deny works")["status"], "denied");
    }

    /// Issue #13: the 8-character generated codes still fit the
    /// `approve <code>` / `deny <code>` text grammar (any case), the reply
    /// never needs the code from the gateway, and repeated wrong codes get a
    /// plain-language lockout reply.
    #[test]
    fn messaging_grammar_accepts_generated_codes_and_reports_lockout() {
        let dir = tempdir().unwrap();
        let db = open(&dir);
        let state = MessagingState::default();
        let exp = later(30);
        let (_, code_a) = db.create_pending_approval("s1", "Deploy A", "high", &exp).unwrap();
        let (_, code_b) = db.create_pending_approval("s1", "Deploy B", "high", &exp).unwrap();

        let ok = say(&db, &state, &format!("approve {}", code_a.to_lowercase()));
        let v = ok.approval_result.expect("lower-case 8-char code approves");
        assert_eq!(v["status"], "approved");
        assert!(v.get("code").is_none());
        let denied = say(&db, &state, &format!("deny {}", code_b));
        assert_eq!(denied.approval_result.expect("deny works")["status"], "denied");

        let (_, code_c) = db.create_pending_approval("s1", "Deploy C", "high", &exp).unwrap();
        for i in 0..crate::db::APPROVAL_MAX_FAILED_ATTEMPTS {
            let r = say(&db, &state, &format!("approve {:08X}", i));
            assert!(r.approval_result.is_none());
        }
        let locked = say(&db, &state, &format!("approve {}", code_c));
        assert!(locked.approval_result.is_none(), "correct code refused while locked");
        assert!(locked.reply_text.contains("locked"), "{}", locked.reply_text);
    }
}
