#![cfg_attr(not(test), allow(dead_code))]
//! Portable SHA-256-sealed regression suite exporter and verifier (#67).
//!
//! Exports saved [`cases::Case`] rows into a deterministic, redacted,
//! SHA-256-sealed [`RegressionPack`] that can be archived, shared, and
//! verified offline without trusting the transport or storage medium.

use super::{cases, chat_turns, finder};
use crate::sandbox::redact_persisted;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;

/// Format version of [`RegressionPack`].
pub const SCHEMA_VERSION: u32 = 1;

/// Maximum field byte limit inherited from [`cases::MAX_FIELD_BYTES`].
pub const MAX_FIELD_BYTES: usize = cases::MAX_FIELD_BYTES;

/// Maximum serialized byte size allowed for one case's `input` JSON payload.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;

/// One redacted regression case inside a [`RegressionPack`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedCase {
    pub id: String,
    pub type_id: String,
    pub origin_table: String,
    pub origin_id: String,
    pub origin_at: String,
    pub app_version: Option<String>,
    pub session_id: Option<String>,
    pub expected: String,
    pub input: Value,
    pub created_at: String,
}

/// Deterministic, SHA-256-sealed export of regression cases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionPack {
    pub schema_version: u32,
    pub exported_at: String,
    pub case_count: usize,
    pub distinct_types: Vec<String>,
    pub cases: Vec<ExportedCase>,
    pub sha256: String,
}

/// Validation or integrity failure returned by [`build_regression_pack`] or
/// [`verify_regression_pack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackError {
    UnsupportedSchema(u32),
    TooManyCases { count: usize, max: usize },
    CaseCountMismatch { declared: usize, actual: usize },
    EmptyCaseId,
    DuplicateCaseId(String),
    CasesNotSorted,
    UnknownFailureType(String),
    DistinctTypesMismatch,
    UnredactedContent { case_id: String },
    FieldTooLarge { case_id: String, field: &'static str },
    InvalidDigestFormat,
    DigestMismatch,
    InvalidTimestamp,
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PackError::UnsupportedSchema(v) => write!(f, "unsupported regression pack schema version: {v}"),
            PackError::TooManyCases { count, max } => {
                write!(f, "regression pack has {count} cases, exceeding max {max}")
            }
            PackError::CaseCountMismatch { declared, actual } => {
                write!(f, "case_count mismatch: declared {declared}, actual {actual}")
            }
            PackError::EmptyCaseId => {
                write!(f, "case id must be non-empty, trimmed, and free of control characters")
            }
            PackError::DuplicateCaseId(id) => write!(f, "duplicate case id: {id}"),
            PackError::CasesNotSorted => write!(f, "cases must be sorted in ascending order by id"),
            PackError::UnknownFailureType(t) => write!(f, "unknown failure type: {t}"),
            PackError::DistinctTypesMismatch => write!(f, "distinct_types does not match sorted unique case types"),
            PackError::UnredactedContent { case_id } => {
                if case_id.is_empty() {
                    write!(f, "regression pack metadata contains unredacted content")
                } else {
                    write!(f, "case {case_id} contains unredacted content")
                }
            }
            PackError::FieldTooLarge { case_id, field } => {
                write!(f, "case {case_id} field '{field}' exceeds size limit")
            }
            PackError::InvalidDigestFormat => write!(f, "sha256 must be 64 lowercase hexadecimal characters"),
            PackError::DigestMismatch => write!(f, "regression pack sha256 digest mismatch"),
            PackError::InvalidTimestamp => write!(f, "exported_at must be a trimmed RFC 3339 timestamp"),
        }
    }
}

impl std::error::Error for PackError {}

/// Canonical digest input with deterministic struct field ordering.
#[derive(Serialize)]
struct CanonicalPayload<'a> {
    schema_version: u32,
    exported_at: &'a str,
    case_count: usize,
    distinct_types: &'a [String],
    cases: &'a [ExportedCase],
}

fn redact_and_clip(s: &str) -> String {
    finder::clip(&redact_persisted(s), MAX_FIELD_BYTES)
}

