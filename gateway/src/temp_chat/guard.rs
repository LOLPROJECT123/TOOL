#![cfg_attr(not(test), allow(dead_code))]

//! Zero-persistence audit verifier and per-profile Mobile Shell pin manifest
//! validator for temporary chat (#137).

use crate::pr_feedback::classify::is_hidden;
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

/// Fixed allowlist of real TOOL `(table, column)` pairs checked for stray
/// temporary-chat rows. Intentionally excludes `usage_ledger`, `spend_ledger`,
/// and `audit_log`, which legitimately record the fixed label `super::LABEL`.
const ZERO_PERSISTENCE_TARGETS: &[(&str, &str)] = &[
    ("sessions", "id"),
    ("events", "session_id"),
    ("event_reasoning", "session_id"),
    ("compaction_snapshots", "session_id"),
    ("context_requests", "session_id"),
    ("context_blobs", "session_id"),
    ("trace_spans", "session_id"),
    ("memory_items", "scope_id"),
    ("memory_curation", "source_session_id"),
    ("memory_chat_privacy", "session_id"),
    ("btw_questions", "session_id"),
    ("rewind_checkpoints", "session_id"),
];

/// Maximum number of pinned tiles allowed per profile in the Mobile Shell.
pub const MAX_PINS_PER_PROFILE: usize = 6;
/// Maximum number of profiles allowed in a single pin manifest.
pub const MAX_PROFILES: usize = 16;
/// Maximum length (in Unicode scalar values) of a profile identifier.
pub const MAX_PROFILE_ID_CHARS: usize = 64;
/// Maximum byte length echoed for an unknown tile label.
const MAX_ECHOED_TILE_BYTES: usize = 32;

/// Closed allowlist of valid Mobile Shell tile identifiers.
pub const VALID_TILE_IDS: &[&str] = &[
    "home",
    "agent",
    "images",
    "library",
    "code",
    "projects",
    "scheduled",
    "plugins",
    "voice",
    "settings",
    "temp_chat",
    "os_integration",
    "inbox",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableLeak {
    pub table: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZeroRowsReport {
    pub zero_rows_ok: bool,
    pub checked_tables: Vec<String>,
    pub leaks: Vec<TableLeak>,
}

fn is_safe_ident(ident: &str) -> bool {
    !ident.is_empty()
        && ident
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, String> {
    debug_assert!(is_safe_ident(table));
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [table],
            |row| row.get(0),
        )
        .map_err(|e| format!("failed checking table {table}: {e}"))?;
    Ok(count > 0)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    debug_assert!(is_safe_ident(table));
    debug_assert!(is_safe_ident(column));
    let mut stmt = conn
        .prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")
        .map_err(|e| format!("failed inspecting columns for {table}: {e}"))?;
    stmt.exists([table, column])
        .map_err(|e| format!("failed querying columns for {table}: {e}"))
}

fn matches_temp_label(value: &str, label: &str) -> bool {
    let mut label_chars = label.chars();
    for c in value.chars() {
        if c.is_control() || c.is_whitespace() || is_hidden(c) {
            continue;
        }
        match label_chars.next() {
            Some(expected) if c.eq_ignore_ascii_case(&expected) => {}
            _ => return false,
        }
    }
    label_chars.next().is_none()
}

/// Verifies that no persisted row across the allowlisted tables carries the
/// temporary-chat label (`super::LABEL`).
///
/// Only tables and columns that exist in `conn` are queried. Rows are streamed
/// and compared in Rust after stripping control, whitespace, and hidden
/// characters. Never stores or returns row contents — only checked table names
/// and aggregate leak counts.
pub fn verify_temp_chat_zero_rows(conn: &Connection) -> Result<ZeroRowsReport, String> {
    let mut checked_tables = Vec::new();
    let mut leaks = Vec::new();

    for &(table, column) in ZERO_PERSISTENCE_TARGETS {
        debug_assert!(is_safe_ident(table));
        debug_assert!(is_safe_ident(column));
        if !table_exists(conn, table)? {
            continue;
        }
        if !column_exists(conn, table, column)? {
            continue;
        }
        checked_tables.push(table.to_string());

        // `table` and `column` come strictly from ZERO_PERSISTENCE_TARGETS and
        // are asserted to match `[a-z0-9_]+`.
        let sql = format!("SELECT \"{column}\" FROM \"{table}\" WHERE \"{column}\" IS NOT NULL");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("failed preparing scan for {table}: {e}"))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| format!("failed scanning rows in {table}: {e}"))?;
        let mut count: i64 = 0;

        while let Some(row) = rows
            .next()
            .map_err(|e| format!("failed reading row in {table}: {e}"))?
        {
            let value = match row
                .get_ref(0)
                .map_err(|e| format!("failed reading column value in {table}: {e}"))?
            {
                ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(_) => continue,
                },
                _ => continue,
            };
            if matches_temp_label(value, super::LABEL) {
                count += 1;
            }
        }

        if count > 0 {
            leaks.push(TableLeak {
                table: table.to_string(),
                count,
            });
        }
    }

    Ok(ZeroRowsReport {
        zero_rows_ok: leaks.is_empty(),
        checked_tables,
        leaks,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilePinManifest {
    pub profiles: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinError {
    TooManyProfiles,
    InvalidProfileId(String),
    TooManyPins { profile_id: String, count: usize },
    UnknownTile(String),
    DuplicatePin { profile_id: String, tile_id: String },
}

impl fmt::Display for PinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PinError::TooManyProfiles => {
                write!(f, "too many profiles (max {MAX_PROFILES})")
            }
            PinError::InvalidProfileId(reason) => {
                write!(f, "invalid profile id: {reason}")
            }
            PinError::TooManyPins { profile_id, count } => {
                write!(
                    f,
                    "profile '{profile_id}' has {count} pins (max {MAX_PINS_PER_PROFILE})"
                )
            }
            PinError::UnknownTile(tile_id) => {
                write!(f, "unknown tile: {tile_id}")
            }
            PinError::DuplicatePin {
                profile_id,
                tile_id,
            } => {
                write!(f, "duplicate pin '{tile_id}' in profile '{profile_id}'")
            }
        }
    }
}

