#![cfg_attr(not(test), allow(dead_code))]
//! Deterministic pre-summarisation pruning planner, write-refusal memory,
//! and file output contract verifier (Refs #34).

use crate::providers::approx_tokens;
use crate::sandbox::redact_persisted;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;

/// Minimum payload size (in bytes) for a tool output to be eligible for
/// deterministic masking.
pub const MASK_MIN_BYTES: usize = 160;

/// Maximum number of distinct write-refusal records retained in memory.
pub const MAX_WRITE_REFUSALS: usize = 64;

/// Maximum number of characters retained per write-refusal detail string.
pub const MAX_REASON_CHARS: usize = 256;

/// Classification of an item considered by [`PrunePlanner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Message,
    ToolOutput,
    WriteRefusal,
    Summary,
}

/// A single ordered context item passed into [`PrunePlanner::plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    pub id: String,
    pub kind: ItemKind,
    pub pinned: bool,
    pub text: String,
}

/// A tool output replaced by a deterministic content-addressed pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskedItem {
    pub id: String,
    pub pointer: String,
    pub original_bytes: usize,
    pub original_sha256: String,
}

/// Result of running [`PrunePlanner::plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneReport {
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub masked_items: Vec<MaskedItem>,
    pub pruned_ids: Vec<String>,
    pub preserved_verbatim_ids: Vec<String>,
    pub preserved_refusal_ids: Vec<String>,
    pub still_needs_summary: bool,
}

/// Deterministic two-phase pre-summarisation pruning planner.
///
/// Phase 1 masks oldest unprotected [`ItemKind::ToolOutput`] items larger than
/// [`MASK_MIN_BYTES`] with a content-addressed pointer, only when the pointer
/// strictly reduces estimated tokens.
///
/// Phase 2 prunes oldest remaining unprotected unmasked items; if still over
/// budget, it then prunes oldest masked pointers (removing them from
/// `masked_items` so `masked_items` and `pruned_ids` stay disjoint).
pub struct PrunePlanner;