/// Recursively redact and clip every string and object key inside a JSON value.
pub fn redact_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(redact_and_clip(s)),
        Value::Array(arr) => Value::Array(arr.iter().map(redact_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, val)| (redact_and_clip(k), redact_value(val)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn str_has_unredacted(s: &str) -> bool {
    redact_persisted(s) != s
}

/// Return `true` if any string leaf or object key anywhere inside `v` would be
/// changed by [`redact_persisted`].
pub fn value_has_unredacted(v: &Value) -> bool {
    match v {
        Value::String(s) => str_has_unredacted(s),
        Value::Array(arr) => arr.iter().any(value_has_unredacted),
        Value::Object(map) => map.iter().any(|(k, val)| str_has_unredacted(k) || value_has_unredacted(val)),
        _ => false,
    }
}

fn value_exceeds_field_limit(v: &Value) -> bool {
    match v {
        Value::String(s) => s.len() > MAX_FIELD_BYTES,
        Value::Array(arr) => arr.iter().any(value_exceeds_field_limit),
        Value::Object(map) => map.iter().any(|(k, val)| k.len() > MAX_FIELD_BYTES || value_exceeds_field_limit(val)),
        _ => false,
    }
}

fn opt_has_unredacted(o: &Option<String>) -> bool {
    o.as_deref().is_some_and(str_has_unredacted)
}

fn case_has_unredacted(c: &ExportedCase) -> bool {
    str_has_unredacted(&c.id)
        || str_has_unredacted(&c.origin_at)
        || str_has_unredacted(&c.created_at)
        || str_has_unredacted(&c.expected)
        || str_has_unredacted(&c.origin_table)
        || str_has_unredacted(&c.origin_id)
        || opt_has_unredacted(&c.app_version)
        || opt_has_unredacted(&c.session_id)
        || value_has_unredacted(&c.input)
}

fn is_valid_rfc3339(ts: &str) -> bool {
    !ts.is_empty() && ts.trim() == ts && chrono::DateTime::parse_from_rfc3339(ts).is_ok()
}

fn is_valid_case_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control)
}

