//! Thread-safe, bounded workspace file-claim and read-set invalidation registry (#33).
//!
//! Coordinates concurrent agents editing the same workspace by requiring an
//! active exclusive claim plus a fresh read receipt before committing writes.
//! When one agent commits a new hash for a file, every other agent's read entry
//! for that canonical path is marked invalidated until it re-reads.

#![cfg_attr(not(test), allow(dead_code))]

use serde::Serialize;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

/// Maximum number of active file claims tracked across all agents.
pub const MAX_CLAIMS: usize = 2048;
/// Maximum number of read-set entries tracked per agent.
pub const MAX_READ_ENTRIES_PER_AGENT: usize = 4096;
/// Maximum number of distinct files tracked in the registry.
pub const MAX_TRACKED_FILES: usize = 4096;
/// Maximum number of distinct agents tracked in the read-set map.
pub const MAX_TRACKED_AGENTS: usize = 256;
/// Minimum allowed claim TTL in seconds.
pub const MIN_TTL_SECS: i64 = 1;
/// Maximum allowed claim TTL in seconds.
pub const MAX_TTL_SECS: i64 = 3600;
/// Maximum length of an agent identifier in Unicode scalar values.
pub const MAX_AGENT_ID_CHARS: usize = 128;
/// Maximum length of a workspace-relative path in bytes.
pub const MAX_PATH_BYTES: usize = 1024;

/// Current UTC Unix timestamp in seconds.
pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Errors returned by [`ClaimRegistry`] operations and input validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    InvalidPath(String),
    InvalidAgentId,
    InvalidSha256,
    InvalidTtl(i64),
    CapacityExceeded(&'static str),
    HeldByOther {
        path: String,
        holder: String,
        expires_at: i64,
    },
    NoActiveClaim {
        path: String,
    },
    MustReadBeforeWrite {
        path: String,
    },
    StaleRead {
        path: String,
        observed_version: u64,
        current_version: u64,
        observed_sha256: String,
        current_sha256: String,
    },
    Internal(String),
}

impl fmt::Display for ClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClaimError::InvalidPath(reason) => write!(f, "invalid workspace path: {reason}"),
            ClaimError::InvalidAgentId => write!(f, "invalid agent id"),
            ClaimError::InvalidSha256 => write!(f, "invalid sha256 digest"),
            ClaimError::InvalidTtl(ttl) => write!(
                f,
                "invalid claim ttl {ttl} (must be {MIN_TTL_SECS}..={MAX_TTL_SECS} seconds)"
            ),
            ClaimError::CapacityExceeded(kind) => write!(f, "claim registry capacity exceeded: {kind}"),
            ClaimError::HeldByOther {
                path,
                holder,
                expires_at,
            } => write!(
                f,
                "claim on '{path}' is held by '{holder}' until {expires_at}"
            ),
            ClaimError::NoActiveClaim { path } => write!(f, "no active claim on '{path}'"),
            ClaimError::MustReadBeforeWrite { path } => {
                write!(f, "must read '{path}' before writing")
            }
            ClaimError::StaleRead {
                path,
                observed_version,
                current_version,
                observed_sha256,
                current_sha256,
            } => write!(
                f,
                "stale read for '{path}': observed v{observed_version} ({observed_sha256}), current v{current_version} ({current_sha256})"
            ),
            ClaimError::Internal(msg) => write!(f, "claim registry internal error: {msg}"),
        }
    }
}

impl Error for ClaimError {}

/// An active exclusive write claim held by an agent for a workspace file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileClaim {
    pub path: String,
    pub agent_id: String,
    pub acquired_at: i64,
    pub expires_at: i64,
}

/// Recorded read receipt for an agent observing a workspace file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadEntry {
    pub path: String,
    pub observed_version: u64,
    pub content_sha256: String,
    pub read_at: i64,
    pub invalidated: bool,
}

/// Confirmation returned after a write commit advances a file's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitReceipt {
    pub path: String,
    pub version: u64,
    pub invalidated_agents: Vec<String>,
}