impl PrunePlanner {
    pub fn plan(items: &[ContextItem], target_tokens: usize, verbatim_tail: usize) -> PruneReport {
        let tail_count = verbatim_tail.min(items.len());
        let tail_start = items.len().saturating_sub(tail_count);

        let mut preserved_verbatim_ids = Vec::new();
        let mut preserved_refusal_ids = Vec::new();
        let mut item_tokens = Vec::new();
        let mut protected = Vec::new();
        let mut tokens_before: usize = 0;

        for (i, item) in items.iter().enumerate() {
            let tok = approx_tokens(&item.text).max(0) as usize;
            tokens_before = tokens_before.saturating_add(tok);
            item_tokens.push(tok);

            let in_tail = i >= tail_start;
            let is_refusal = item.kind == ItemKind::WriteRefusal;
            let is_summary = item.kind == ItemKind::Summary;
            if in_tail {
                preserved_verbatim_ids.push(item.id.clone());
            }
            if is_refusal {
                preserved_refusal_ids.push(item.id.clone());
            }
            protected.push(item.pinned || is_refusal || is_summary || in_tail);
        }

        let mut current_tokens = tokens_before;
        let mut masked_items: Vec<MaskedItem> = Vec::new();
        let mut masked_pointer_tokens: Vec<Option<usize>> = vec![None; items.len()];
        let mut pruned: Vec<bool> = vec![false; items.len()];
        let mut pruned_ids: Vec<String> = Vec::new();

        // Phase 1: mask oldest unprotected ToolOutput items larger than MASK_MIN_BYTES.
        for (i, item) in items.iter().enumerate() {
            if current_tokens <= target_tokens {
                break;
            }
            if protected[i] || item.kind != ItemKind::ToolOutput || item.text.len() <= MASK_MIN_BYTES {
                continue;
            }
            let sha256 = sha256_hex(item.text.as_bytes());
            let pointer = format!(
                "[masked tool_output id={} sha256={} bytes={}]",
                sanitize_id(&item.id),
                sha256,
                item.text.len()
            );
            let ptr_tokens = approx_tokens(&pointer).max(0) as usize;
            if ptr_tokens < item_tokens[i] {
                current_tokens = current_tokens
                    .saturating_sub(item_tokens[i])
                    .saturating_add(ptr_tokens);
                masked_pointer_tokens[i] = Some(ptr_tokens);
                masked_items.push(MaskedItem {
                    id: item.id.clone(),
                    pointer,
                    original_bytes: item.text.len(),
                    original_sha256: sha256,
                });
            }
        }

        // Phase 2a: prune oldest unprotected unmasked items first.
        let mut pruned_message = false;
        if current_tokens > target_tokens {
            for (i, item) in items.iter().enumerate() {
                if current_tokens <= target_tokens {
                    break;
                }
                if protected[i] || masked_pointer_tokens[i].is_some() {
                    continue;
                }
                current_tokens = current_tokens.saturating_sub(item_tokens[i]);
                pruned[i] = true;
                if item.kind == ItemKind::Message {
                    pruned_message = true;
                }
                pruned_ids.push(item.id.clone());
            }
        }

        // Phase 2b: if still over budget, prune oldest masked pointers and remove
        // them from masked_items so masked_items and pruned_ids remain disjoint.
        if current_tokens > target_tokens {
            let mut dropped_masked_indices: HashSet<usize> = HashSet::new();
            for (i, item) in items.iter().enumerate() {
                if current_tokens <= target_tokens {
                    break;
                }
                if protected[i] || pruned[i] {
                    continue;
                }
                if let Some(ptr_tokens) = masked_pointer_tokens[i] {
                    current_tokens = current_tokens.saturating_sub(ptr_tokens);
                    pruned[i] = true;
                    dropped_masked_indices.insert(i);
                    pruned_ids.push(item.id.clone());
                }
            }
            if !dropped_masked_indices.is_empty() {
                // Walk masked_items in index order matching items that were masked.
                let mut kept = Vec::new();
                let mut masked_item_iter = masked_items.into_iter();
                for (i, _item) in items.iter().enumerate() {
                    if masked_pointer_tokens[i].is_some() {
                        if let Some(entry) = masked_item_iter.next() {
                            if !dropped_masked_indices.contains(&i) {
                                kept.push(entry);
                            }
                        }
                    }
                }
                masked_items = kept;
            }
        }

        // Guarantee strict ID disjointness even if duplicate item IDs were supplied.
        if !pruned_ids.is_empty() && !masked_items.is_empty() {
            let pruned_id_set: HashSet<&str> = pruned_ids.iter().map(String::as_str).collect();
            masked_items.retain(|m| !pruned_id_set.contains(m.id.as_str()));
        }

        let tokens_after = current_tokens;
        let still_needs_summary = tokens_after > target_tokens || pruned_message;

        PruneReport {
            tokens_before,
            tokens_after,
            masked_items,
            pruned_ids,
            preserved_verbatim_ids,
            preserved_refusal_ids,
            still_needs_summary,
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{:02x}", b)).collect()
}

/// Restrict an identifier to ASCII `[A-Za-z0-9._:-]`, capped at 128 chars,
/// falling back to `"_"` when empty so it cannot spoof structured delimiters.
fn sanitize_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
        .take(128)
        .collect();
    if cleaned.is_empty() {
        "_".to_string()
    } else {
        cleaned
    }
}

fn is_control_or_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

/// A deduplicated record of a refused write operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRefusalRecord {
    pub normalized_path: String,
    pub reason_code: String,
    pub detail: String,
    pub at_seq: u64,
    pub occurrences: u64,
}

/// Bounded, deduplicating memory of write refusals that must survive compaction.
#[derive(Debug, Clone, Default)]
pub struct WriteRefusalMemory {
    records: Vec<WriteRefusalRecord>,
}

