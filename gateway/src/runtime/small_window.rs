//! Small-window local profile (refs #69).
//!
//! What it does, for context windows of 32k tokens or less:
//! - Adds a short fixed preamble to the system prompt (no tool schemas: the chat path does not
//!   send tools to the model, so the preamble does not promise any).
//! - Truncates **history and tool output** to the profile's `max_lines` / `max_bytes` contract
//!   (footer included). The user's current message (the final `user` message) is never cut;
//!   if it alone is over budget the report says so instead.
//! - Uses an earlier auto-compaction threshold (`0.65` for <=8k, `0.70` for <=32k).
//!
//! Overhead numbers are honest about scope: `preamble_*` is the profile preamble only;
//! `SmallWindowReport::system_bytes_total` is measured over every system message actually sent.
//! Token figures are a chars/4 estimate, not a model tokenizer.

use crate::providers::replay::ReplayHistory;
use crate::providers::{approx_tokens, ChatMessage};
use crate::tools::canonical::CanonicalTool;
use serde::{Deserialize, Serialize};

pub const FIXED_OVERHEAD_TARGET_TOKENS: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TruncationContract {
    pub max_lines: usize,
    pub max_bytes: usize,
    pub footer_reserved_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmallWindowProfile {
    pub profile_id: String, // small_8k | small_16k | small_32k | standard
    pub window_tokens: usize,
    pub active: bool,
    pub compaction_threshold_ratio: f64,
    pub fixed_overhead_target_tokens: usize,
    /// Bytes of the profile preamble only (not the whole system prompt).
    pub preamble_bytes: usize,
    /// chars/4 estimate of the preamble only.
    pub preamble_tokens_est: usize,
    /// Always "profile_preamble_only": these numbers exclude compaction summaries and any other
    /// system text. See `SmallWindowReport` for the measured total per request.
    pub overhead_scope: String,
    /// Always "estimated_char_div_4".
    pub overhead_metric_source: String,
    pub preamble_within_target: bool,
    pub truncation: TruncationContract,
    pub preamble: String,
}

/// Compact tool signatures for clients that run their own tool loop. Not sent to the model by
/// the chat path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolIndexEntry {
    pub name: String,
    pub side_effecting: bool,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TruncatedPayload {
    pub content: String,
    pub truncated: bool,
    pub original_lines: usize,
    pub original_bytes: usize,
    pub emitted_lines: usize,
    pub emitted_bytes: usize,
}

/// What `apply_small_window_profile_to_messages` actually did (measured on the final messages).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SmallWindowReport {
    pub applied: bool,
    pub preamble_bytes: usize,
    /// Bytes of all `system` messages after the profile was applied.
    pub system_bytes_total: usize,
    pub system_tokens_est: usize,
    pub messages_truncated: usize,
    /// How many of `messages_truncated` are system text (notes, skills, a compaction summary).
    pub system_truncated: usize,
    /// The user's current message is kept whole; true if it alone exceeds `max_bytes`/`max_lines`.
    pub current_user_message_over_budget: bool,
}

/// What a reply says about what the model was sent.
#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
pub struct Shortened {
    /// Earlier chat messages and tool results that were cut (a tool result is sent with the
    /// role `user`). System text is not counted.
    pub messages: usize,
    /// The current message is over the budget. It was sent whole.
    pub current_message_long: bool,
}

impl SmallWindowReport {
    /// `None` when there is nothing to say.
    pub fn shortened(&self) -> Option<Shortened> {
        let messages = self.messages_truncated.saturating_sub(self.system_truncated);
        let current_message_long = self.current_user_message_over_budget;
        (messages > 0 || current_message_long).then_some(Shortened { messages, current_message_long })
    }
}

/// What TOOL itself added to a request, kept on the reply. Sizes and the profile's name only,
/// never the text.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Added {
    /// Only when a small-window profile was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// The profile's preamble. Part of `system_bytes_total`.
    pub preamble_bytes: usize,
    /// Bytes of all system text: the explanation level's instructions, the preamble, notes,
    /// skills and summaries, after any shortening and with secrets redacted. Separators between
    /// them are not counted. `SmallWindowReport` and the log line made from it have a figure of
    /// the same name that leaves out the level's instructions.
    pub system_bytes_total: usize,
    /// Estimate from the byte count of the same text.
    pub system_tokens_est: usize,
}