/// Normalize and validate a workspace-relative file path.
///
/// Returns `(display_posix_path, canonical_lowercase_key)`.
/// Rejects empty paths, paths over [`MAX_PATH_BYTES`], leading/trailing
/// whitespace, NUL/control characters, absolute Unix/Windows paths, Windows
/// drive prefixes, `..` traversal segments, trailing directory separators,
/// alternate data stream colons, and paths that collapse to empty after
/// removing `.` segments.
pub fn normalize_workspace_rel_path(raw: &str) -> Result<(String, String), ClaimError> {
    if raw.is_empty() {
        return Err(ClaimError::InvalidPath("empty path".into()));
    }
    if raw.len() > MAX_PATH_BYTES {
        return Err(ClaimError::InvalidPath("path exceeds maximum length".into()));
    }
    if raw.trim() != raw {
        return Err(ClaimError::InvalidPath("leading or trailing whitespace".into()));
    }
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(ClaimError::InvalidPath("contains control character".into()));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(ClaimError::InvalidPath("absolute path not allowed".into()));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(ClaimError::InvalidPath("directory path not allowed".into()));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ClaimError::InvalidPath("drive prefix not allowed".into()));
    }

    let posix = raw.replace('\\', "/");
    if let Some(last) = posix.rsplit('/').next() {
        if last.is_empty() || last == "." || last == ".." {
            return Err(ClaimError::InvalidPath("invalid final path segment".into()));
        }
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in posix.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(ClaimError::InvalidPath("parent traversal not allowed".into()));
        }
        if seg.trim() != seg {
            return Err(ClaimError::InvalidPath(
                "leading or trailing whitespace in path segment".into(),
            ));
        }
        if seg.ends_with('.') {
            return Err(ClaimError::InvalidPath(
                "trailing dot in path segment not allowed".into(),
            ));
        }
        if seg.contains(':') {
            return Err(ClaimError::InvalidPath("colon in path segment not allowed".into()));
        }
        if is_windows_reserved_device(seg) {
            return Err(ClaimError::InvalidPath(
                "reserved device name not allowed".into(),
            ));
        }
        segments.push(seg);
    }

    if segments.is_empty() {
        return Err(ClaimError::InvalidPath("path resolves to empty".into()));
    }

    let display = segments.join("/");
    let key = display.to_lowercase();
    Ok((display, key))
}

fn is_windows_reserved_device(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || {
        let bytes = upper.as_bytes();
        bytes.len() == 4
            && (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT"))
            && (b'1'..=b'9').contains(&bytes[3])
    }
}

/// Validate an agent identifier: non-empty, no leading/trailing whitespace,
/// at most [`MAX_AGENT_ID_CHARS`] chars, and no control characters.
pub fn validate_agent_id(agent_id: &str) -> Result<&str, ClaimError> {
    if agent_id.is_empty()
        || agent_id.trim() != agent_id
        || agent_id.chars().count() > MAX_AGENT_ID_CHARS
        || agent_id.chars().any(char::is_control)
    {
        return Err(ClaimError::InvalidAgentId);
    }
    Ok(agent_id)
}

/// Validate a lowercase hexadecimal SHA-256 digest (exact 64 ASCII chars).
pub fn validate_sha256(hex: &str) -> Result<&str, ClaimError> {
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ClaimError::InvalidSha256);
    }
    Ok(hex)
}

/// Validate a claim TTL in seconds within `MIN_TTL_SECS..=MAX_TTL_SECS`.
pub fn validate_ttl(ttl_secs: i64) -> Result<i64, ClaimError> {
    if !(MIN_TTL_SECS..=MAX_TTL_SECS).contains(&ttl_secs) {
        return Err(ClaimError::InvalidTtl(ttl_secs));
    }
    Ok(ttl_secs)
}

#[derive(Clone, Copy)]
struct Limits {
    max_claims: usize,
    max_read_entries_per_agent: usize,
    max_tracked_files: usize,
    max_tracked_agents: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_claims: MAX_CLAIMS,
            max_read_entries_per_agent: MAX_READ_ENTRIES_PER_AGENT,
            max_tracked_files: MAX_TRACKED_FILES,
            max_tracked_agents: MAX_TRACKED_AGENTS,
        }
    }
}

struct FileState {
    version: u64,
    current_sha256: Option<String>,
}

