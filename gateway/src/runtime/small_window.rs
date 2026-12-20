//! Small-window local profile + fixed-overhead budget (issue #69).
//!
//! Synced with the canonical tool-call layer (`crate::tools::canonical::CanonicalTool`, #74):
//! - Uses deferred tool schemas (`read`, `write`, `edit`, `bash`, `search`, `diagnostics`):
//!   compact 1-line tool index in the system prompt; full canonical JSON schemas expanded on
//!   demand only when requested.
//! - Keeps fixed system + deferred tool-index prompt overhead strictly under the 1,000-token
//!   target, labeled honestly as `estimated_char_div_4` (char/4 heuristic, not model BPE).
//! - Enforces a strict truncation contract (`max_lines` + `max_bytes` INCLUDING footer)
//!   on verbose messages/tool outputs in small-window sessions (`<= 32k`).
//! - Tightens auto-compaction thresholds (`0.65` for <=8k, `0.70` for <=32k).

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
    pub deferred_tool_schemas: bool,
    pub compaction_threshold_ratio: f64,
    pub fixed_overhead_target_tokens: usize,
    pub fixed_overhead_bytes: usize,
    pub fixed_overhead_tokens_est: usize,
    /// Honest label: `approx_tokens` is a char/4 heuristic estimate, not a model-specific BPE count.
    pub overhead_metric_source: String,
    pub within_overhead_budget: bool,
    pub truncation: TruncationContract,
    pub compact_system_prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeferredToolStub {
    pub name: String,
    pub side_effecting: bool,
    pub summary: String,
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

const COMPACT_SYSTEM_PREAMBLE: &str =
    "Local assistant. Be concise, verify edits, respect workspace & Local Only boundaries. Canonical deferred tools (expand schema on demand): ";

const CANONICAL_STUBS: &[(CanonicalTool, &str)] = &[
    (CanonicalTool::Read, "read(path)"),
    (CanonicalTool::Write, "write(path,content)"),
    (CanonicalTool::Edit, "edit(path,old_string,new_string,replace_all?)"),
    (CanonicalTool::Bash, "bash(command)"),
    (CanonicalTool::Search, "search(query,root?,case_sensitive?,max_matches?)"),
    (CanonicalTool::Diagnostics, "diagnostics(workspace?)"),
];

pub fn list_deferred_tool_stubs() -> Vec<DeferredToolStub> {
    CANONICAL_STUBS
        .iter()
        .map(|&(tool, summary)| DeferredToolStub {
            name: tool.name().into(),
            side_effecting: tool.side_effecting(),
            summary: summary.into(),
        })
        .collect()
}

/// Expand the full JSON parameter schema for a single canonical tool (#74) on demand.
pub fn expand_deferred_tool_schema(tool_name: &str) -> Option<serde_json::Value> {
    match tool_name {
        "read" | "file_read" | "read_file" | "Read" => Some(serde_json::json!({
            "name": CanonicalTool::Read.name(),
            "side_effecting": CanonicalTool::Read.side_effecting(),
            "description": "Read a UTF-8 file inside the workspace.",
            "parameters": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Workspace path on one line" }
                }
            }
        })),
        "write" | "file_write" | "write_file" | "Write" => Some(serde_json::json!({
            "name": CanonicalTool::Write.name(),
            "side_effecting": CanonicalTool::Write.side_effecting(),
            "description": "Create or overwrite a file inside the workspace.",
            "parameters": {
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                }
            }
        })),
        "edit" | "file_edit" | "Edit" => Some(serde_json::json!({
            "name": CanonicalTool::Edit.name(),
            "side_effecting": CanonicalTool::Edit.side_effecting(),
            "description": "Replace exact old_string with new_string inside a workspace file.",
            "parameters": {
                "type": "object",
                "required": ["path", "old_string", "new_string"],
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                }
            }
        })),
        "bash" | "shell_exec" | "Bash" | "run_shell_command" => Some(serde_json::json!({
            "name": CanonicalTool::Bash.name(),
            "side_effecting": CanonicalTool::Bash.side_effecting(),
            "description": "Execute a command inside the OS sandbox.",
            "parameters": {
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" }
                }
            }
        })),
        "search" | "fast_search" => Some(serde_json::json!({
            "name": CanonicalTool::Search.name(),
            "side_effecting": CanonicalTool::Search.side_effecting(),
            "description": "Search workspace files for a query string.",
            "parameters": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string" },
                    "root": { "type": "string" },
                    "case_sensitive": { "type": "boolean" },
                    "max_matches": { "type": "integer", "minimum": 1 }
                }
            }
        })),
        "diagnostics" => Some(serde_json::json!({
            "name": CanonicalTool::Diagnostics.name(),
            "side_effecting": CanonicalTool::Diagnostics.side_effecting(),
            "description": "Collect workspace compiler/linter diagnostics.",
            "parameters": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string" }
                }
            }
        })),
        _ => None,
    }
}

pub fn build_compact_system_prompt() -> String {
    let index: Vec<&str> = CANONICAL_STUBS.iter().map(|&(_, s)| s).collect();
    format!("{}{}.", COMPACT_SYSTEM_PREAMBLE, index.join("; "))
}