impl Added {
    /// `explanation` is the instruction the provider path puts before `messages`; `messages`
    /// and `report` are as they are once the profile has been applied.
    pub fn measure(
        explanation: &str,
        messages: &[ChatMessage],
        profile: Option<&SmallWindowProfile>,
        report: &SmallWindowReport,
    ) -> Self {
        // Redacted as the Context tab measures a request.
        let system: Vec<String> = std::iter::once(explanation.to_string())
            .chain(messages.iter().filter(|m| m.role == "system").map(|m| crate::sandbox::redact_persisted(&m.content)))
            .collect();
        Self {
            profile_id: profile.filter(|_| report.applied).map(|p| p.profile_id.clone()),
            preamble_bytes: report.preamble_bytes,
            system_bytes_total: system.iter().map(|s| s.len()).sum(),
            system_tokens_est: approx_tokens(&system.join("\n")).max(0) as usize,
        }
    }
}

const PREAMBLE: &str =
    "Local assistant with a small context window. Be concise, verify edits, and respect workspace and Local Only boundaries. Older messages and tool output may be shortened; a [truncated …] marker shows where.";

const TOOL_INDEX: &[(CanonicalTool, &str)] = &[
    (CanonicalTool::Read, "read(path)"),
    (CanonicalTool::Write, "write(path,content)"),
    (CanonicalTool::Edit, "edit(path,old_string,new_string,replace_all?)"),
    (CanonicalTool::Bash, "bash(command)"),
    (CanonicalTool::Search, "search(query,root?,case_sensitive?,max_matches?)"),
    (CanonicalTool::Diagnostics, "diagnostics(workspace?)"),
];

pub fn list_tool_index() -> Vec<ToolIndexEntry> {
    TOOL_INDEX
        .iter()
        .map(|&(tool, sig)| ToolIndexEntry {
            name: tool.name().into(),
            side_effecting: tool.side_effecting(),
            signature: sig.into(),
        })
        .collect()
}

impl SmallWindowProfile {
    pub fn for_context_limit(window_tokens: usize) -> Self {
        let clamped = window_tokens.max(1024);
        let (profile_id, active, compaction_threshold_ratio, max_lines, max_bytes) =
            if clamped <= 8192 {
                ("small_8k", true, 0.65, 80, 4096)
            } else if clamped <= 16384 {
                ("small_16k", true, 0.70, 140, 8192)
            } else if clamped <= 32768 {
                ("small_32k", true, 0.70, 240, 16384)
            } else {
                ("standard", false, 0.75, 500, 32768)
            };
        let preamble_tokens_est = approx_tokens(PREAMBLE).max(1) as usize;
        Self {
            profile_id: profile_id.into(),
            window_tokens: clamped,
            active,
            compaction_threshold_ratio,
            fixed_overhead_target_tokens: FIXED_OVERHEAD_TARGET_TOKENS,
            preamble_bytes: PREAMBLE.len(),
            preamble_tokens_est,
            overhead_scope: "profile_preamble_only".into(),
            overhead_metric_source: "estimated_char_div_4".into(),
            preamble_within_target: preamble_tokens_est < FIXED_OVERHEAD_TARGET_TOKENS,
            truncation: TruncationContract {
                max_lines,
                max_bytes,
                footer_reserved_bytes: 96,
            },
            preamble: PREAMBLE.into(),
        }
    }
}

/// Providers that run on this machine or LAN (same list as pricing's zero-cost providers).
pub fn is_local_provider(provider: &str) -> bool {
    matches!(
        provider,
        "local_builtin" | "ollama" | "llamacpp" | "lmstudio" | "vllm" | "mlx" | "basalt" | "magnitude"
    )
}