fn check_case_field_sizes(c: &ExportedCase) -> Result<(), PackError> {
    let checks: [(&'static str, usize); 7] = [
        ("id", c.id.len()),
        ("type_id", c.type_id.len()),
        ("origin_table", c.origin_table.len()),
        ("origin_id", c.origin_id.len()),
        ("origin_at", c.origin_at.len()),
        ("expected", c.expected.len()),
        ("created_at", c.created_at.len()),
    ];
    for (field, len) in checks {
        if len > MAX_FIELD_BYTES {
            return Err(PackError::FieldTooLarge { case_id: c.id.clone(), field });
        }
    }
    if c.app_version.as_deref().is_some_and(|s| s.len() > MAX_FIELD_BYTES) {
        return Err(PackError::FieldTooLarge { case_id: c.id.clone(), field: "app_version" });
    }
    if c.session_id.as_deref().is_some_and(|s| s.len() > MAX_FIELD_BYTES) {
        return Err(PackError::FieldTooLarge { case_id: c.id.clone(), field: "session_id" });
    }
    if value_exceeds_field_limit(&c.input) {
        return Err(PackError::FieldTooLarge { case_id: c.id.clone(), field: "input" });
    }
    let total_input_bytes = serde_json::to_vec(&c.input).map(|b| b.len()).unwrap_or(usize::MAX);
    if total_input_bytes > MAX_INPUT_BYTES {
        return Err(PackError::FieldTooLarge { case_id: c.id.clone(), field: "input" });
    }
    Ok(())
}

/// Compute the lowercase hex SHA-256 digest over the canonical JSON
/// representation of the pack (excluding the `sha256` field itself).
pub fn compute_pack_sha256(pack: &RegressionPack) -> String {
    let payload = CanonicalPayload {
        schema_version: pack.schema_version,
        exported_at: &pack.exported_at,
        case_count: pack.case_count,
        distinct_types: &pack.distinct_types,
        cases: &pack.cases,
    };
    let encoded = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&encoded);
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Constant-time byte-slice comparison via XOR fold.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Return `true` iff `s` is exactly 64 ASCII lowercase hex characters.
pub fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Build a deterministic, re-redacted, bounded, SHA-256-sealed
/// [`RegressionPack`] from saved regression cases.
pub fn build_regression_pack(cases_in: &[cases::Case], exported_at: &str) -> Result<RegressionPack, PackError> {
    if str_has_unredacted(exported_at) {
        return Err(PackError::UnredactedContent { case_id: String::new() });
    }
    if !is_valid_rfc3339(exported_at) {
        return Err(PackError::InvalidTimestamp);
    }
    let max_cases = cases::MAX_CASES as usize;
    if cases_in.len() > max_cases {
        return Err(PackError::TooManyCases { count: cases_in.len(), max: max_cases });
    }

    let mut seen_ids = BTreeSet::new();
    let mut type_set = BTreeSet::new();
    let mut exported = Vec::new();

    for c in cases_in {
        if !is_valid_case_id(&c.id) {
            return Err(PackError::EmptyCaseId);
        }
        if c.id.len() > MAX_FIELD_BYTES {
            return Err(PackError::FieldTooLarge { case_id: c.id.clone(), field: "id" });
        }
        if str_has_unredacted(&c.id) {
            return Err(PackError::UnredactedContent { case_id: c.id.clone() });
        }
        if !seen_ids.insert(c.id.clone()) {
            return Err(PackError::DuplicateCaseId(c.id.clone()));
        }
        if chat_turns::get(&c.draft.type_id).is_none() {
            return Err(PackError::UnknownFailureType(c.draft.type_id.clone()));
        }
        type_set.insert(c.draft.type_id.clone());

        let item = ExportedCase {
            id: c.id.clone(),
            type_id: c.draft.type_id.clone(),
            origin_table: redact_and_clip(&c.draft.origin_table),
            origin_id: redact_and_clip(&c.draft.origin_id),
            origin_at: redact_and_clip(&c.draft.origin_at),
            app_version: c.draft.app_version.as_deref().map(redact_and_clip),
            session_id: c.draft.session_id.as_deref().map(redact_and_clip),
            expected: redact_and_clip(&c.draft.expected),
            input: redact_value(&c.draft.input),
            created_at: redact_and_clip(&c.created_at),
        };
        if case_has_unredacted(&item) {
            return Err(PackError::UnredactedContent { case_id: item.id });
        }
        check_case_field_sizes(&item)?;
        exported.push(item);
    }

    exported.sort_by(|a, b| a.id.cmp(&b.id));
    let distinct_types: Vec<String> = type_set.into_iter().collect();
    let mut pack = RegressionPack {
        schema_version: SCHEMA_VERSION,
        exported_at: exported_at.to_string(),
        case_count: exported.len(),
        distinct_types,
        cases: exported,
        sha256: String::new(),
    };
    pack.sha256 = compute_pack_sha256(&pack);
    Ok(pack)
}

/// Verify schema, bounds, canonical ordering, taxonomy/chat_turns membership,
/// redaction hygiene, field sizes, distinct type list, and SHA-256 seal of a
/// [`RegressionPack`].
pub fn verify_regression_pack(pack: &RegressionPack) -> Result<(), PackError> {
    if pack.schema_version != SCHEMA_VERSION {
        return Err(PackError::UnsupportedSchema(pack.schema_version));
    }
    if str_has_unredacted(&pack.exported_at) {
        return Err(PackError::UnredactedContent { case_id: String::new() });
    }
    if !is_valid_rfc3339(&pack.exported_at) {
        return Err(PackError::InvalidTimestamp);
    }
    let max_cases = cases::MAX_CASES as usize;
    if pack.cases.len() > max_cases {
        return Err(PackError::TooManyCases { count: pack.cases.len(), max: max_cases });
    }
    if pack.case_count != pack.cases.len() {
        return Err(PackError::CaseCountMismatch { declared: pack.case_count, actual: pack.cases.len() });
    }

    let mut seen_ids = BTreeSet::new();
    let mut type_set = BTreeSet::new();

    for c in &pack.cases {
        if !is_valid_case_id(&c.id) {
            return Err(PackError::EmptyCaseId);
        }
        if !seen_ids.insert(c.id.as_str()) {
            return Err(PackError::DuplicateCaseId(c.id.clone()));
        }
        if chat_turns::get(&c.type_id).is_none() {
            return Err(PackError::UnknownFailureType(c.type_id.clone()));
        }
        if case_has_unredacted(c) {
            return Err(PackError::UnredactedContent { case_id: c.id.clone() });
        }
        check_case_field_sizes(c)?;
        type_set.insert(c.type_id.clone());
    }

    if !pack.cases.windows(2).all(|w| w[0].id < w[1].id) {
        return Err(PackError::CasesNotSorted);
    }

    let expected_types: Vec<String> = type_set.into_iter().collect();
    if pack.distinct_types != expected_types {
        return Err(PackError::DistinctTypesMismatch);
    }

    if !is_lower_hex_64(&pack.sha256) {
        return Err(PackError::InvalidDigestFormat);
    }
    let expected_digest = compute_pack_sha256(pack);
    if !constant_time_eq(pack.sha256.as_bytes(), expected_digest.as_bytes()) {
        return Err(PackError::DigestMismatch);
    }
    Ok(())
}

#[cfg(test)]
#[path = "regressions_tests.rs"]
mod tests;