struct Inner {
    limits: Limits,
    claims: HashMap<String, FileClaim>,
    files: HashMap<String, FileState>,
    reads: HashMap<String, HashMap<String, ReadEntry>>,
}

impl Inner {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            claims: HashMap::new(),
            files: HashMap::new(),
            reads: HashMap::new(),
        }
    }

    fn prune_expired_locked(&mut self, now: i64) {
        self.claims.retain(|_, claim| claim.expires_at > now);
    }

    fn gc_unreferenced_files_locked(&mut self) {
        let claims = &self.claims;
        let reads = &self.reads;
        self.files.retain(|key, file| {
            file.version > 0
                || claims.contains_key(key)
                || reads.values().any(|entries| entries.contains_key(key))
        });
    }
}

/// Cloneable handle to the in-memory workspace claim and read-set registry.
#[derive(Clone)]
pub struct ClaimRegistry {
    inner: Arc<Mutex<Inner>>,
}

impl Default for ClaimRegistry {
    fn default() -> Self {
        Self::with_limits_inner(Limits::default())
    }
}

impl ClaimRegistry {
    /// Construct a new registry with default capacity limits.
    pub fn new() -> Self {
        Self::default()
    }

    fn with_limits_inner(limits: Limits) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::new(limits))),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(
        max_claims: usize,
        max_read_entries_per_agent: usize,
        max_tracked_files: usize,
        max_tracked_agents: usize,
    ) -> Self {
        Self::with_limits_inner(Limits {
            max_claims,
            max_read_entries_per_agent,
            max_tracked_files,
            max_tracked_agents,
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Inner>, ClaimError> {
        self.inner
            .lock()
            .map_err(|_| ClaimError::Internal("registry mutex poisoned".into()))
    }

    /// Record that `agent_id` read `rel_path` with digest `content_sha256` at `now`.
    ///
    /// Tracks the file at version `0` if it has never been committed. If a prior
    /// commit or read recorded a different `current_sha256`, this treats it as an
    /// external disk edit: it advances the file version, updates `current_sha256`
    /// to `content_sha256`, and invalidates all other agents' reads for that file
    /// before recording the caller's fresh read.
    pub fn record_read(
        &self,
        agent_id: &str,
        rel_path: &str,
        content_sha256: &str,
        now: i64,
    ) -> Result<ReadEntry, ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let (display, key) = normalize_workspace_rel_path(rel_path)?;
        let sha = validate_sha256(content_sha256)?;

        let mut inner = self.lock()?;
        if !inner.reads.contains_key(agent) && inner.reads.len() >= inner.limits.max_tracked_agents {
            return Err(ClaimError::CapacityExceeded("tracked_agents"));
        }

        if !inner.files.contains_key(&key) && inner.files.len() >= inner.limits.max_tracked_files {
            inner.gc_unreferenced_files_locked();
            if inner.files.len() >= inner.limits.max_tracked_files {
                return Err(ClaimError::CapacityExceeded("tracked_files"));
            }
        }

        let max_reads = inner.limits.max_read_entries_per_agent;
        let existing_agent_len = inner.reads.get(agent).map_or(0, HashMap::len);
        let replacing = inner
            .reads
            .get(agent)
            .is_some_and(|entries| entries.contains_key(&key));
        if !replacing && existing_agent_len >= max_reads {
            return Err(ClaimError::CapacityExceeded("read_entries_per_agent"));
        }

        let (observed_version, external_edit_detected) = {
            let file = inner.files.entry(key.clone()).or_insert_with(|| FileState {
                version: 0,
                current_sha256: None,
            });
            if file.current_sha256.as_deref().is_some_and(|committed| committed != sha) {
                let next_ver = file
                    .version
                    .checked_add(1)
                    .ok_or_else(|| ClaimError::Internal("file version overflow".into()))?;
                file.version = next_ver;
                file.current_sha256 = Some(sha.to_owned());
                (next_ver, true)
            } else {
                (file.version, false)
            }
        };

        if external_edit_detected {
            for (other_agent, entries) in inner.reads.iter_mut() {
                if other_agent == agent {
                    continue;
                }
                if let Some(other_entry) = entries.get_mut(&key) {
                    other_entry.invalidated = true;
                }
            }
        }

        let entry = ReadEntry {
            path: display,
            observed_version,
            content_sha256: sha.to_owned(),
            read_at: now,
            invalidated: false,
        };

        inner
            .reads
            .entry(agent.to_owned())
            .or_default()
            .insert(key, entry.clone());

        Ok(entry)
    }

    /// Acquire or renew an exclusive claim on `rel_path` for `agent_id`.
    pub fn acquire_claim(
        &self,
        agent_id: &str,
        rel_path: &str,
        ttl_secs: i64,
        now: i64,
    ) -> Result<FileClaim, ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let (display, key) = normalize_workspace_rel_path(rel_path)?;
        let ttl = validate_ttl(ttl_secs)?;

        let mut inner = self.lock()?;
        inner.prune_expired_locked(now);

        if let Some(existing) = inner.claims.get_mut(&key) {
            if existing.agent_id != agent {
                return Err(ClaimError::HeldByOther {
                    path: existing.path.clone(),
                    holder: existing.agent_id.clone(),
                    expires_at: existing.expires_at,
                });
            }
            existing.path = display;
            existing.acquired_at = now;
            existing.expires_at = now.saturating_add(ttl);
            return Ok(existing.clone());
        }

        if inner.claims.len() >= inner.limits.max_claims {
            return Err(ClaimError::CapacityExceeded("claims"));
        }

        let claim = FileClaim {
            path: display,
            agent_id: agent.to_owned(),
            acquired_at: now,
            expires_at: now.saturating_add(ttl),
        };
        inner.claims.insert(key, claim.clone());
        Ok(claim)
    }

    /// Verify that `agent_id` holds an active claim on `rel_path` and has an
    /// un-invalidated read matching the current version and `disk_sha256`.
    pub fn check_write_freshness(
        &self,
        agent_id: &str,
        rel_path: &str,
        disk_sha256: &str,
        now: i64,
    ) -> Result<(), ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let (display, key) = normalize_workspace_rel_path(rel_path)?;
        let disk_sha = validate_sha256(disk_sha256)?;

        let mut inner = self.lock()?;
        inner.prune_expired_locked(now);
        check_write_freshness_locked(&inner, agent, &display, &key, disk_sha)
    }

    /// Atomically verify claim ownership and read freshness, advance the file
    /// version, record `new_sha256`, and invalidate all other agents' reads.
    pub fn commit_write(
        &self,
        agent_id: &str,
        rel_path: &str,
        prev_disk_sha256: &str,
        new_sha256: &str,
        now: i64,
    ) -> Result<CommitReceipt, ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let (display, key) = normalize_workspace_rel_path(rel_path)?;
        let prev_sha = validate_sha256(prev_disk_sha256)?;
        let next_sha = validate_sha256(new_sha256)?;

        let mut inner = self.lock()?;
        inner.prune_expired_locked(now);
        check_write_freshness_locked(&inner, agent, &display, &key, prev_sha)?;

        let new_version = {
            let file = inner.files.entry(key.clone()).or_insert_with(|| FileState {
                version: 0,
                current_sha256: None,
            });
            let next_ver = file
                .version
                .checked_add(1)
                .ok_or_else(|| ClaimError::Internal("file version overflow".into()))?;
            file.version = next_ver;
            file.current_sha256 = Some(next_sha.to_owned());
            next_ver
        };

        let mut invalidated_agents: Vec<String> = Vec::new();
        for (other_agent, entries) in inner.reads.iter_mut() {
            if other_agent == agent {
                continue;
            }
            if let Some(entry) = entries.get_mut(&key) {
                entry.invalidated = true;
                invalidated_agents.push(other_agent.clone());
            }
        }
        invalidated_agents.sort();

        inner.reads.entry(agent.to_owned()).or_default().insert(
            key,
            ReadEntry {
                path: display.clone(),
                observed_version: new_version,
                content_sha256: next_sha.to_owned(),
                read_at: now,
                invalidated: false,
            },
        );

        Ok(CommitReceipt {
            path: display,
            version: new_version,
            invalidated_agents,
        })
    }

    /// Release an active claim on `rel_path` if owned by `agent_id`.
    ///
    /// Returns `Ok(true)` if released, `Ok(false)` if absent or expired, and
    /// `Err(ClaimError::HeldByOther { .. })` if actively held by another agent.
    pub fn release_claim(
        &self,
        agent_id: &str,
        rel_path: &str,
        now: i64,
    ) -> Result<bool, ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let (_display, key) = normalize_workspace_rel_path(rel_path)?;

        let mut inner = self.lock()?;
        inner.prune_expired_locked(now);

        if let Some(existing) = inner.claims.get(&key) {
            if existing.agent_id != agent {
                return Err(ClaimError::HeldByOther {
                    path: existing.path.clone(),
                    holder: existing.agent_id.clone(),
                    expires_at: existing.expires_at,
                });
            }
            inner.claims.remove(&key);
            return Ok(true);
        }

        Ok(false)
    }

    /// Release all claims currently held by `agent_id`, drop its read-set entries,
    /// and garbage-collect unreferenced `version == 0` file entries.
    pub fn release_all_for_agent(&self, agent_id: &str) -> Result<usize, ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let mut inner = self.lock()?;
        let before = inner.claims.len();
        inner.claims.retain(|_, claim| claim.agent_id != agent);
        inner.reads.remove(agent);
        inner.gc_unreferenced_files_locked();
        Ok(before - inner.claims.len())
    }

    /// Return all stale or invalidated read entries for `agent_id`, sorted by path.
    pub fn stale_reads_for_agent(&self, agent_id: &str) -> Result<Vec<ReadEntry>, ClaimError> {
        let agent = validate_agent_id(agent_id)?;
        let inner = self.lock()?;

        let mut stale: Vec<ReadEntry> = Vec::new();
        if let Some(entries) = inner.reads.get(agent) {
            for (key, entry) in entries {
                let file_opt = inner.files.get(key);
                let current_version = file_opt.map_or(0, |f| f.version);
                let sha_mismatch = file_opt
                    .and_then(|f| f.current_sha256.as_deref())
                    .is_some_and(|s| s != entry.content_sha256);
                if entry.invalidated || entry.observed_version != current_version || sha_mismatch {
                    stale.push(entry.clone());
                }
            }
        }
        stale.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(stale)
    }
}

