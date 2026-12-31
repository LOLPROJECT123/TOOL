#![cfg_attr(not(test), allow(dead_code))]
//! Strict universal search query parser & filter evaluator for Mobile Library (#138).

use crate::images::redact_delimited_secrets;
use crate::library::should_skip_name;
use crate::pr_feedback::classify::is_hidden;
use crate::sandbox::git_guard::is_git_name;
use std::fmt;

pub const MAX_QUERY_BYTES: usize = 512;
pub const MAX_TERMS: usize = 16;
pub const MAX_EXT_FILTERS: usize = 8;
pub const MAX_SNIPPET_CHARS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKindFilter {
    All,
    Files,
    Images,
    Chats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryQuery {
    pub kind: LibraryKindFilter,
    pub extensions: Vec<String>,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    pub terms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchableItem {
    pub kind: String,
    pub rel_path: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub snippet: String,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    TooLong,
    InvalidCharacters,
    UnknownKind(String),
    ConflictingKind,
    InvalidExtension(String),
    TooManyExtensions,
    InvalidByteBound(&'static str),
    ByteRangeInverted,
    TooManyTerms,
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::TooLong => write!(f, "query exceeds {MAX_QUERY_BYTES} bytes"),
            QueryError::InvalidCharacters => {
                write!(f, "query contains control or hidden characters")
            }
            QueryError::UnknownKind(k) => write!(f, "unknown kind filter: {k}"),
            QueryError::ConflictingKind => write!(f, "conflicting kind filters specified"),
            QueryError::InvalidExtension(ext) => write!(f, "invalid extension filter: {ext}"),
            QueryError::TooManyExtensions => {
                write!(f, "too many extension filters (max {MAX_EXT_FILTERS})")
            }
            QueryError::InvalidByteBound(field) => write!(f, "invalid {field} bound"),
            QueryError::ByteRangeInverted => write!(f, "min_bytes cannot exceed max_bytes"),
            QueryError::TooManyTerms => write!(f, "too many search terms (max {MAX_TERMS})"),
        }
    }
}

impl std::error::Error for QueryError {}

fn parse_kind(value: &str) -> Result<LibraryKindFilter, QueryError> {
    match value.to_ascii_lowercase().as_str() {
        "all" => Ok(LibraryKindFilter::All),
        "files" => Ok(LibraryKindFilter::Files),
        "images" => Ok(LibraryKindFilter::Images),
        "chats" => Ok(LibraryKindFilter::Chats),
        _ => Err(QueryError::UnknownKind(value.to_string())),
    }
}

fn parse_extension(value: &str) -> Result<String, QueryError> {
    let trimmed = value.strip_prefix('.').unwrap_or(value).to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.len() > 16
        || !trimmed.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(QueryError::InvalidExtension(value.to_string()));
    }
    Ok(trimmed)
}

pub fn parse_library_query(raw: &str) -> Result<LibraryQuery, QueryError> {
    if raw.len() > MAX_QUERY_BYTES {
        return Err(QueryError::TooLong);
    }
    if raw.chars().any(|c| c.is_control() || is_hidden(c)) {
        return Err(QueryError::InvalidCharacters);
    }

    let mut kind: Option<LibraryKindFilter> = None;
    let mut extensions: Vec<String> = Vec::new();
    let mut min_bytes: Option<u64> = None;
    let mut max_bytes: Option<u64> = None;
    let mut terms: Vec<String> = Vec::new();

    for token in raw.split_whitespace() {
        if let Some((key, value)) = token.split_once(':') {
            match key.to_ascii_lowercase().as_str() {
                "kind" => {
                    let parsed = parse_kind(value)?;
                    if let Some(existing) = kind {
                        if existing != parsed {
                            return Err(QueryError::ConflictingKind);
                        }
                    } else {
                        kind = Some(parsed);
                    }
                    continue;
                }
                "ext" => {
                    let ext = parse_extension(value)?;
                    if !extensions.contains(&ext) {
                        if extensions.len() >= MAX_EXT_FILTERS {
                            return Err(QueryError::TooManyExtensions);
                        }
                        extensions.push(ext);
                    }
                    continue;
                }
                "min_bytes" => {
                    let n = value
                        .parse::<u64>()
                        .map_err(|_| QueryError::InvalidByteBound("min_bytes"))?;
                    min_bytes = Some(min_bytes.map_or(n, |prev| prev.max(n)));
                    continue;
                }
                "max_bytes" => {
                    let n = value
                        .parse::<u64>()
                        .map_err(|_| QueryError::InvalidByteBound("max_bytes"))?;
                    max_bytes = Some(max_bytes.map_or(n, |prev| prev.min(n)));
                    continue;
                }
                _ => {}
            }
        }

        let term = token.to_lowercase();
        if !terms.contains(&term) {
            if terms.len() >= MAX_TERMS {
                return Err(QueryError::TooManyTerms);
            }
            terms.push(term);
        }
    }

    if let (Some(min), Some(max)) = (min_bytes, max_bytes) {
        if min > max {
            return Err(QueryError::ByteRangeInverted);
        }
    }

    Ok(LibraryQuery {
        kind: kind.unwrap_or(LibraryKindFilter::All),
        extensions,
        min_bytes,
        max_bytes,
        terms,
    })
}