impl SmallWindowProfile {
    pub fn for_context_limit(window_tokens: usize) -> Self {
        let clamped = window_tokens.max(1024);
        let (profile_id, active, compaction_threshold_ratio, truncation) = if clamped <= 8192 {
            (
                "small_8k",
                true,
                0.65,
                TruncationContract {
                    max_lines: 80,
                    max_bytes: 4096,
                    footer_reserved_bytes: 96,
                },
            )
        } else if clamped <= 16384 {
            (
                "small_16k",
                true,
                0.70,
                TruncationContract {
                    max_lines: 140,
                    max_bytes: 8192,
                    footer_reserved_bytes: 96,
                },
            )
        } else if clamped <= 32768 {
            (
                "small_32k",
                true,
                0.70,
                TruncationContract {
                    max_lines: 240,
                    max_bytes: 16384,
                    footer_reserved_bytes: 96,
                },
            )
        } else {
            (
                "standard",
                false,
                0.75,
                TruncationContract {
                    max_lines: 500,
                    max_bytes: 32768,
                    footer_reserved_bytes: 96,
                },
            )
        };

        let compact_system_prompt = build_compact_system_prompt();
        let fixed_overhead_bytes = compact_system_prompt.len();
        let fixed_overhead_tokens_est = approx_tokens(&compact_system_prompt).max(1) as usize;

        Self {
            profile_id: profile_id.into(),
            window_tokens: clamped,
            active,
            deferred_tool_schemas: active,
            compaction_threshold_ratio,
            fixed_overhead_target_tokens: FIXED_OVERHEAD_TARGET_TOKENS,
            fixed_overhead_bytes,
            fixed_overhead_tokens_est,
            overhead_metric_source: "estimated_char_div_4".into(),
            within_overhead_budget: fixed_overhead_tokens_est < FIXED_OVERHEAD_TARGET_TOKENS,
            truncation,
            compact_system_prompt,
        }
    }
}

/// Apply the small-window profile to compiled chat messages in production:
/// 1. Prepends the compact deferred-tool system prompt if no system prompt is present.
/// 2. Truncates oversized tool/user payloads to `profile.truncation` so a single huge paste
///    or tool output cannot blow an 8k–32k local context window.
pub fn apply_small_window_profile_to_messages(
    messages: &mut Vec<ChatMessage>,
    profile: &SmallWindowProfile,
) {
    if !profile.active {
        return;
    }
    let has_system = messages.first().map(|m| m.role == "system").unwrap_or(false);
    if !has_system {
        messages.insert(
            0,
            ChatMessage {
                role: "system".into(),
                content: profile.compact_system_prompt.clone(),
            },
        );
    }
    for msg in messages.iter_mut().skip(1) {
        if msg.content.len() > profile.truncation.max_bytes {
            let truncated = truncate_for_small_window(&msg.content, &profile.truncation);
            msg.content = truncated.content;
        }
    }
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

/// Strictly enforce `contract.max_lines` and `contract.max_bytes` INCLUDING the truncation footer.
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

    let max_body_lines = contract.max_lines.saturating_sub(1).max(1);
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

    #[test]
    fn small_window_profiles_sync_with_canonical_tools_and_stay_under_1k_overhead() {
        for &(ctx, expected_id, expected_active) in &[
            (8192, "small_8k", true),
            (16384, "small_16k", true),
            (32768, "small_32k", true),
            (131072, "standard", false),
        ] {
            let p = SmallWindowProfile::for_context_limit(ctx);
            assert_eq!(p.profile_id, expected_id);
            assert_eq!(p.active, expected_active);
            assert_eq!(p.deferred_tool_schemas, expected_active);
            assert!(
                p.within_overhead_budget && p.fixed_overhead_tokens_est < 1000,
                "fixed overhead {} exceeded 1k target",
                p.fixed_overhead_tokens_est
            );
            assert_eq!(p.overhead_metric_source, "estimated_char_div_4");
        }
        // Synced with #74 canonical names & aliases
        let edit_schema = expand_deferred_tool_schema("edit").unwrap();
        assert_eq!(edit_schema["name"], "edit");
        assert!(edit_schema["parameters"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "old_string"));
        assert_eq!(expand_deferred_tool_schema("shell_exec").unwrap()["name"], "bash");
        assert!(expand_deferred_tool_schema("nonexistent").is_none());
    }

    #[test]
    fn apply_profile_injects_deferred_prompt_and_truncates_oversized_messages() {
        let p = SmallWindowProfile::for_context_limit(8192);
        let huge = (0..500)
            .map(|i| format!("line-{:04}: {}", i, "x".repeat(80)))
            .collect::<Vec<_>>()
            .join("\n");
        let mut msgs = vec![ChatMessage {
            role: "user".into(),
            content: huge,
        }];
        apply_small_window_profile_to_messages(&mut msgs, &p);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert!(msgs[0].content.contains("edit(path,old_string,new_string"));
        assert!(msgs[1].content.len() <= p.truncation.max_bytes);
        assert!(msgs[1].content.contains("[truncated"));
    }
}