impl WriteRefusalMemory {
    pub fn new() -> Self {
        Self { records: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn records(&self) -> &[WriteRefusalRecord] {
        &self.records
    }

    /// Record a write refusal.
    ///
    /// Returns `Ok(true)` if a new record was inserted, `Ok(false)` if an
    /// existing `(normalized_path, reason_code)` entry (ASCII case-insensitive)
    /// was updated, or `Err` if validation fails or capacity is reached.
    pub fn record(
        &mut self,
        path: &str,
        reason_code: &str,
        detail: &str,
        at_seq: u64,
    ) -> Result<bool, String> {
        let trimmed_path = path.trim();
        let trimmed_reason = reason_code.trim();
        if trimmed_path.is_empty() {
            return Err("write refusal path must not be empty".to_string());
        }
        if trimmed_path.len() > 1024 {
            return Err("write refusal path exceeds 1024 bytes".to_string());
        }
        if trimmed_reason.is_empty() {
            return Err("write refusal reason_code must not be empty".to_string());
        }
        if trimmed_reason.chars().count() > 64 {
            return Err("write refusal reason_code exceeds 64 characters".to_string());
        }
        if trimmed_path.chars().any(is_control_or_hidden) {
            return Err("write refusal path must not contain control or hidden characters".to_string());
        }
        if trimmed_reason.chars().any(is_control_or_hidden) {
            return Err("write refusal reason_code must not contain control or hidden characters".to_string());
        }

        let collapsed_path = trimmed_path
            .replace('\\', "/")
            .split('/')
            .filter(|seg| !seg.is_empty() && *seg != ".")
            .collect::<Vec<_>>()
            .join("/");
        if collapsed_path.is_empty() {
            return Err("write refusal path must not be empty".to_string());
        }

        let normalized_path = redact_persisted(&collapsed_path);
        let reason_code = redact_persisted(trimmed_reason);
        let redacted = redact_persisted(detail);
        let cleaned_detail: String = redacted
            .chars()
            .map(|c| if is_control_or_hidden(c) { ' ' } else { c })
            .take(MAX_REASON_CHARS)
            .collect();

        let key_path = normalized_path.to_ascii_lowercase();
        let key_reason = reason_code.to_ascii_lowercase();

        for existing in &mut self.records {
            if existing.normalized_path.to_ascii_lowercase() == key_path
                && existing.reason_code.to_ascii_lowercase() == key_reason
            {
                existing.occurrences = existing.occurrences.saturating_add(1);
                existing.at_seq = existing.at_seq.max(at_seq);
                existing.detail = cleaned_detail;
                return Ok(false);
            }
        }

        if self.records.len() >= MAX_WRITE_REFUSALS {
            return Err(format!(
                "write refusal memory capacity reached ({MAX_WRITE_REFUSALS})"
            ));
        }

        self.records.push(WriteRefusalRecord {
            normalized_path,
            reason_code,
            detail: cleaned_detail,
            at_seq,
            occurrences: 1,
        });
        Ok(true)
    }

    /// Render deterministically sorted summary lines for inclusion in a prompt
    /// or compaction summary.
    pub fn render_summary_lines(&self) -> Vec<String> {
        let mut sorted: Vec<&WriteRefusalRecord> = self.records.iter().collect();
        sorted.sort_by(|a, b| {
            a.normalized_path
                .cmp(&b.normalized_path)
                .then_with(|| a.reason_code.cmp(&b.reason_code))
        });
        sorted
            .into_iter()
            .map(|r| {
                format!(
                    "- {} [{}] (x{}, seq {}): {}",
                    r.normalized_path, r.reason_code, r.occurrences, r.at_seq, r.detail
                )
            })
            .collect()
    }
}

/// Constraints enforced on a generated file output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOutputContract {
    pub allowed_extensions: Vec<String>,
    pub max_bytes: usize,
    pub require_non_empty: bool,
}

/// Violation returned by [`check_file_output_contract`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileContractViolation {
    EmptyPath,
    InvalidPath(String),
    DisallowedExtension { extension: String },
    EmptyFile,
    TooLarge { bytes: usize, max_bytes: usize },
}

