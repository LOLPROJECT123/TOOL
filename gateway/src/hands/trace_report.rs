//! Portable, SHA-256-verified trace report for `hands::record_db`.
//!
//! Exports a session's recorded steps with defense-in-depth redaction and a
//! deterministic, domain-tagged, field-tagged, length-prefixed SHA-256 digest.

#![cfg_attr(not(test), allow(dead_code))]

use super::record_db::StoredStep;
use crate::sandbox::redact_persisted;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::hint::black_box;

pub const TRACE_REPORT_SCHEMA_VERSION: u32 = 1;
pub const MAX_REPORT_STEPS: usize = 10_000;
const REPORT_HASH_DOMAIN: &[u8] = b"harness-hands-trace-report-v1\0";
const SHA256_HEX_LEN: usize = 64;

/// One redacted step entry inside a portable `TraceReport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceStepEntry {
    pub id: String,
    pub at_unix_ms: i64,
    pub program: String,
    pub step: String,
    pub element_kind: Option<String>,
    pub element_name: Option<String>,
    pub text: Option<String>,
    pub decided: String,
    pub outcome: Option<String>,
}

/// Portable, integrity-checked trace report for one computer-control session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceReport {
    pub schema_version: u32,
    pub session_id: String,
    pub step_count: usize,
    pub steps: Vec<TraceStepEntry>,
    pub report_sha256: String,
}

/// Errors produced when building, exporting, or verifying a `TraceReport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportError {
    EmptySessionId,
    InvalidStepId,
    DuplicateStepId { step_id: String },
    TooManySteps { count: usize, max: usize },
    CrossSessionStep { expected: String, actual: String },
    NegativeTimestamp { step_id: String, at_unix_ms: i64 },
    PasswordFieldRefused { step_id: String },
    InvalidElementKind { step_id: String, element_kind: String },
    InvalidDecided { step_id: String, decided: String },
    InvalidOutcome { step_id: String, outcome: String },
    UnredactedContent { step_id: String, field: &'static str },
    UnsupportedSchemaVersion { expected: u32, actual: u32 },
    StepCountMismatch { declared: usize, actual: usize },
    InvalidDigestFormat,
    DigestMismatch,
    Storage(String),
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::EmptySessionId => {
                f.write_str("session_id must be non-empty without leading or trailing whitespace")
            }
            ReportError::InvalidStepId => f.write_str("step id must not be empty"),
            ReportError::DuplicateStepId { step_id } => {
                write!(f, "duplicate step id '{step_id}' in trace report")
            }
            ReportError::TooManySteps { count, max } => {
                write!(f, "trace report has {count} steps, exceeding maximum {max}")
            }
            ReportError::CrossSessionStep { expected, actual } => {
                write!(f, "step belongs to session '{actual}', expected '{expected}'")
            }
            ReportError::NegativeTimestamp { step_id, at_unix_ms } => {
                write!(f, "step '{step_id}' has negative timestamp {at_unix_ms}")
            }
            ReportError::PasswordFieldRefused { step_id } => {
                write!(
                    f,
                    "step '{step_id}' targets a password_field and cannot be included in a trace report"
                )
            }
            ReportError::InvalidElementKind { step_id, element_kind } => {
                write!(f, "step '{step_id}' has disallowed element_kind '{element_kind}'")
            }
            ReportError::InvalidDecided { step_id, decided } => {
                write!(f, "step '{step_id}' has disallowed decided value '{decided}'")
            }
            ReportError::InvalidOutcome { step_id, outcome } => {
                write!(f, "step '{step_id}' has disallowed outcome value '{outcome}'")
            }
            ReportError::UnredactedContent { step_id, field } => {
                write!(f, "step '{step_id}' contains unredacted content in field '{field}'")
            }
            ReportError::UnsupportedSchemaVersion { expected, actual } => {
                write!(
                    f,
                    "unsupported trace report schema_version {actual}, expected {expected}"
                )
            }
            ReportError::StepCountMismatch { declared, actual } => {
                write!(
                    f,
                    "trace report step_count {declared} does not match actual step count {actual}"
                )
            }
            ReportError::InvalidDigestFormat => {
                f.write_str("report_sha256 must be a 64-character lowercase ASCII hexadecimal digest")
            }
            ReportError::DigestMismatch => {
                f.write_str("report_sha256 does not match canonical report digest")
            }
            ReportError::Storage(msg) => write!(f, "trace report storage error: {msg}"),
        }
    }
}

impl std::error::Error for ReportError {}

pub(in crate::hands) fn is_valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id.trim() == session_id
        && !session_id.contains("..")
        && session_id.chars().all(|c| {
            !c.is_control()
                && !crate::pr_feedback::classify::is_hidden(c)
                && c != '/'
                && c != '\\'
        })
}