fn is_reserved_dos_name(seg: &str) -> bool {
    let stem = seg
        .trim_end_matches(['.', ' '])
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    matches!(
        stem.to_ascii_uppercase().as_str(),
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

pub fn is_safe_rel_path(path: &str) -> bool {
    if path.is_empty()
        || path.trim() != path
        || path.starts_with(['/', '\\'])
        || path.ends_with(['/', '\\'])
        || path.contains(':')
        || path.chars().any(|c| c.is_control() || is_hidden(c))
    {
        return false;
    }
    for seg in path.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            return false;
        }
        let trimmed = seg.trim_end_matches(['.', ' ']);
        if trimmed.is_empty()
            || is_reserved_dos_name(seg)
            || is_git_name(seg)
            || should_skip_name(seg)
        {
            return false;
        }
    }
    true
}

fn strip_hidden_and_controls(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_control() {
            out.push(' ');
        } else if !is_hidden(c) {
            out.push(c);
        }
    }
    out
}

fn clean_and_redact(raw: &str) -> String {
    let stripped = strip_hidden_and_controls(raw);
    redact_delimited_secrets(&stripped)
}

fn searchable_text(raw: &str) -> String {
    clean_and_redact(raw)
        .replace("[REDACTED_SECRET]", "\n")
        .replace("[REDACTED_CANARY]", "\n")
        .replace("[REDACTED_EMAIL]", "\n")
        .replace("[REDACTED]", "\n")
        .to_lowercase()
}

pub fn sanitize_snippet(raw: &str) -> String {
    clean_and_redact(raw)
        .chars()
        .take(MAX_SNIPPET_CHARS)
        .collect()
}

fn extract_extension(name_or_path: &str) -> Option<String> {
    let file_name = name_or_path.rsplit(['/', '\\']).next().unwrap_or(name_or_path);
    let (stem, ext) = file_name.rsplit_once('.')?;
    if stem.trim_matches('.').is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

pub fn matches_item(query: &LibraryQuery, item: &SearchableItem) -> bool {
    if let Some(rel) = item.rel_path.as_deref() {
        if !is_safe_rel_path(rel) {
            return false;
        }
    }

    let item_kind = item.kind.to_ascii_lowercase();
    let kind_ok = match query.kind {
        LibraryKindFilter::All => matches!(item_kind.as_str(), "files" | "images" | "chats"),
        LibraryKindFilter::Files => item_kind == "files",
        LibraryKindFilter::Images => item_kind == "images",
        LibraryKindFilter::Chats => item_kind == "chats",
    };
    if !kind_ok {
        return false;
    }

    if !query.extensions.is_empty() {
        let candidate = clean_and_redact(item.rel_path.as_deref().unwrap_or(&item.title));
        match extract_extension(&candidate) {
            Some(ext) if query.extensions.contains(&ext) => {}
            _ => return false,
        }
    }

    if query.min_bytes.is_some() || query.max_bytes.is_some() {
        let Some(bytes) = item.bytes else {
            return false;
        };
        if let Some(min) = query.min_bytes {
            if bytes < min {
                return false;
            }
        }
        if let Some(max) = query.max_bytes {
            if bytes > max {
                return false;
            }
        }
    }

    if !query.terms.is_empty() {
        let title = searchable_text(&item.title);
        let subtitle = searchable_text(&item.subtitle);
        let snippet = searchable_text(&item.snippet);
        for term in &query.terms {
            if !title.contains(term) && !subtitle.contains(term) && !snippet.contains(term) {
                return false;
            }
        }
    }

    true
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod tests;