fn check_write_freshness_locked(
    inner: &Inner,
    agent_id: &str,
    display_path: &str,
    key: &str,
    disk_sha256: &str,
) -> Result<(), ClaimError> {
    match inner.claims.get(key) {
        Some(claim) if claim.agent_id != agent_id => {
            return Err(ClaimError::HeldByOther {
                path: claim.path.clone(),
                holder: claim.agent_id.clone(),
                expires_at: claim.expires_at,
            });
        }
        Some(_) => {}
        None => {
            return Err(ClaimError::NoActiveClaim {
                path: display_path.to_owned(),
            });
        }
    }

    let Some(entry) = inner.reads.get(agent_id).and_then(|m| m.get(key)) else {
        return Err(ClaimError::MustReadBeforeWrite {
            path: display_path.to_owned(),
        });
    };

    let (current_version, current_sha_opt) = match inner.files.get(key) {
        Some(file) => (file.version, file.current_sha256.as_deref()),
        None => (0, None),
    };

    let disk_mismatch_with_read = entry.content_sha256 != disk_sha256;
    let disk_mismatch_with_committed = current_sha_opt.is_some_and(|s| s != disk_sha256);

    if entry.invalidated
        || entry.observed_version != current_version
        || disk_mismatch_with_read
        || disk_mismatch_with_committed
    {
        let reported_current_sha = if entry.invalidated || entry.observed_version != current_version
        {
            current_sha_opt.unwrap_or(disk_sha256)
        } else {
            disk_sha256
        };
        return Err(ClaimError::StaleRead {
            path: display_path.to_owned(),
            observed_version: entry.observed_version,
            current_version,
            observed_sha256: entry.content_sha256.clone(),
            current_sha256: reported_current_sha.to_owned(),
        });
    }

    Ok(())
}

#[cfg(test)]
#[path = "file_claims_tests.rs"]
mod tests;