/// The profile to use for one chat request, or `None` to leave the request untouched.
///
/// The web app sends no `context_limit`. `effective_context_limit` is then the window a local
/// engine reports, or the gateway's fallback (16384). A cloud model is not asked, and a guessed
/// small window must not truncate an ordinary cloud chat, so the profile is used only when the
/// client stated `context_limit` or the provider is local.
pub fn profile_for_request(
    client_context_limit: Option<i64>,
    provider: &str,
    effective_context_limit: i64,
) -> Option<SmallWindowProfile> {
    if client_context_limit.is_none() && !is_local_provider(provider) {
        return None;
    }
    Some(SmallWindowProfile::for_context_limit(effective_context_limit.max(0) as usize))
}

fn over_contract(text: &str, c: &TruncationContract) -> bool {
    text.len() > c.max_bytes || text.lines().count() > c.max_lines
}

/// Apply the profile to compiled chat messages (no-op unless `profile.active`):
/// 1. Truncate every message except the user's current one (the last `user` message, which a
///    compaction summary may follow) to the contract, including a leading compaction-summary
///    `system` message.
/// 2. Put the preamble first: prefixed onto a leading `system` message, or inserted as one.
///
/// `history` stays aligned with `messages`: an inserted preamble gets a `None` record, and any
/// truncation sets `history_rewritten` (the prefix stored reasoning was produced against is gone).
///
/// Returns a measured report.
pub fn apply_small_window_profile_to_messages(
    messages: &mut Vec<ChatMessage>,
    history: &mut ReplayHistory,
    profile: &SmallWindowProfile,
) -> SmallWindowReport {
    if !profile.active {
        return SmallWindowReport::default();
    }
    let current_user_idx = messages.iter().rposition(|m| m.role == "user");
    let mut report = SmallWindowReport {
        applied: true,
        preamble_bytes: profile.preamble.len(),
        ..Default::default()
    };
    for (i, msg) in messages.iter_mut().enumerate() {
        if Some(i) == current_user_idx {
            report.current_user_message_over_budget = over_contract(&msg.content, &profile.truncation);
            continue;
        }
        if over_contract(&msg.content, &profile.truncation) {
            msg.content = truncate_for_small_window(&msg.content, &profile.truncation).content;
            report.messages_truncated += 1;
            report.system_truncated += usize::from(msg.role == "system");
        }
    }
    if report.messages_truncated > 0 {
        history.history_rewritten = true;
    }
    match messages.first_mut() {
        Some(first) if first.role == "system" => {
            first.content = format!("{}\n\n{}", profile.preamble, first.content);
        }
        _ => {
            let was_aligned = history.records.len() == messages.len();
            messages.insert(
                0,
                ChatMessage {
                    role: "system".into(),
                    content: profile.preamble.clone(),
                },
            );
            if was_aligned {
                history.records.insert(0, None);
            }
        }
    }
    let system_text: String = messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    report.system_bytes_total = messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.len())
        .sum();
    report.system_tokens_est = approx_tokens(&system_text).max(0) as usize;
    report
}