/// Strict allowlist of the 13 non-password `Kind` strings from `record_db::kind_word`.
fn validate_element_kind(step_id: &str, element_kind: Option<&str>) -> Result<(), ReportError> {
    match element_kind {
        None => Ok(()),
        Some(
            "button"
            | "link"
            | "menu_entry"
            | "menu"
            | "tab"
            | "text_field"
            | "tick"
            | "radio"
            | "list_item"
            | "tree_item"
            | "text"
            | "pane"
            | "other",
        ) => Ok(()),
        Some(other) if other.trim().eq_ignore_ascii_case("password_field") => {
            Err(ReportError::PasswordFieldRefused { step_id: step_id.to_string() })
        }
        Some(other) => Err(ReportError::InvalidElementKind {
            step_id: step_id.to_string(),
            element_kind: other.to_string(),
        }),
    }
}

fn validate_decided(step_id: &str, decided: &str) -> Result<(), ReportError> {
    match decided {
        "owner_yes" | "free_step" => Ok(()),
        other => Err(ReportError::InvalidDecided {
            step_id: step_id.to_string(),
            decided: other.to_string(),
        }),
    }
}

fn validate_outcome(step_id: &str, outcome: Option<&str>) -> Result<(), ReportError> {
    match outcome {
        None | Some("done" | "unconfirmed" | "not_done") => Ok(()),
        Some(other) => Err(ReportError::InvalidOutcome {
            step_id: step_id.to_string(),
            outcome: other.to_string(),
        }),
    }
}

