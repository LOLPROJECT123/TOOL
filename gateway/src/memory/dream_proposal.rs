#![cfg_attr(not(test), allow(dead_code))]
//! Pure propose-only dreaming diff generator and prompt-exclusion guard (#35).
//!
//! Generates candidate memory notes from session sources strictly in the
//! `Proposed` state (never auto-approved), excludes temporary chats and
//! secret-bearing text, fails closed on privacy classification, and gates
//! prompt inclusion strictly to approved notes compatible with the target
//! privacy class.

use crate::pr_feedback::classify::{is_hidden, normalize_for_match};
use crate::privacy::{API_OK, LOCAL_ONLY};
use crate::sandbox::redact_persisted;
use crate::temp_chat;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Maximum number of new proposals emitted per dreaming run.
pub const MAX_PROPOSALS_PER_RUN: usize = 10;
/// Maximum UTF-8 byte length of a proposed note's body.
pub const MAX_NOTE_BYTES: usize = 512;
/// Maximum UTF-8 byte length of a proposed note's title.
pub const MAX_TITLE_BYTES: usize = 120;
/// Maximum number of source items inspected per dreaming run.
pub const MAX_SOURCES_PER_RUN: usize = 256;
/// Maximum UTF-8 byte length of raw source text processed after secret scanning.
pub const MAX_SOURCE_TEXT_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamSource {
    pub session_id: String,
    pub is_temporary: bool,
    pub privacy_class: String,
    pub event_seq: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DreamProposalState {
    Proposed,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamProposal {
    pub id: String,
    pub state: DreamProposalState,
    pub title: String,
    pub content: String,
    pub privacy_class: String,
    pub source_session_id: String,
    pub source_event_seqs: Vec<u64>,
    pub content_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamRunReport {
    pub proposals: Vec<DreamProposal>,
    pub skipped_temporary: usize,
    pub skipped_secret: usize,
    pub skipped_duplicate: usize,
    pub skipped_empty: usize,
    pub skipped_over_limit: usize,
}

/// Fail-closed privacy normalization: only trimmed lowercase `api_ok` is
/// treated as `API_OK`; everything else (including empty or unknown values)
/// defaults to `LOCAL_ONLY`.
pub fn normalize_privacy(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case(API_OK) {
        API_OK
    } else {
        LOCAL_ONLY
    }
}

/// Return the stricter of two privacy classes (`LOCAL_ONLY` always wins).
pub fn stricter_privacy(a: &str, b: &str) -> &'static str {
    if normalize_privacy(a) == LOCAL_ONLY || normalize_privacy(b) == LOCAL_ONLY {
        LOCAL_ONLY
    } else {
        API_OK
    }
}

/// Truncate `s` to at most `max_bytes` on a valid UTF-8 character boundary.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Strip control characters and hidden Unicode characters, then collapse
/// runs of whitespace into single ASCII spaces and trim.
fn clean_text(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;

    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_control() || is_hidden(ch) {
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }

    out
}

/// Extract a short title from the first line or sentence of `raw`.
fn extract_title(raw: &str) -> String {
    let first_line = raw
        .lines()
        .map(clean_text)
        .find(|line| !line.is_empty())
        .unwrap_or_default();

    let sentence = match first_line.find(['.', '!', '?']) {
        Some(idx) => {
            let after = idx + 1;
            if after < first_line.len() && first_line.as_bytes()[after].is_ascii_whitespace() {
                &first_line[..after]
            } else {
                first_line.as_str()
            }
        }
        None => first_line.as_str(),
    };

    truncate_utf8(sentence.trim(), MAX_TITLE_BYTES).trim_end().to_string()
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut hex = String::new();
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn is_temporary_source(src: &DreamSource, cleaned_sid: &str) -> bool {
    if src.is_temporary {
        return true;
    }
    if cleaned_sid.eq_ignore_ascii_case(temp_chat::LABEL) {
        return true;
    }
    normalize_for_match(cleaned_sid) == temp_chat::LABEL
}

fn contains_secret(text: &str) -> bool {
    redact_persisted(text) != text
}

/// Generate propose-only memory candidates from session sources.
///
/// - Never emits proposals for temporary chats.
/// - Never emits proposals containing secrets (scanned on raw text and
///   session ID before any truncation, and re-checked after hidden-char
///   stripping).
/// - Deduplicates against `existing_approved_shas` and within the same run.
/// - Caps inspected sources at `MAX_SOURCES_PER_RUN` and emitted proposals
///   at `MAX_PROPOSALS_PER_RUN`.
/// - Always sets proposal state to `DreamProposalState::Proposed`.
pub fn generate_dream_proposals(
    sources: &[DreamSource],
    existing_approved_shas: &BTreeSet<String>,
) -> DreamRunReport {
    let mut proposals = Vec::new();
    let mut seen_shas = BTreeSet::new();
    let mut skipped_temporary = 0usize;
    let mut skipped_secret = 0usize;
    let mut skipped_duplicate = 0usize;
    let mut skipped_empty = 0usize;
    let mut skipped_over_limit = 0usize;

    let inspect_count = sources.len().min(MAX_SOURCES_PER_RUN);
    skipped_over_limit += sources.len().saturating_sub(inspect_count);

    for src in &sources[..inspect_count] {
        // Clean and fold session_id first so hidden, control, or fullwidth
        // characters cannot bypass the temporary-chat exclusion check.
        let cleaned_sid = clean_text(&src.session_id);
        if is_temporary_source(src, &cleaned_sid) {
            skipped_temporary += 1;
            continue;
        }

        // Scan full raw text/session_id AND full hidden/control-stripped text
        // before any truncation so obfuscated secrets or secrets past byte
        // 4096 can never slip through.
        let stripped_text_full = clean_text(&src.text);
        if contains_secret(&src.text)
            || contains_secret(&src.session_id)
            || contains_secret(&stripped_text_full)
            || contains_secret(&cleaned_sid)
        {
            skipped_secret += 1;
            continue;
        }

        if cleaned_sid.is_empty() {
            skipped_empty += 1;
            continue;
        }

        let bounded_raw = truncate_utf8(&src.text, MAX_SOURCE_TEXT_BYTES);
        let cleaned = clean_text(bounded_raw);
        if cleaned.is_empty() {
            skipped_empty += 1;
            continue;
        }

        // Defense-in-depth: re-check post-truncation cleaned values.
        if contains_secret(&cleaned) || contains_secret(&cleaned_sid) {
            skipped_secret += 1;
            continue;
        }

        let content = truncate_utf8(&cleaned, MAX_NOTE_BYTES)
            .trim_end()
            .to_string();
        if content.is_empty() {
            skipped_empty += 1;
            continue;
        }

        let title = extract_title(bounded_raw);
        let normalized_for_hash = content.to_lowercase();
        let content_sha256 = sha256_hex(&normalized_for_hash);

        if existing_approved_shas.contains(&content_sha256)
            || seen_shas.contains(&content_sha256)
        {
            skipped_duplicate += 1;
            continue;
        }

        if proposals.len() >= MAX_PROPOSALS_PER_RUN {
            skipped_over_limit += 1;
            continue;
        }

        seen_shas.insert(content_sha256.clone());
        let id = format!("dream_{}", &content_sha256[..16]);
        let source_session_id = cleaned_sid;

        proposals.push(DreamProposal {
            id,
            state: DreamProposalState::Proposed,
            title,
            content,
            privacy_class: normalize_privacy(&src.privacy_class).to_string(),
            source_session_id,
            source_event_seqs: vec![src.event_seq],
            content_sha256,
        });
    }

    DreamRunReport {
        proposals,
        skipped_temporary,
        skipped_secret,
        skipped_duplicate,
        skipped_empty,
        skipped_over_limit,
    }
}

/// Filter proposals eligible for inclusion in a prompt with
/// `target_privacy_class`.
///
/// Only `Approved` proposals are ever returned. `LOCAL_ONLY` (or unknown)
/// proposals are permitted only when `target_privacy_class` is explicitly
/// `LOCAL_ONLY`; every other target class (including `API_OK`, `self_hosted`,
/// `fleet`, empty, or unknown) receives only `API_OK` proposals.
pub fn filter_approved_for_prompt<'a>(
    proposals: &'a [DreamProposal],
    target_privacy_class: &str,
) -> Vec<&'a DreamProposal> {
    let target_is_local_only = target_privacy_class.trim().eq_ignore_ascii_case(LOCAL_ONLY);
    proposals
        .iter()
        .filter(|p| {
            p.state == DreamProposalState::Approved
                && (target_is_local_only || normalize_privacy(&p.privacy_class) == API_OK)
        })
        .collect()
}

#[cfg(test)]
#[path = "dream_proposal_tests.rs"]
mod tests;