fn cap_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Enforce `contract.max_lines` and `contract.max_bytes`, both INCLUDING the truncation footer.
pub fn truncate_for_small_window(text: &str, contract: &TruncationContract) -> TruncatedPayload {
    let original_bytes = text.len();
    let lines: Vec<&str> = text.lines().collect();
    let original_lines = lines.len();

    if original_lines <= contract.max_lines && original_bytes <= contract.max_bytes {
        return TruncatedPayload {
            content: text.to_string(),
            truncated: false,
            original_lines,
            original_bytes,
            emitted_lines: original_lines,
            emitted_bytes: original_bytes,
        };
    }

    // One line is reserved for the footer; with max_lines <= 1 only the footer is emitted.
    let max_body_lines = contract.max_lines.saturating_sub(1);
    let max_body_bytes = contract
        .max_bytes
        .saturating_sub(contract.footer_reserved_bytes.min(contract.max_bytes));

    let mut out_lines: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;
    for line in lines.iter().take(max_body_lines) {
        let sep = if out_lines.is_empty() { 0 } else { 1 };
        if used_bytes + sep >= max_body_bytes {
            break;
        }
        let avail = max_body_bytes - used_bytes - sep;
        let clipped = cap_utf8_bytes(line, avail);
        out_lines.push(clipped.to_string());
        used_bytes += sep + clipped.len();
        if clipped.len() < line.len() {
            break;
        }
    }

    let omitted_lines = original_lines.saturating_sub(out_lines.len());
    let omitted_bytes = original_bytes.saturating_sub(used_bytes);
    let footer = format!(
        "[truncated {} lines / {} bytes for small-window budget]",
        omitted_lines, omitted_bytes
    );

    let mut content = out_lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    let remaining = contract.max_bytes.saturating_sub(content.len());
    content.push_str(cap_utf8_bytes(&footer, remaining));

    let emitted_lines = content.lines().count();
    let emitted_bytes = content.len();
    TruncatedPayload {
        content,
        truncated: true,
        original_lines,
        original_bytes,
        emitted_lines,
        emitted_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, content: String) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content,
        }
    }

    fn big_lines(n: usize, width: usize) -> String {
        (0..n)
            .map(|i| format!("line-{:04}: {}", i, "x".repeat(width)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn profiles_and_honest_overhead_labels() {
        for &(ctx, id, active) in &[
            (8192, "small_8k", true),
            (16384, "small_16k", true),
            (32768, "small_32k", true),
            (131072, "standard", false),
        ] {
            let p = SmallWindowProfile::for_context_limit(ctx);
            assert_eq!(p.profile_id, id);
            assert_eq!(p.active, active);
            assert_eq!(p.overhead_scope, "profile_preamble_only");
            assert_eq!(p.overhead_metric_source, "estimated_char_div_4");
            assert_eq!(p.preamble_bytes, p.preamble.len());
            assert!(p.preamble_within_target);
        }
        assert_eq!(list_tool_index().iter().find(|t| t.name == "edit").unwrap().signature,
            "edit(path,old_string,new_string,replace_all?)");
    }

    #[test]
    fn preamble_makes_no_on_demand_schema_promise() {
        let p = SmallWindowProfile::for_context_limit(8192).preamble.to_lowercase();
        for banned in ["on demand", "on-demand", "expand", "schema", "deferred"] {
            assert!(!p.contains(banned), "preamble still claims '{banned}': {p}");
        }
    }

    #[test]
    fn truncation_enforces_max_lines_even_when_bytes_fit() {
        let c = TruncationContract { max_lines: 10, max_bytes: 100_000, footer_reserved_bytes: 96 };
        let text = (0..50).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n");
        assert!(text.len() < c.max_bytes);
        let t = truncate_for_small_window(&text, &c);
        assert!(t.truncated);
        assert!(t.emitted_lines <= c.max_lines, "{} lines", t.emitted_lines);
        assert!(t.content.ends_with("small-window budget]"));
    }

    #[test]
    fn truncation_enforces_max_bytes_including_footer() {
        let c = TruncationContract { max_lines: 1000, max_bytes: 500, footer_reserved_bytes: 96 };
        let t = truncate_for_small_window(&big_lines(100, 80), &c);
        assert!(t.emitted_bytes <= c.max_bytes);
        assert!(t.content.contains("[truncated"));
    }

    #[test]
    fn current_user_message_is_never_truncated() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let huge = big_lines(500, 80);
        let mut msgs = vec![msg("user", huge.clone())];
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[1].content, huge, "current user message was cut");
        assert!(r.current_user_message_over_budget);
        assert_eq!(r.messages_truncated, 0);
    }

    #[test]
    fn history_and_tool_output_are_truncated_by_bytes_and_lines() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let many_short_lines = (0..300).map(|i| format!("{i}")).collect::<Vec<_>>().join("\n");
        assert!(many_short_lines.len() < p.truncation.max_bytes);
        let mut msgs = vec![
            msg("user", big_lines(500, 80)),          // old user turn (history)
            msg("assistant", many_short_lines),         // over max_lines only
            msg("tool", big_lines(500, 80)),            // tool output
            msg("user", "short current question".into()),
        ];
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        assert_eq!(r.messages_truncated, 3);
        for m in &msgs[1..4] {
            assert!(m.content.len() <= p.truncation.max_bytes);
            assert!(m.content.lines().count() <= p.truncation.max_lines);
            assert!(m.content.contains("[truncated"));
        }
        assert_eq!(msgs[4].content, "short current question");
        assert!(!r.current_user_message_over_budget);
    }

    #[test]
    fn what_a_reply_says_counts_messages_and_tool_output_but_not_system_text() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let mut msgs = vec![
            msg("system", big_lines(400, 60)),
            msg("user", big_lines(400, 60)),
            msg("assistant", "short".into()),
            msg("tool", big_lines(400, 60)),
            msg("user", "next".into()),
        ];
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        assert_eq!((r.messages_truncated, r.system_truncated), (3, 1));
        assert_eq!(r.shortened(), Some(Shortened { messages: 2, current_message_long: false }));

        let mut only_system = vec![msg("system", big_lines(400, 60)), msg("user", "next".into())];
        let r = apply_small_window_profile_to_messages(&mut only_system, &mut ReplayHistory::default(), &p);
        assert_eq!(r.shortened(), None);

        let mut long_now = vec![msg("user", big_lines(400, 60))];
        let r = apply_small_window_profile_to_messages(&mut long_now, &mut ReplayHistory::default(), &p);
        assert_eq!(r.shortened(), Some(Shortened { messages: 0, current_message_long: true }));
    }

    #[test]
    fn a_current_message_is_long_by_its_lines_alone() {
        let p = SmallWindowProfile::for_context_limit(16384);
        let lines = vec!["a"; p.truncation.max_lines + 1].join("\n");
        assert!(lines.len() < p.truncation.max_bytes);
        let mut msgs = vec![msg("user", lines.clone())];
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        assert_eq!(r.shortened(), Some(Shortened { messages: 0, current_message_long: true }));
        assert_eq!(msgs[1].content, lines);
    }

    #[test]
    fn compaction_summary_system_message_gets_preamble_and_truncation() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let summary = big_lines(400, 60);
        let mut msgs = vec![msg("system", summary), msg("user", "next".into())];
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        assert_eq!(msgs.len(), 2, "preamble merged into the existing system message");
        assert!(msgs[0].content.starts_with(&p.preamble), "preamble skipped");
        let rest = &msgs[0].content[p.preamble.len() + 2..];
        assert!(rest.len() <= p.truncation.max_bytes, "summary not truncated");
        assert!(rest.contains("[truncated"));
        assert_eq!(r.messages_truncated, 1);
        assert_eq!(r.system_bytes_total, msgs[0].content.len());
        assert!(r.system_bytes_total > r.preamble_bytes, "total must count more than the preamble");
    }

    fn claude_req(messages: Vec<ChatMessage>) -> crate::providers::GenerationRequest {
        crate::providers::GenerationRequest {
            provider: "claude".into(),
            model_id: "claude-opus-5-5".into(),
            endpoint: None,
            privacy_class: "api_ok".into(),
            explanation_level: "Standard".into(),
            messages,
            temperature: 0.0,
            max_tokens: 64,
            context_limit: 8192,
        }
    }

    fn anthropic_native(text: &str) -> serde_json::Value {
        serde_json::json!([
            { "type": "thinking", "thinking": "Add them.", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h" },
            { "type": "text", "text": text }
        ])
    }

    /// Messages + aligned history whose record matches the request as it will be sent after
    /// the profile is applied (same system prompt), so only alignment decides replay.
    fn replayable_turn(p: &SmallWindowProfile, assistant_text: &str) -> (Vec<ChatMessage>, ReplayHistory, serde_json::Value) {
        use crate::providers::replay::{anthropic_system, record, target_for, FORMAT_ANTHROPIC};
        let native = anthropic_native(assistant_text);
        let messages = vec![
            msg("user", "what is 2+2?".into()),
            msg("assistant", assistant_text.into()),
            msg("user", "and 3+3?".into()),
        ];
        let mut sent = messages.clone();
        sent.insert(0, msg("system", p.preamble.clone()));
        let req = claude_req(sent.clone());
        let t = target_for(&req, &anthropic_system(&req.explanation_level, &sent));
        let history = ReplayHistory {
            records: vec![None, Some(record(&t, FORMAT_ANTHROPIC, native.clone())), None],
            history_rewritten: false,
        };
        (messages, history, native)
    }

    fn chosen(messages: &[ChatMessage], history: &ReplayHistory) -> Vec<Option<serde_json::Value>> {
        use crate::providers::replay::{anthropic_system, select_replay, target_for};
        let req = claude_req(messages.to_vec());
        let t = target_for(&req, &anthropic_system(&req.explanation_level, messages));
        select_replay(messages, history, &t)
    }

    #[test]
    fn inserted_preamble_keeps_replay_history_aligned() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let (mut msgs, mut history, native) = replayable_turn(&p, "4");
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut history, &p);
        assert_eq!(r.messages_truncated, 0);
        assert_eq!(msgs.len(), 4);
        assert_eq!(history.records.len(), msgs.len(), "records misaligned after preamble insert");
        assert!(history.records[0].is_none());
        assert!(!history.history_rewritten);
        let c = chosen(&msgs, &history);
        assert_eq!(c[2].as_ref(), Some(&native), "aligned reasoning was not replayed");
    }

    #[test]
    fn truncation_marks_history_rewritten_and_nothing_replays() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let long = big_lines(400, 60);
        let (mut msgs, mut history, _) = replayable_turn(&p, &long);
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut history, &p);
        assert_eq!(r.messages_truncated, 1);
        assert!(history.history_rewritten, "truncated history not marked rewritten");
        assert!(chosen(&msgs, &history).iter().all(|c| c.is_none()));
    }

    #[test]
    fn truncated_old_user_turn_also_marks_history_rewritten() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let (mut msgs, mut history, _) = replayable_turn(&p, "4");
        msgs[0].content = big_lines(400, 60);
        apply_small_window_profile_to_messages(&mut msgs, &mut history, &p);
        assert!(history.history_rewritten);
        assert!(chosen(&msgs, &history).iter().all(|c| c.is_none()));
    }

    #[test]
    fn current_user_message_found_even_when_a_summary_follows_it() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let huge = big_lines(500, 80);
        let mut msgs = vec![
            msg("assistant", "earlier".into()),
            msg("user", huge.clone()),
            msg("system", "Summary of earlier turns.".into()),
        ];
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        let user = msgs.iter().find(|m| m.role == "user").unwrap();
        assert_eq!(user.content, huge, "current user message was cut");
        assert!(r.current_user_message_over_budget);
        assert_eq!(r.messages_truncated, 0);
    }

    #[test]
    fn profile_only_when_client_states_window_or_provider_is_local() {
        assert!(profile_for_request(None, "claude", 16384).is_none(), "cloud chat with guessed window was profiled");
        assert!(profile_for_request(None, "gemini", 16384).is_none());
        assert!(profile_for_request(None, "openrouter", 16384).is_none());
        let local = profile_for_request(None, "ollama", 16384).unwrap();
        assert!(local.active);
        assert_eq!(local.profile_id, "small_16k");
        let stated = profile_for_request(Some(8192), "claude", 8192).unwrap();
        assert_eq!(stated.profile_id, "small_8k");
        assert!(!profile_for_request(Some(200_000), "claude", 200_000).unwrap().active);
        for p in ["local_builtin", "llamacpp", "lmstudio", "vllm", "mlx", "basalt", "magnitude"] {
            assert!(profile_for_request(None, p, 16384).is_some(), "{p}");
        }
    }

    #[test]
    fn standard_profile_is_a_no_op() {
        let p = SmallWindowProfile::for_context_limit(131072);
        let mut msgs = vec![msg("user", big_lines(500, 80))];
        let before = msgs[0].content.clone();
        let r = apply_small_window_profile_to_messages(&mut msgs, &mut ReplayHistory::default(), &p);
        assert!(!r.applied);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, before);
    }
}