fn redact_pem_blocks(input: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    const KEY_SUFFIX: &str = "PRIVATE KEY-----";

    if !input.contains(BEGIN) {
        return input.to_string();
    }

    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find(BEGIN) {
        let after_begin = &rest[start..];
        let header_end = after_begin.find('\n').unwrap_or(after_begin.len());
        let header_line = after_begin[..header_end].trim_end_matches('\r');
        if !header_line.ends_with(KEY_SUFFIX) {
            let advance = start + BEGIN.len();
            out.push_str(&rest[..advance]);
            rest = &rest[advance..];
            continue;
        }

        out.push_str(&rest[..start]);
        out.push_str("[REDACTED_SECRET]");

        let body = &after_begin[header_end..];
        let mut cursor = body;
        let mut found_end = None;
        while let Some(end_pos) = cursor.find(END) {
            let after_end = &cursor[end_pos..];
            let line_end = after_end.find('\n').unwrap_or(after_end.len());
            let end_line = after_end[..line_end].trim_end_matches('\r');
            if end_line.ends_with(KEY_SUFFIX) {
                found_end = Some((cursor.as_ptr() as usize - body.as_ptr() as usize) + end_pos + line_end);
                break;
            }
            cursor = &cursor[end_pos + END.len()..];
        }

        match found_end {
            Some(end_offset) => rest = &body[end_offset..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn redact_field(input: &str) -> String {
    redact_pem_blocks(&redact_persisted(input))
}

fn ensure_redacted(step_id: &str, field: &'static str, value: &str) -> Result<(), ReportError> {
    if redact_field(value) != value {
        return Err(ReportError::UnredactedContent {
            step_id: step_id.to_string(),
            field,
        });
    }
    Ok(())
}

fn hash_bytes(hasher: &mut Sha256, tag: &[u8], value: &[u8]) {
    hasher.update(tag);
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn hash_opt_str(hasher: &mut Sha256, tag: &[u8], value: Option<&str>) {
    hasher.update(tag);
    match value {
        Some(s) => {
            hasher.update([1u8]);
            hasher.update((s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
        }
        None => {
            hasher.update([0u8]);
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
pub(in crate::hands) fn digest_for_test(
    schema_version: u32,
    session_id: &str,
    step_count: usize,
    steps: &[TraceStepEntry],
) -> String {
    canonical_digest(schema_version, session_id, step_count, steps)
}

fn canonical_digest(
    schema_version: u32,
    session_id: &str,
    step_count: usize,
    steps: &[TraceStepEntry],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(REPORT_HASH_DOMAIN);
    hasher.update(b"ver");
    hasher.update(schema_version.to_le_bytes());
    hash_bytes(&mut hasher, b"sid", session_id.as_bytes());
    hasher.update(b"cnt");
    hasher.update((step_count as u64).to_le_bytes());

    for entry in steps {
        hasher.update(b"stp");
        hash_bytes(&mut hasher, b"id", entry.id.as_bytes());
        hasher.update(b"at");
        hasher.update(entry.at_unix_ms.to_le_bytes());
        hash_bytes(&mut hasher, b"prg", entry.program.as_bytes());
        hash_bytes(&mut hasher, b"op", entry.step.as_bytes());
        hash_opt_str(&mut hasher, b"ek", entry.element_kind.as_deref());
        hash_opt_str(&mut hasher, b"en", entry.element_name.as_deref());
        hash_opt_str(&mut hasher, b"txt", entry.text.as_deref());
        hash_bytes(&mut hasher, b"dec", entry.decided.as_bytes());
        hash_opt_str(&mut hasher, b"out", entry.outcome.as_deref());
    }

    hex_lower(&hasher.finalize())
}

fn constant_time_eq_bytes(expected: &[u8], actual: &[u8]) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&a, &b) in expected.iter().zip(actual.iter()) {
        diff |= black_box(a ^ b);
    }
    black_box(diff) == 0
}

/// Build a redacted, SHA-256-signed `TraceReport` from persisted steps.
pub(in crate::hands) fn build_report(
    session_id: &str,
    steps: &[StoredStep],
) -> Result<TraceReport, ReportError> {
    if !is_valid_session_id(session_id) {
        return Err(ReportError::EmptySessionId);
    }
    if steps.len() > MAX_REPORT_STEPS {
        return Err(ReportError::TooManySteps { count: steps.len(), max: MAX_REPORT_STEPS });
    }

    let mut entries = Vec::new();
    let mut seen_ids = HashSet::new();
    for s in steps {
        if s.session_id != session_id {
            return Err(ReportError::CrossSessionStep {
                expected: session_id.to_string(),
                actual: s.session_id.clone(),
            });
        }
        if s.at_unix_ms < 0 {
            return Err(ReportError::NegativeTimestamp {
                step_id: s.id.clone(),
                at_unix_ms: s.at_unix_ms,
            });
        }
        validate_element_kind(&s.id, s.element_kind.as_deref())?;
        validate_decided(&s.id, &s.decided)?;
        validate_outcome(&s.id, s.outcome.as_deref())?;

        let id = redact_field(&s.id);
        if id.trim().is_empty() {
            return Err(ReportError::InvalidStepId);
        }
        if !seen_ids.insert(id.clone()) {
            return Err(ReportError::DuplicateStepId { step_id: id });
        }

        entries.push(TraceStepEntry {
            id,
            at_unix_ms: s.at_unix_ms,
            program: redact_field(&s.program),
            step: redact_field(&s.step),
            element_kind: s.element_kind.clone(),
            element_name: s.element_name.as_deref().map(redact_field),
            text: s.text.as_deref().map(redact_field),
            decided: s.decided.clone(),
            outcome: s.outcome.clone(),
        });
    }

    let step_count = entries.len();
    let report_sha256 =
        canonical_digest(TRACE_REPORT_SCHEMA_VERSION, session_id, step_count, &entries);

    Ok(TraceReport {
        schema_version: TRACE_REPORT_SCHEMA_VERSION,
        session_id: session_id.to_string(),
        step_count,
        steps: entries,
        report_sha256,
    })
}

/// Verify structural invariants, redaction cleanliness, and the canonical
/// SHA-256 digest of `report`.
pub(in crate::hands) fn verify_report(report: &TraceReport) -> Result<(), ReportError> {
    if report.schema_version != TRACE_REPORT_SCHEMA_VERSION {
        return Err(ReportError::UnsupportedSchemaVersion {
            expected: TRACE_REPORT_SCHEMA_VERSION,
            actual: report.schema_version,
        });
    }
    if !is_valid_session_id(&report.session_id) {
        return Err(ReportError::EmptySessionId);
    }
    ensure_redacted("", "session_id", &report.session_id)?;
    if report.steps.len() > MAX_REPORT_STEPS {
        return Err(ReportError::TooManySteps {
            count: report.steps.len(),
            max: MAX_REPORT_STEPS,
        });
    }
    if report.step_count != report.steps.len() {
        return Err(ReportError::StepCountMismatch {
            declared: report.step_count,
            actual: report.steps.len(),
        });
    }

    let mut seen_ids = HashSet::new();
    for entry in &report.steps {
        if entry.id.trim().is_empty() {
            return Err(ReportError::InvalidStepId);
        }
        if !seen_ids.insert(entry.id.as_str()) {
            return Err(ReportError::DuplicateStepId { step_id: entry.id.clone() });
        }
        if entry.at_unix_ms < 0 {
            return Err(ReportError::NegativeTimestamp {
                step_id: entry.id.clone(),
                at_unix_ms: entry.at_unix_ms,
            });
        }
        validate_element_kind(&entry.id, entry.element_kind.as_deref())?;
        validate_decided(&entry.id, &entry.decided)?;
        validate_outcome(&entry.id, entry.outcome.as_deref())?;

        ensure_redacted(&entry.id, "id", &entry.id)?;
        ensure_redacted(&entry.id, "program", &entry.program)?;
        ensure_redacted(&entry.id, "step", &entry.step)?;
        if let Some(name) = entry.element_name.as_deref() {
            ensure_redacted(&entry.id, "element_name", name)?;
        }
        if let Some(text) = entry.text.as_deref() {
            ensure_redacted(&entry.id, "text", text)?;
        }
    }

    if report.report_sha256.len() != SHA256_HEX_LEN
        || !report
            .report_sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(ReportError::InvalidDigestFormat);
    }

    let expected = canonical_digest(
        report.schema_version,
        &report.session_id,
        report.step_count,
        &report.steps,
    );
    if !constant_time_eq_bytes(expected.as_bytes(), report.report_sha256.as_bytes()) {
        return Err(ReportError::DigestMismatch);
    }

    Ok(())
}