impl fmt::Display for FileContractViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => write!(f, "output path is empty"),
            Self::InvalidPath(reason) => write!(f, "invalid output path: {reason}"),
            Self::DisallowedExtension { extension } => {
                write!(f, "disallowed output extension: '{extension}'")
            }
            Self::EmptyFile => write!(f, "output file must not be empty"),
            Self::TooLarge { bytes, max_bytes } => {
                write!(f, "output file too large: {bytes} bytes (max {max_bytes})")
            }
        }
    }
}

impl std::error::Error for FileContractViolation {}

/// Verify that a relative output path and its byte payload satisfy `contract`.
pub fn check_file_output_contract(
    rel_path: &str,
    bytes: &[u8],
    contract: &FileOutputContract,
) -> Result<(), FileContractViolation> {
    if rel_path.trim().is_empty() {
        return Err(FileContractViolation::EmptyPath);
    }
    if rel_path.len() > 1024 {
        return Err(FileContractViolation::InvalidPath(
            "exceeds 1024 bytes".to_string(),
        ));
    }
    if rel_path.trim() != rel_path {
        return Err(FileContractViolation::InvalidPath(
            "must not have leading or trailing whitespace".to_string(),
        ));
    }
    if rel_path.chars().any(char::is_control) {
        return Err(FileContractViolation::InvalidPath(
            "contains control or NUL character".to_string(),
        ));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err(FileContractViolation::InvalidPath(
            "must be relative, not rooted".to_string(),
        ));
    }
    if rel_path.ends_with('/') || rel_path.ends_with('\\') {
        return Err(FileContractViolation::InvalidPath(
            "must name a file, not a directory".to_string(),
        ));
    }
    if has_drive_prefix(rel_path) {
        return Err(FileContractViolation::InvalidPath(
            "must not contain a drive prefix".to_string(),
        ));
    }
    if rel_path.contains(':') {
        return Err(FileContractViolation::InvalidPath(
            "must not contain ':'".to_string(),
        ));
    }
    for seg in rel_path.split(['/', '\\']) {
        if seg.is_empty() {
            return Err(FileContractViolation::InvalidPath(
                "must not contain empty path segment".to_string(),
            ));
        }
        if seg == "." || seg == ".." {
            return Err(FileContractViolation::InvalidPath(
                "must not contain '.' or '..' segment".to_string(),
            ));
        }
        if seg.trim() != seg {
            return Err(FileContractViolation::InvalidPath(
                "path segment must not have leading or trailing whitespace".to_string(),
            ));
        }
        if seg.ends_with('.') {
            return Err(FileContractViolation::InvalidPath(
                "path segment must not end with '.'".to_string(),
            ));
        }
        if is_windows_reserved_device(seg) {
            return Err(FileContractViolation::InvalidPath(
                "must not use reserved Windows device name".to_string(),
            ));
        }
    }

    if !contract.allowed_extensions.is_empty() {
        let extension = extract_lowercase_extension(rel_path);
        let allowed = !extension.is_empty()
            && contract.allowed_extensions.iter().any(|entry| {
                let norm = entry.trim().trim_start_matches('.').to_ascii_lowercase();
                !norm.is_empty() && norm.eq_ignore_ascii_case(&extension)
            });
        if !allowed {
            return Err(FileContractViolation::DisallowedExtension { extension });
        }
    }

    if contract.require_non_empty && bytes.is_empty() {
        return Err(FileContractViolation::EmptyFile);
    }

    if bytes.len() > contract.max_bytes {
        return Err(FileContractViolation::TooLarge {
            bytes: bytes.len(),
            max_bytes: contract.max_bytes,
        });
    }

    Ok(())
}

fn has_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_reserved_device(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn extract_lowercase_extension(rel_path: &str) -> String {
    let file_name = rel_path.rsplit(['/', '\\']).next().unwrap_or(rel_path);
    match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
