use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Minimal 4-tool core schema inspired by Pi (keeps system prompt lean for faster TTFT & higher cache hits).
pub fn minimal_core_tools_schema() -> serde_json::Value {
    serde_json::json!([
        { "name": "read", "description": "Read a file with 2-char content-hash line anchors (line:hash| text)." },
        { "name": "edit_hashline", "description": "Edit lines by exact line:hash anchor; rejects stale edits automatically." },
        { "name": "write", "description": "Create or overwrite a file atomically inside the workspace sandbox." },
        { "name": "bash", "description": "Execute a shell command in the sandbox with credential env stripping." }
    ])
}

/// Deterministic 2-char hex content hash for a single line (OMP-inspired Hashline anchoring).
pub fn line_hash(line: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(line.trim_end_matches('\r').as_bytes());
    let digest = hasher.finalize();
    format!("{:02x}", digest[0])
}

/// Annotate file contents with `line_num:hash| content` so models can anchor edits without copying whitespace.
pub fn hashline_annotate(content: &str) -> String {
    content
        .lines()
        .enumerate()
        .map(|(idx, line)| format!("{}:{}| {}", idx + 1, line_hash(line), line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashlineEdit {
    /// 1-based start line number
    pub start_line: usize,
    /// Expected 2-char content hash at start_line
    pub start_hash: String,
    /// Optional 1-based inclusive end line (defaults to start_line)
    pub end_line: Option<usize>,
    /// Optional expected 2-char content hash at end_line
    pub end_hash: Option<String>,
    /// Replacement lines (can be empty to delete)
    pub replacement: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffTruncationContract {
    pub max_lines: usize,
    pub max_bytes: usize,
    pub context_lines: usize,
}

impl Default for DiffTruncationContract {
    fn default() -> Self {
        Self {
            max_lines: 120,
            max_bytes: 8192,
            context_lines: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EditDiffFeedback {
    pub unified_diff: String,
    pub lines_added: usize,
    pub lines_removed: usize,
    pub truncated: bool,
    pub omitted_lines: usize,
    pub total_diff_lines: usize,
    pub total_diff_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

fn compute_line_diff_ops(before: &[String], after: &[String]) -> Vec<DiffOp> {
    // Trim common prefix/suffix first to keep DP small on large files.
    let mut prefix = 0usize;
    let min_len = before.len().min(after.len());
    while prefix < min_len && before[prefix] == after[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (before.len() - prefix)
        && suffix < (after.len() - prefix)
        && before[before.len() - 1 - suffix] == after[after.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let b_mid = &before[prefix..before.len() - suffix];
    let a_mid = &after[prefix..after.len() - suffix];

    let mut ops = Vec::with_capacity(before.len().max(after.len()));
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }

    // Exact LCS DP for moderate mid-sections; falls back to coarse replace only if huge (>2M cells).
    let n = b_mid.len();
    let m = a_mid.len();
    if n.saturating_mul(m) <= 2_000_000 {
        let mut dp = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i][j] = if b_mid[i] == a_mid[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < n || j < m {
            if i < n && j < m && b_mid[i] == a_mid[j] {
                ops.push(DiffOp::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if i < n && (j == m || dp[i + 1][j] >= dp[i][j + 1]) {
                ops.push(DiffOp::Delete(prefix + i));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(prefix + j));
                j += 1;
            }
        }
    } else {
        for i in 0..n {
            ops.push(DiffOp::Delete(prefix + i));
        }
        for j in 0..m {
            ops.push(DiffOp::Insert(prefix + j));
        }
    }

    let b_suf_start = before.len() - suffix;
    let a_suf_start = after.len() - suffix;
    for k in 0..suffix {
        ops.push(DiffOp::Equal(b_suf_start + k, a_suf_start + k));
    }
    ops
}

fn cap_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    if max_bytes <= 3 {
        let mut end = max_bytes.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let mut end = max_bytes - 3;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// Build per-region unified diff hunks between `before_lines` and `after_lines` with exact
/// `lines_added`/`lines_removed` counts and a strict line/byte truncation budget (including footer).
pub fn build_edit_diff_feedback(
    before_lines: &[String],
    after_lines: &[String],
    contract: DiffTruncationContract,
) -> EditDiffFeedback {
    let ops = compute_line_diff_ops(before_lines, after_lines);
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;
    let mut change_indices: Vec<usize> = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        match op {
            DiffOp::Insert(_) => {
                lines_added += 1;
                change_indices.push(idx);
            }
            DiffOp::Delete(_) => {
                lines_removed += 1;
                change_indices.push(idx);
            }
            DiffOp::Equal(_, _) => {}
        }
    }

    if change_indices.is_empty() {
        return EditDiffFeedback {
            unified_diff: String::new(),
            lines_added: 0,
            lines_removed: 0,
            truncated: false,
            omitted_lines: 0,
            total_diff_lines: 0,
            total_diff_bytes: 0,
        };
    }

    // Group nearby changes into separate per-region hunks separated by > 2 * context_lines unchanged lines.
    let ctx = contract.context_lines;
    let mut hunk_ranges: Vec<(usize, usize)> = Vec::new();
    let mut h_start = change_indices[0].saturating_sub(ctx);
    let mut h_end = (change_indices[0] + ctx + 1).min(ops.len());
    for &cidx in change_indices.iter().skip(1) {
        let next_start = cidx.saturating_sub(ctx);
        let next_end = (cidx + ctx + 1).min(ops.len());
        if next_start <= h_end {
            h_end = h_end.max(next_end);
        } else {
            hunk_ranges.push((h_start, h_end));
            h_start = next_start;
            h_end = next_end;
        }
    }
    hunk_ranges.push((h_start, h_end));

    let mut diff_lines: Vec<String> = Vec::new();
    for (start, end) in hunk_ranges {
        let mut old_start: Option<usize> = None;
        let mut new_start: Option<usize> = None;
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut body: Vec<String> = Vec::new();

        for op in &ops[start..end] {
            match *op {
                DiffOp::Equal(bi, ai) => {
                    old_start.get_or_insert(bi + 1);
                    new_start.get_or_insert(ai + 1);
                    old_count += 1;
                    new_count += 1;
                    body.push(format!(" {}", before_lines[bi]));
                }
                DiffOp::Delete(bi) => {
                    old_start.get_or_insert(bi + 1);
                    old_count += 1;
                    body.push(format!("-{}", before_lines[bi]));
                }
                DiffOp::Insert(ai) => {
                    new_start.get_or_insert(ai + 1);
                    new_count += 1;
                    body.push(format!("+{}", after_lines[ai]));
                }
            }
        }
        let os = old_start.unwrap_or(1);
        let ns = new_start.unwrap_or(1);
        diff_lines.push(format!("@@ -{},{} +{},{} @@", os, old_count, ns, new_count));
        diff_lines.extend(body);
    }

    let total_diff_lines = diff_lines.len();
    let full_joined = diff_lines.join("\n");
    let total_diff_bytes = full_joined.len();

    let max_lines = contract.max_lines.max(1);
    let max_bytes = contract.max_bytes.max(32);

    if total_diff_lines <= max_lines && total_diff_bytes <= max_bytes {
        return EditDiffFeedback {
            unified_diff: full_joined,
            lines_added,
            lines_removed,
            truncated: false,
            omitted_lines: 0,
            total_diff_lines,
            total_diff_bytes,
        };
    }

    // Reserve budget for the truncation footer INSIDE max_lines and max_bytes.
    let footer_sample = format!("... [truncated: {} lines omitted]", total_diff_lines);
    let footer_reserve_bytes = footer_sample.len() + 1;
    let content_line_cap = max_lines.saturating_sub(1);
    let content_byte_cap = max_bytes.saturating_sub(footer_reserve_bytes);

    let mut kept: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;

    for line in &diff_lines {
        if kept.len() >= content_line_cap {
            break;
        }
        let sep = if kept.is_empty() { 0 } else { 1 };
        if used_bytes + sep >= content_byte_cap {
            break;
        }
        let avail = content_byte_cap - used_bytes - sep;
        let capped = cap_utf8_bytes(line, avail);
        let line_was_cut = capped.len() < line.len();
        used_bytes += sep + capped.len();
        kept.push(capped);
        if line_was_cut {
            break;
        }
    }

    let omitted_lines = total_diff_lines.saturating_sub(kept.len());
    let footer = cap_utf8_bytes(
        &format!("... [truncated: {} lines omitted]", omitted_lines),
        max_bytes.saturating_sub(if kept.is_empty() { 0 } else { used_bytes + 1 }),
    );
    if !footer.is_empty() && kept.len() < max_lines {
        kept.push(footer);
    }

    let mut out = kept.join("\n");
    if out.len() > max_bytes {
        out = cap_utf8_bytes(&out, max_bytes);
    }

    EditDiffFeedback {
        unified_diff: out,
        lines_added,
        lines_removed,
        truncated: true,
        omitted_lines,
        total_diff_lines,
        total_diff_bytes,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashlineApplyResult {
    pub updated_content: String,
    pub edits_applied: usize,
    pub lines_before: usize,
    pub lines_after: usize,
    pub diff: EditDiffFeedback,
}

/// Apply hash-anchored edits bottom-up so line numbers remain stable; fails cleanly on any hash mismatch.
pub fn hashline_apply(content: &str, edits: &[HashlineEdit]) -> Result<HashlineApplyResult> {
    hashline_apply_with_diff_budget(content, edits, DiffTruncationContract::default())
}

/// Apply hash-anchored edits and return unified diff feedback bounded by `contract`.
pub fn hashline_apply_with_diff_budget(
    content: &str,
    edits: &[HashlineEdit],
    contract: DiffTruncationContract,
) -> Result<HashlineApplyResult> {
    let original_lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
    let mut lines = original_lines.clone();
    let lines_before = lines.len();

    // Validate all anchors up-front (atomic: either all match or zero edits apply)
    for (i, e) in edits.iter().enumerate() {
        if e.start_line == 0 || e.start_line > lines.len() {
            return Err(anyhow!(
                "Edit #{}: start_line {} out of bounds (file has {} lines)",
                i + 1,
                e.start_line,
                lines.len()
            ));
        }
        let actual_start = line_hash(&lines[e.start_line - 1]);
        if actual_start != e.start_hash.to_lowercase() {
            return Err(anyhow!(
                "Edit #{}: stale start_hash at line {} (expected {}, actual {}). Re-read file before editing.",
                i + 1,
                e.start_line,
                e.start_hash,
                actual_start
            ));
        }
        let end_line = e.end_line.unwrap_or(e.start_line);
        if end_line < e.start_line || end_line > lines.len() {
            return Err(anyhow!(
                "Edit #{}: invalid end_line {} (start_line {}, file lines {})",
                i + 1,
                end_line,
                e.start_line,
                lines.len()
            ));
        }
        if let Some(ref eh) = e.end_hash {
            let actual_end = line_hash(&lines[end_line - 1]);
            if actual_end != eh.to_lowercase() {
                return Err(anyhow!(
                    "Edit #{}: stale end_hash at line {} (expected {}, actual {})",
                    i + 1,
                    end_line,
                    eh,
                    actual_end
                ));
            }
        }
    }

    // Apply in descending start_line order so earlier indices never shift
    let mut sorted = edits.to_vec();
    sorted.sort_by(|a, b| b.start_line.cmp(&a.start_line));
    for e in &sorted {
        let start_idx = e.start_line - 1;
        let end_idx = e.end_line.unwrap_or(e.start_line) - 1;
        let repl_lines: Vec<String> = if e.replacement.is_empty() {
            Vec::new()
        } else {
            e.replacement.lines().map(|s| s.to_string()).collect()
        };
        lines.splice(start_idx..=end_idx, repl_lines);
    }

    let lines_after = lines.len();
    let diff = build_edit_diff_feedback(&original_lines, &lines, contract);
    Ok(HashlineApplyResult {
        updated_content: lines.join("\n"),
        edits_applied: sorted.len(),
        lines_before,
        lines_after,
        diff,
    })
}

/// DeepSeek-inspired byte-stable prefix fingerprint: verifies system prompt + tool schema
/// never drift with timestamps/nonces so KV prefix caches hold 90%+ hit rates.
pub fn compute_stable_prefix_hash(system_prompt: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(system_prompt.as_bytes());
    hasher.update(minimal_core_tools_schema().to_string().as_bytes());
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{:02x}", b)).collect()
}

/// MiniMax M3 / MiMo / DeepSeek-R1 interleaved thinking preservation:
/// Separates clean visible prose for the user UI from full `<think>...</think>` history
/// so multi-turn tool calling never loses reasoning state or breaks KV prefix stability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterleavedTurn {
    pub visible_text: String,
    pub reasoning_text: Option<String>,
    pub history_text: String,
}

pub fn split_and_preserve_thinking(
    raw_content: &str,
    api_reasoning: Option<&str>,
) -> InterleavedTurn {
    if let Some(r) = api_reasoning.filter(|s| !s.trim().is_empty()) {
        let visible = raw_content.trim().to_string();
        let history = format!("<think>\n{}\n</think>\n{}", r.trim(), visible);
        return InterleavedTurn {
            visible_text: visible,
            reasoning_text: Some(r.trim().to_string()),
            history_text: history,
        };
    }

    if let (Some(start), Some(end)) = (raw_content.find("<think>"), raw_content.find("</think>")) {
        if end > start + 7 {
            let reasoning = raw_content[start + 7..end].trim().to_string();
            let before = raw_content[..start].trim();
            let after = raw_content[end + 8..].trim();
            let visible = if before.is_empty() {
                after.to_string()
            } else if after.is_empty() {
                before.to_string()
            } else {
                format!("{}\n{}", before, after)
            };
            return InterleavedTurn {
                visible_text: visible,
                reasoning_text: Some(reasoning),
                history_text: raw_content.to_string(),
            };
        }
    }

    InterleavedTurn {
        visible_text: raw_content.to_string(),
        reasoning_text: None,
        history_text: raw_content.to_string(),
    }
}

/// OMP-inspired 10% quota-reserve fallback decision:
/// Switches gracefully to a fallback provider once primary spend crosses 90% of its cap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaFallbackDecision {
    pub selected_provider: String,
    pub fell_back: bool,
    pub reason: String,
}

pub fn route_with_quota_reserve(
    primary_provider: &str,
    primary_spent: f64,
    primary_cap: Option<f64>,
    fallback_provider: &str,
) -> QuotaFallbackDecision {
    if let Some(cap) = primary_cap {
        let reserve_threshold = cap * 0.90;
        if cap > 0.0 && primary_spent >= reserve_threshold {
            return QuotaFallbackDecision {
                selected_provider: fallback_provider.to_string(),
                fell_back: true,
                reason: format!(
                    "{} reached {:.1}% of ${:.2} cap (10% reserve guard) — routed to {}",
                    primary_provider,
                    (primary_spent / cap) * 100.0,
                    cap,
                    fallback_provider
                ),
            };
        }
    }
    QuotaFallbackDecision {
        selected_provider: primary_provider.to_string(),
        fell_back: false,
        reason: format!("{} within budget reserve", primary_provider),
    }
}

/// T3 Code-inspired 4-tier per-thread permission modes (defaults safely to `Supervised`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Ask before every file edit and shell command.
    Supervised,
    /// Auto-accept file edits; require approval for shell commands.
    AutoAcceptEdits,
    /// Routine reads/edits/tests auto-run; destructive or network-mutating commands ask.
    Auto,
    /// Unattended execution (recommended only inside an isolated git worktree).
    FullAccess,
}

impl Default for PermissionMode {
    fn default() -> Self {
        Self::Supervised
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionDecision {
    pub allowed: bool,
    pub requires_approval: bool,
    pub mode: PermissionMode,
    pub reason: String,
}

/// Evaluate whether a tool action (`read`, `edit`, `write`, `shell`, `worktree`) can auto-execute.
pub fn evaluate_permission(
    mode: PermissionMode,
    action_kind: &str,
    command_or_target: &str,
) -> PermissionDecision {
    let kind = action_kind.to_lowercase();
    if kind == "read" || kind == "search" || kind == "diagnostics" {
        return PermissionDecision {
            allowed: true,
            requires_approval: false,
            mode,
            reason: "Read-only inspection is always permitted".into(),
        };
    }

    match mode {
        PermissionMode::FullAccess => PermissionDecision {
            allowed: true,
            requires_approval: false,
            mode,
            reason: "full_access mode permits unattended execution".into(),
        },
        PermissionMode::Supervised => PermissionDecision {
            allowed: false,
            requires_approval: true,
            mode,
            reason: format!("supervised mode requires explicit approval for '{}'", kind),
        },
        PermissionMode::AutoAcceptEdits => {
            if kind == "edit" || kind == "edit_hashline" || kind == "write" {
                PermissionDecision {
                    allowed: true,
                    requires_approval: false,
                    mode,
                    reason: "auto_accept_edits permits file edits without prompting".into(),
                }
            } else {
                PermissionDecision {
                    allowed: false,
                    requires_approval: true,
                    mode,
                    reason: format!("auto_accept_edits requires approval for '{}' actions", kind),
                }
            }
        }
        PermissionMode::Auto => {
            let lower = command_or_target.to_lowercase();
            let risky_tokens = [
                "rm -rf",
                "git push --force",
                "git push -f",
                "git reset --hard",
                "sudo ",
                "mkfs",
                "dd if=",
                "chmod 777",
                "| sh",
                "| bash",
                "drop table",
            ];
            if let Some(hit) = risky_tokens.iter().find(|t| lower.contains(**t)) {
                PermissionDecision {
                    allowed: false,
                    requires_approval: true,
                    mode,
                    reason: format!("auto mode paused on high-risk pattern '{}'", hit),
                }
            } else {
                PermissionDecision {
                    allowed: true,
                    requires_approval: false,
                    mode,
                    reason: "auto mode permitted routine action".into(),
                }
            }
        }
    }
}

/// T3 Code #21783 / Orca Lean Worker Profile:
/// Leaf workers get ONLY the lean 4-tool core (saving prompt tokens and preventing recursive spawning);
/// coordinators also get worktree, fast search, diagnostics, and subagent delegation tools.
pub fn tools_schema_for_role(is_leaf_worker: bool) -> serde_json::Value {
    if is_leaf_worker {
        return minimal_core_tools_schema();
    }
    serde_json::json!([
        { "name": "read", "description": "Read a file with 2-char content-hash line anchors (line:hash| text)." },
        { "name": "edit_hashline", "description": "Edit lines by exact line:hash anchor; rejects stale edits automatically." },
        { "name": "write", "description": "Create or overwrite a file atomically inside the workspace sandbox." },
        { "name": "bash", "description": "Execute a shell command in the sandbox with credential env stripping." },
        { "name": "fast_search", "description": "In-process Rust code search returning file:line:hash| anchors." },
        { "name": "diagnostics", "description": "Run post-edit compiler/type diagnostics (cargo/tsc/go/python)." },
        { "name": "worktree_create", "description": "Create an isolated git worktree branch for a parallel worker." },
        { "name": "delegate_leaf_worker", "description": "Spawn a lean 4-tool worker inside an isolated worktree." }
    ])
}

/// Pi-inspired non-destructive session branch metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBranch {
    pub branch_id: String,
    pub parent_session_id: String,
    pub fork_at_event_index: usize,
    pub label: String,
    pub created_at: String,
}

/// pi-context-kit (pi.dev): Zero-LLM-call context pruning & stale file-read deduplication.
/// Keeps original transcript untouched while shrinking outbound prompt context and leaving
/// 1-line recall pointers so the model can fetch full original text on demand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextTurn {
    pub index: usize,
    pub kind: String, // "file_read" | "tool_output" | "message"
    pub resource_key: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrunedContextResult {
    pub turns: Vec<ContextTurn>,
    pub pruned_count: usize,
    pub chars_before: usize,
    pub chars_after: usize,
    pub est_tokens_saved: usize,
}

pub fn prune_stale_context_zero_llm(
    turns: &[ContextTurn],
    keep_recent: usize,
    tool_output_char_threshold: usize,
) -> PrunedContextResult {
    let chars_before: usize = turns.iter().map(|t| t.content.len()).sum();
    let total = turns.len();
    let protect_from = total.saturating_sub(keep_recent);

    // Track the latest index for every file_read resource_key so earlier duplicate reads are pruned.
    let mut latest_file_idx: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, t) in turns.iter().enumerate() {
        if t.kind == "file_read" {
            if let Some(ref k) = t.resource_key {
                latest_file_idx.insert(k.clone(), i);
            }
        }
    }

    let mut pruned_count = 0usize;
    let mut out = Vec::with_capacity(total);
    for (i, t) in turns.iter().enumerate() {
        let is_duplicate_read = t.kind == "file_read"
            && t.resource_key
                .as_ref()
                .and_then(|k| latest_file_idx.get(k))
                .map(|&latest| latest > i)
                .unwrap_or(false);

        let is_stale_tool_blob =
            t.kind == "tool_output" && i < protect_from && t.content.len() > tool_output_char_threshold;

        if is_duplicate_read {
            pruned_count += 1;
            let key = t.resource_key.as_deref().unwrap_or("file");
            out.push(ContextTurn {
                index: t.index,
                kind: t.kind.clone(),
                resource_key: t.resource_key.clone(),
                content: format!(
                    "[pi-context-kit pruned older read of '{}' (orig {} chars) — newer read is later in context; recall #{}]",
                    key,
                    t.content.len(),
                    t.index
                ),
            });
        } else if is_stale_tool_blob {
            pruned_count += 1;
            out.push(ContextTurn {
                index: t.index,
                kind: t.kind.clone(),
                resource_key: t.resource_key.clone(),
                content: format!(
                    "[pi-context-kit pruned stale tool output ({} chars) — call recall #{} to inspect full output]",
                    t.content.len(),
                    t.index
                ),
            });
        } else {
            out.push(t.clone());
        }
    }

    let chars_after: usize = out.iter().map(|t| t.content.len()).sum();
    let est_tokens_saved = chars_before.saturating_sub(chars_after) / 4;
    PrunedContextResult {
        turns: out,
        pruned_count,
        chars_before,
        chars_after,
        est_tokens_saved,
    }
}

/// Oh My Hermes (OMH): Editable per-category model fallback chains + Evidence-Aware Completion Gate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelChainEntry {
    pub provider: String,
    pub model: String,
    pub role: String,
}

pub fn default_model_chains() -> std::collections::HashMap<String, Vec<ModelChainEntry>> {
    let mut m = std::collections::HashMap::new();
    m.insert(
        "coding".into(),
        vec![
            ModelChainEntry { provider: "gemini".into(), model: "gemini-3.5-flash-lite".into(), role: "fast_draft".into() },
            ModelChainEntry { provider: "openrouter".into(), model: "openai/gpt-4.1".into(), role: "verified_escalation".into() },
            ModelChainEntry { provider: "openrouter".into(), model: "anthropic/claude-sonnet-5".into(), role: "deep_fallback".into() },
        ],
    );
    m.insert(
        "review".into(),
        vec![
            ModelChainEntry { provider: "openrouter".into(), model: "anthropic/claude-sonnet-5".into(), role: "primary_reviewer".into() },
            ModelChainEntry { provider: "openrouter".into(), model: "openai/gpt-4.1".into(), role: "secondary_reviewer".into() },
        ],
    );
    m.insert(
        "fast_triage".into(),
        vec![
            ModelChainEntry { provider: "gemini".into(), model: "gemini-3.5-flash-lite".into(), role: "ultra_fast".into() },
            ModelChainEntry { provider: "openrouter".into(), model: "openai/gpt-4.1-mini".into(), role: "fallback".into() },
        ],
    );
    m
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaneCompletionCheck {
    pub lane_id: String,
    pub claimed_state: String,
    pub verified: bool,
    pub final_state: String, // "verified" | "unverified_claim" | "failed"
    pub reason: String,
}

/// Oh My Hermes rule: "Never report planned work as done" — requires non-empty execution evidence & exit_code == 0.
pub fn verify_lane_completion(
    lane_id: &str,
    exit_code: Option<i32>,
    evidence_output: &str,
) -> LaneCompletionCheck {
    if exit_code == Some(0) && !evidence_output.trim().is_empty() {
        LaneCompletionCheck {
            lane_id: lane_id.into(),
            claimed_state: "done".into(),
            verified: true,
            final_state: "verified".into(),
            reason: "Verified with exit_code=0 and execution evidence".into(),
        }
    } else if exit_code.map(|c| c != 0).unwrap_or(false) {
        LaneCompletionCheck {
            lane_id: lane_id.into(),
            claimed_state: "done".into(),
            verified: false,
            final_state: "failed".into(),
            reason: format!("Verification command exited with code {:?}", exit_code),
        }
    } else {
        LaneCompletionCheck {
            lane_id: lane_id.into(),
            claimed_state: "done".into(),
            verified: false,
            final_state: "unverified_claim".into(),
            reason: "Blocked: completion claim has no execution evidence (run tests/diagnostics first)".into(),
        }
    }
}

/// Cosmic Stack Optimus: Reversible vs. Irreversible action split + Secret/2FA Owner Task handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionReversibility {
    Reversible,
    Irreversible,
    OwnerOnlySecret,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerTask {
    pub id: String,
    pub title: String,
    pub reason: String,
    pub status: String, // "waiting_for_owner" | "resolved"
    pub created_at: String,
}

pub fn classify_action_reversibility(action: &str) -> ActionReversibility {
    let lower = action.to_lowercase();
    let secret_markers = ["password", "2fa", "otp", "credit card", "cvv", "captcha", "ssn", "passphrase"];
    if secret_markers.iter().any(|m| lower.contains(m)) {
        return ActionReversibility::OwnerOnlySecret;
    }
    let irreversible_markers = [
        "submit", "send", "post", "pay", "purchase", "delete", "drop ", "install", "publish", "push --force", "change setting",
    ];
    if irreversible_markers.iter().any(|m| lower.contains(m)) {
        return ActionReversibility::Irreversible;
    }
    ActionReversibility::Reversible
}

#[derive(Clone)]
pub struct EngineRuntimeState {
    pub thread_permissions: std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, PermissionMode>>>,
    pub session_branches: std::sync::Arc<std::sync::RwLock<Vec<SessionBranch>>>,
    pub model_chains: std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, Vec<ModelChainEntry>>>>,
    pub owner_tasks: std::sync::Arc<std::sync::RwLock<Vec<OwnerTask>>>,
}

impl Default for EngineRuntimeState {
    fn default() -> Self {
        Self {
            thread_permissions: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
            session_branches: std::sync::Arc::new(std::sync::RwLock::new(Vec::new())),
            model_chains: std::sync::Arc::new(std::sync::RwLock::new(default_model_chains())),
            owner_tasks: std::sync::Arc::new(std::sync::RwLock::new(Vec::new())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashline_edit_succeeds_and_rejects_stale_hash() {
        let src = "fn main() {\n    println!(\"old\");\n}\n";
        let annotated = hashline_annotate(src);
        assert!(annotated.contains("2:"));
        let h2 = line_hash("    println!(\"old\");");

        let res = hashline_apply(
            src,
            &[HashlineEdit {
                start_line: 2,
                start_hash: h2,
                end_line: None,
                end_hash: None,
                replacement: "    println!(\"new\");".into(),
            }],
        )
        .expect("matching hash edit should succeed");
        assert!(res.updated_content.contains("println!(\"new\")"));

        // Stale hash must be rejected
        let err = hashline_apply(
            src,
            &[HashlineEdit {
                start_line: 2,
                start_hash: "ff".into(),
                end_line: None,
                end_hash: None,
                replacement: "x".into(),
            }],
        );
        assert!(err.is_err());
    }

    #[test]
    fn edit_diff_feedback_returns_unified_hunk_and_truncation_contract() {
        let src = "line1\nold_line\nline3\n";
        let h2 = line_hash("old_line");
        let res = hashline_apply(
            src,
            &[HashlineEdit {
                start_line: 2,
                start_hash: h2.clone(),
                end_line: None,
                end_hash: None,
                replacement: "new_line_a\nnew_line_b".into(),
            }],
        )
        .unwrap();
        assert_eq!(res.diff.lines_removed, 1);
        assert_eq!(res.diff.lines_added, 2);
        assert!(!res.diff.truncated);
        assert_eq!(res.diff.omitted_lines, 0);
        assert!(res.diff.unified_diff.contains("@@ -1,3 +1,4 @@"));
        assert!(res.diff.unified_diff.contains("-old_line"));
        assert!(res.diff.unified_diff.contains("+new_line_a"));
        assert!(res.diff.unified_diff.contains("+new_line_b"));

        // No-op edit produces empty diff
        let noop = hashline_apply(
            src,
            &[HashlineEdit {
                start_line: 2,
                start_hash: h2.clone(),
                end_line: None,
                end_hash: None,
                replacement: "old_line".into(),
            }],
        )
        .unwrap();
        assert!(noop.diff.unified_diff.is_empty());
        assert_eq!(noop.diff.lines_added, 0);
        assert_eq!(noop.diff.lines_removed, 0);
        assert!(!noop.diff.truncated);

        // Large edit respects line + byte truncation contract deterministically
        let big_replacement = (0..50)
            .map(|i| format!("generated_line_{:03}_with_padding_payload", i))
            .collect::<Vec<_>>()
            .join("\n");
        let trunc = hashline_apply_with_diff_budget(
            src,
            &[HashlineEdit {
                start_line: 2,
                start_hash: h2,
                end_line: None,
                end_hash: None,
                replacement: big_replacement,
            }],
            DiffTruncationContract {
                max_lines: 10,
                max_bytes: 512,
                context_lines: 1,
            },
        )
        .unwrap();
        assert!(trunc.diff.truncated);
        assert!(trunc.diff.omitted_lines > 0);
        assert!(trunc.diff.unified_diff.contains("[truncated:"));
        assert!(trunc.diff.total_diff_lines > 10);
        // Budget strictly includes the footer: lines <= max_lines AND bytes <= max_bytes
        assert!(trunc.diff.unified_diff.lines().count() <= 10);
        assert!(trunc.diff.unified_diff.len() <= 512);

        // Single huge line must also be hard-capped within max_bytes
        let huge = "X".repeat(2000);
        let huge_res = hashline_apply_with_diff_budget(
            src,
            &[HashlineEdit {
                start_line: 2,
                start_hash: line_hash("old_line"),
                end_line: None,
                end_hash: None,
                replacement: huge,
            }],
            DiffTruncationContract {
                max_lines: 5,
                max_bytes: 120,
                context_lines: 1,
            },
        )
        .unwrap();
        assert!(huge_res.diff.truncated);
        assert!(huge_res.diff.unified_diff.len() <= 120);
        assert!(huge_res.diff.unified_diff.lines().count() <= 5);
    }

    #[test]
    fn multi_region_edits_emit_separate_hunks_and_exact_counts() {
        let lines: Vec<String> = (1..=20).map(|i| format!("line_{}", i)).collect();
        let src = lines.join("\n");
        let h2 = line_hash("line_2");
        let h19 = line_hash("line_19");

        let res = hashline_apply_with_diff_budget(
            &src,
            &[
                HashlineEdit {
                    start_line: 2,
                    start_hash: h2,
                    end_line: None,
                    end_hash: None,
                    replacement: "line_2_updated".into(),
                },
                HashlineEdit {
                    start_line: 19,
                    start_hash: h19,
                    end_line: None,
                    end_hash: None,
                    replacement: "line_19_updated".into(),
                },
            ],
            DiffTruncationContract {
                max_lines: 100,
                max_bytes: 4096,
                context_lines: 1,
            },
        )
        .unwrap();

        // Exact counts: 2 lines removed and 2 lines added (NOT counting the 16 unchanged lines in between!)
        assert_eq!(res.diff.lines_removed, 2);
        assert_eq!(res.diff.lines_added, 2);
        let hunk_headers = res
            .diff
            .unified_diff
            .lines()
            .filter(|l| l.starts_with("@@ "))
            .count();
        assert_eq!(hunk_headers, 2, "expected 2 separate hunks:\n{}", res.diff.unified_diff);
        assert!(!res.diff.unified_diff.contains("line_10"));
    }

    #[test]
    fn deepseek_prefix_hash_is_byte_stable() {
        let h1 = compute_stable_prefix_hash("Static system prompt");
        let h2 = compute_stable_prefix_hash("Static system prompt");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
    }

    #[test]
    fn minimax_interleaved_thinking_preserved_for_history() {
        let t = split_and_preserve_thinking("Final answer", Some("Step 1: check edge cases"));
        assert_eq!(t.visible_text, "Final answer");
        assert!(t.history_text.contains("<think>"));
        assert!(t.history_text.contains("Step 1: check edge cases"));
    }

    #[test]
    fn omp_quota_reserve_falls_back_at_90_percent() {
        let d1 = route_with_quota_reserve("openrouter", 4.60, Some(5.0), "gemini");
        assert!(d1.fell_back);
        assert_eq!(d1.selected_provider, "gemini");

        let d2 = route_with_quota_reserve("openrouter", 1.45, Some(5.0), "gemini");
        assert!(!d2.fell_back);
        assert_eq!(d2.selected_provider, "openrouter");
    }

    #[test]
    fn t3code_four_tier_permissions_enforce_safety() {
        let s = evaluate_permission(PermissionMode::Supervised, "edit_hashline", "src/main.rs");
        assert!(s.requires_approval);
        let e = evaluate_permission(PermissionMode::AutoAcceptEdits, "edit_hashline", "src/main.rs");
        assert!(e.allowed && !e.requires_approval);
        let sh = evaluate_permission(PermissionMode::AutoAcceptEdits, "shell", "cargo test");
        assert!(sh.requires_approval);
        let ok = evaluate_permission(PermissionMode::Auto, "shell", "cargo test");
        assert!(ok.allowed);
        let risky = evaluate_permission(PermissionMode::Auto, "shell", "rm -rf /tmp/foo");
        assert!(risky.requires_approval);
    }

    #[test]
    fn lean_worker_profile_strips_orchestration_tools() {
        let leaf = tools_schema_for_role(true);
        let coord = tools_schema_for_role(false);
        assert_eq!(leaf.as_array().unwrap().len(), 4);
        assert_eq!(coord.as_array().unwrap().len(), 8);
    }

    #[test]
    fn pi_context_kit_prunes_duplicate_reads_and_stale_outputs_zero_llm() {
        let big = "x".repeat(2000);
        let turns = vec![
            ContextTurn { index: 0, kind: "file_read".into(), resource_key: Some("src/main.rs".into()), content: big.clone() },
            ContextTurn { index: 1, kind: "tool_output".into(), resource_key: None, content: big.clone() },
            ContextTurn { index: 2, kind: "file_read".into(), resource_key: Some("src/main.rs".into()), content: "fn main() {}".into() },
            ContextTurn { index: 3, kind: "message".into(), resource_key: None, content: "Done".into() },
        ];
        let res = prune_stale_context_zero_llm(&turns, 2, 500);
        assert_eq!(res.pruned_count, 2);
        assert!(res.est_tokens_saved > 800);
        assert!(res.turns[0].content.contains("recall #0"));
        assert!(res.turns[1].content.contains("recall #1"));
        assert_eq!(res.turns[2].content, "fn main() {}");
    }

    #[test]
    fn omh_evidence_gate_rejects_unverified_completion_claims() {
        let unverified = verify_lane_completion("lane-1", None, "");
        assert!(!unverified.verified);
        assert_eq!(unverified.final_state, "unverified_claim");

        let verified = verify_lane_completion("lane-1", Some(0), "test result: ok. 28 passed");
        assert!(verified.verified);
        assert_eq!(verified.final_state, "verified");
    }

    #[test]
    fn optimus_classifies_reversible_irreversible_and_owner_secrets() {
        assert_eq!(classify_action_reversibility("scroll down and read page"), ActionReversibility::Reversible);
        assert_eq!(classify_action_reversibility("send email to customer"), ActionReversibility::Irreversible);
        assert_eq!(classify_action_reversibility("type 2FA code and password"), ActionReversibility::OwnerOnlySecret);
    }
}