impl std::error::Error for PinError {}

fn validate_profile_id(profile_id: &str) -> Result<(), PinError> {
    if profile_id.is_empty() {
        return Err(PinError::InvalidProfileId("must not be empty".to_string()));
    }
    if profile_id.trim() != profile_id {
        return Err(PinError::InvalidProfileId(
            "must not have leading or trailing whitespace".to_string(),
        ));
    }
    if profile_id.chars().count() > MAX_PROFILE_ID_CHARS {
        return Err(PinError::InvalidProfileId(format!(
            "exceeds maximum length of {MAX_PROFILE_ID_CHARS} characters"
        )));
    }
    if profile_id
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || is_hidden(c))
    {
        return Err(PinError::InvalidProfileId(
            "contains disallowed control, hidden, or whitespace character".to_string(),
        ));
    }
    Ok(())
}

fn sanitize_tile_label(tile: &str) -> String {
    if tile.is_empty() {
        return "(empty)".to_string();
    }
    if tile.len() > MAX_ECHOED_TILE_BYTES
        || !tile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return "(invalid tile label)".to_string();
    }
    tile.to_string()
}

/// Validates a per-profile Mobile Shell pin manifest and returns the
/// deterministic SHA-256 hex digest of its canonical sorted JSON representation.
pub fn validate_pin_manifest(manifest: &ProfilePinManifest) -> Result<String, PinError> {
    if manifest.profiles.len() > MAX_PROFILES {
        return Err(PinError::TooManyProfiles);
    }

    for (profile_id, tiles) in &manifest.profiles {
        validate_profile_id(profile_id)?;

        if tiles.len() > MAX_PINS_PER_PROFILE {
            return Err(PinError::TooManyPins {
                profile_id: profile_id.clone(),
                count: tiles.len(),
            });
        }

        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for tile in tiles {
            if tile.trim() != tile || !VALID_TILE_IDS.contains(&tile.as_str()) {
                return Err(PinError::UnknownTile(sanitize_tile_label(tile)));
            }
            if !seen.insert(tile.as_str()) {
                return Err(PinError::DuplicatePin {
                    profile_id: profile_id.clone(),
                    tile_id: tile.clone(),
                });
            }
        }
    }

    let canonical = serde_json::to_vec(&manifest.profiles)
        .expect("BTreeMap<String, Vec<String>> serialization cannot fail");
    let digest = Sha256::digest(&canonical);
    let mut hex = String::new();
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}
