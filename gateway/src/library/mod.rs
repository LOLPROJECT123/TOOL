//! Mobile Library universal search & honest storage summary (#138).
//!
//! - Searches local workspace files, saved mobile patterns, and chats.
//! - Workspace-confined traversal: skips `.git`, `target`, `node_modules`,
//!   `.next`, `dist`, `.harness-worktrees`, sensitive files via
//!   `crate::search::is_sensitive_file_name`, and symlinks/junctions.
//! - Redacts full text FIRST via `sandbox::redact_persisted` + delimiter-aware
//!   token scrubbing BEFORE matching or snippet slicing.
//! - Honest limits & errors: marks `truncated` when only the last 40 messages
//!   of a chat are searched, when a file exceeds 256 KB, when the 4 MB total read
//!   budget is hit, or when a result list is capped. One unreadable chat never
//!   fails the rest of chat search.

use crate::api::AppState;
use crate::db::Database;
use crate::images::redact_delimited_secrets;
use crate::principal::OwnerOnly;
use crate::sandbox::project_files::{self, NotOpened};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::Path;

pub mod query;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".next",
    "dist",
    ".harness-worktrees",
];
const MAX_ENTRIES_VISITED: usize = 2_000;
const MAX_FILE_READ_BYTES: u64 = 256 * 1024;
const MAX_TOTAL_READ_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_RESULTS: usize = 60;
const PER_KIND_LIMIT: usize = 20;
const MAX_SESSIONS_SCANNED: usize = 200;
const MAX_EVENTS_PER_SESSION: usize = 40;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/library/search", get(search_handler))
        .route("/library/storage", get(storage_handler))
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResultItem {
    pub id: String,
    pub kind: String, // files | images | chats
    pub title: String,
    pub subtitle: String,
    pub snippet: String,
    pub bytes: Option<u64>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageBucket {
    pub readable: bool,
    pub bytes: Option<u64>,
    pub count: Option<usize>,
    pub error: Option<String>,
}

#[derive(Debug)]
struct WalkStats {
    truncated: bool,
    unreadable_dirs: usize,
}

pub fn should_skip_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SKIP_DIRS.contains(&lower.as_str()) || crate::search::is_sensitive_file_name(name)
}

fn is_text_like(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some(
            "md" | "txt"
                | "rs"
                | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "json"
                | "toml"
                | "yaml"
                | "yml"
                | "css"
                | "html"
                | "svg"
                | "py"
                | "sql"
                | "csv"
        )
    )
}

/// Slice a snippet from already-redacted text.
fn make_snippet_from_redacted(redacted_text: &str, needle: &str) -> String {
    let raw = if needle.is_empty() {
        redacted_text.chars().take(160).collect::<String>()
    } else {
        let lower = redacted_text.to_ascii_lowercase();
        let needle_lower = needle.to_ascii_lowercase();
        if let Some(pos) = lower.find(&needle_lower) {
            let start = pos.saturating_sub(48);
            let slice_start = redacted_text
                .char_indices()
                .map(|(i, _)| i)
                .find(|&i| i >= start)
                .unwrap_or(0);
            redacted_text[slice_start..].chars().take(160).collect::<String>()
        } else {
            redacted_text.chars().take(160).collect::<String>()
        }
    };
    raw.replace(['\r', '\n'], " ").trim().to_string()
}

/// What the library does with a file: its path below the workspace, its size,
/// and the file when it could be opened for reading.
type Visit<'a> = dyn FnMut(&Path, u64, Option<fs::File>) + 'a;

/// One walk of the workspace: links are passed over, a file whose content is
/// not wanted is not opened, and one that cannot be opened keeps its name and
/// size.
struct Walk<'a, 'b> {
    reads: &'a dyn Fn(&Path) -> bool,
    visit: &'a mut Visit<'b>,
    entries_seen: usize,
    stats: WalkStats,
}

impl project_files::Search for Walk<'_, '_> {
    fn listed(&mut self, name: &OsStr) -> ControlFlow<(), bool> {
        if self.entries_seen >= MAX_ENTRIES_VISITED {
            self.stats.truncated = true;
            return ControlFlow::Break(());
        }
        self.entries_seen += 1;
        ControlFlow::Continue(!should_skip_name(&name.to_string_lossy()))
    }

    fn folder(&mut self, rel: &Path) -> bool {
        rel.components().count() <= MAX_DEPTH
    }

    fn file(&mut self, rel: &Path, file: fs::File) -> ControlFlow<()> {
        if let Ok(meta) = file.metadata() {
            (self.visit)(rel, meta.len(), Some(file));
        }
        ControlFlow::Continue(())
    }

    fn reads(&self, rel: &Path) -> bool {
        (self.reads)(rel)
    }

    /// One more than may still be counted, so that going over is seen.
    fn room(&self) -> usize {
        MAX_ENTRIES_VISITED.saturating_sub(self.entries_seen) + 1
    }

    fn unopened(&mut self, rel: &Path, size: u64) -> ControlFlow<()> {
        (self.visit)(rel, size, None);
        ControlFlow::Continue(())
    }

    fn unlisted(&mut self, rel: &Path) {
        if rel.components().count() <= MAX_DEPTH {
            self.stats.unreadable_dirs += 1;
        }
    }
}

/// Walk the workspace; `reads` says of which files the content is wanted.
fn walk_workspace(root: &Path, reads: &dyn Fn(&Path) -> bool, visit: &mut Visit<'_>) -> Result<WalkStats, String> {
    let root_meta = fs::symlink_metadata(root)
        .map_err(|e| format!("Workspace folder could not be accessed: {e}"))?;
    if root_meta.file_type().is_symlink() {
        return Err("Refusing to traverse a symlinked workspace folder.".into());
    }
    if !root_meta.is_dir() {
        return Err("Workspace path is not a directory.".into());
    }
    let unread = |e: std::io::Error| format!("Could not read workspace folder: {e}");
    let top = project_files::open_folder(root, ".").map_err(|e| match e {
        NotOpened::Refused(why) => why,
        NotOpened::Failed(e) => unread(e),
    })?;

    let mut walk = Walk {
        reads,
        visit,
        entries_seen: 0,
        stats: WalkStats {
            truncated: false,
            unreadable_dirs: 0,
        },
    };
    project_files::walk_folder(top, project_files::Order::FoldersLast, &mut walk).map_err(unread)?;
    Ok(walk.stats)
}

pub fn search_files(
    workspace_root: &Path,
    query: &str,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool), String> {
    let q = query.trim().to_ascii_lowercase();
    let mut items = Vec::new();
    let mut truncated = false;
    let mut total_bytes_read = 0u64;

    // Empty query never reads file contents.
    let reads = |path: &Path| !q.is_empty() && is_text_like(path);
    let stats = walk_workspace(workspace_root, &reads, &mut |path, size, file| {
        if items.len() >= limit {
            truncated = true;
            return;
        }
        let rel = path.to_string_lossy().replace('\\', "/");
        let redacted_rel = redact_delimited_secrets(&rel);
        let rel_match = q.is_empty() || redacted_rel.to_ascii_lowercase().contains(&q);
        let mut snippet = String::new();
        let mut content_match = false;

        if reads(path) {
            if size > MAX_FILE_READ_BYTES {
                truncated = true;
            } else if total_bytes_read.saturating_add(size) > MAX_TOTAL_READ_BYTES {
                truncated = true;
            } else if let Some(file) = file {
                #[cfg(test)]
                project_files::at(project_files::Step::Checked, path);
                // The read stops at the limit too: the file may grow meanwhile.
                let mut raw_text = String::new();
                if file.take(MAX_FILE_READ_BYTES + 1).read_to_string(&mut raw_text).is_ok() {
                    if raw_text.len() as u64 > MAX_FILE_READ_BYTES {
                        truncated = true;
                    } else {
                        total_bytes_read = total_bytes_read.saturating_add(raw_text.len() as u64);
                        // Redact FULL text BEFORE matching or slicing.
                        let redacted_text = redact_delimited_secrets(&raw_text);
                        if redacted_text.to_ascii_lowercase().contains(&q) {
                            content_match = true;
                        }
                        if rel_match || content_match {
                            snippet = make_snippet_from_redacted(&redacted_text, &q);
                        }
                    }
                }
            }
        }
        if rel_match || content_match {
            let title = path
                .file_name()
                .map(|n| redact_delimited_secrets(&n.to_string_lossy()))
                .unwrap_or_else(|| redacted_rel.clone());
            items.push(SearchResultItem {
                id: format!("file:{rel}"),
                kind: "files".into(),
                title,
                subtitle: redacted_rel,
                snippet,
                bytes: Some(size),
                updated_at: None,
            });
        }
    })?;
    Ok((items, truncated || stats.truncated || stats.unreadable_dirs > 0))
}

#[allow(dead_code)]
pub fn search_images(
    db: &Database,
    query: &str,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool), String> {
    let q = query.trim().to_ascii_lowercase();
    let images = crate::images::list_images(db).map_err(|e| format!("Could not read images: {e}"))?;
    let mut items = Vec::new();
    let mut truncated = false;
    for img in images {
        let redacted_prompt = redact_delimited_secrets(&img.prompt);
        let matched = q.is_empty()
            || redacted_prompt.to_ascii_lowercase().contains(&q)
            || img.style.to_ascii_lowercase().contains(&q);
        if matched {
            if items.len() >= limit {
                truncated = true;
                break;
            }
            items.push(SearchResultItem {
                id: format!("image:{}", img.id),
                kind: "images".into(),
                title: redacted_prompt.clone(),
                subtitle: format!("Pattern, made on this computer · {} · {}", img.aspect, img.style),
                snippet: make_snippet_from_redacted(&redacted_prompt, &q),
                bytes: Some(img.bytes),
                updated_at: Some(img.updated_at),
            });
        }
    }
    Ok((items, truncated))
}

fn read_recent_event_texts_raw(db: &Database, session_id: &str) -> Result<(Vec<String>, bool), String> {
    let fetch_limit = (MAX_EVENTS_PER_SESSION + 1) as i64;
    let mut payloads = db
        .with_conn(|c| {
            let mut stmt = c.prepare(
                "SELECT payload_json FROM events
                 WHERE session_id = ?1
                 ORDER BY seq DESC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![session_id, fetch_limit], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .map_err(|e| format!("Could not read chat events: {e}"))?;
    let hit_limit = payloads.len() > MAX_EVENTS_PER_SESSION;
    if hit_limit {
        payloads.truncate(MAX_EVENTS_PER_SESSION);
    }
    let texts = payloads
        .into_iter()
        .map(|raw| {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| {
                    v.get("text")
                        .or_else(|| v.get("content"))
                        .and_then(|s| s.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or(raw)
        })
        .collect();
    Ok((texts, hit_limit))
}

fn read_recent_event_texts(db: &Database, session_id: &str) -> Result<(Vec<String>, bool), String> {
    let (texts, hit_limit) = read_recent_event_texts_raw(db, session_id)?;
    let redacted = texts
        .into_iter()
        .map(|text| redact_delimited_secrets(&text))
        .collect();
    Ok((redacted, hit_limit))
}

pub fn search_files_query(
    workspace_root: &Path,
    parsed: &query::LibraryQuery,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool), String> {
    let mut items = Vec::new();
    let mut truncated = false;
    let mut total_bytes_read = 0u64;
    let has_terms = !parsed.terms.is_empty();
    let meta_only = query::LibraryQuery {
        kind: parsed.kind,
        extensions: parsed.extensions.clone(),
        min_bytes: parsed.min_bytes,
        max_bytes: parsed.max_bytes,
        terms: Vec::new(),
    };
    let first_term = parsed.terms.first().map(|s| s.as_str()).unwrap_or("");

    let reads = |path: &Path| {
        if !has_terms || !is_text_like(path) {
            return false;
        }
        let rel = path.to_string_lossy().replace('\\', "/");
        if !query::is_safe_rel_path(&rel) {
            return false;
        }
        if !parsed.extensions.is_empty() {
            let redacted_rel = redact_delimited_secrets(&rel);
            let ext_ok = Path::new(&redacted_rel)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| parsed.extensions.contains(&e.to_ascii_lowercase()))
                .unwrap_or(false);
            if !ext_ok {
                return false;
            }
        }
        true
    };

    let stats = walk_workspace(workspace_root, &reads, &mut |path, size, file| {
        let rel = path.to_string_lossy().replace('\\', "/");
        if !query::is_safe_rel_path(&rel) {
            return;
        }
        let redacted_rel = redact_delimited_secrets(&rel);
        let title = path
            .file_name()
            .map(|n| redact_delimited_secrets(&n.to_string_lossy()))
            .unwrap_or_else(|| redacted_rel.clone());

        // Evaluate metadata-only filters BEFORE reading file content or checking limit.
        let meta_item = query::SearchableItem {
            kind: "files".into(),
            rel_path: Some(rel.clone()),
            title: title.clone(),
            subtitle: redacted_rel.clone(),
            snippet: String::new(),
            bytes: Some(size),
        };
        if !query::matches_item(&meta_only, &meta_item) {
            return;
        }

        if !has_terms {
            if items.len() >= limit {
                truncated = true;
                return;
            }
            items.push(SearchResultItem {
                id: format!("file:{redacted_rel}"),
                kind: "files".into(),
                title,
                subtitle: redacted_rel,
                snippet: String::new(),
                bytes: Some(size),
                updated_at: None,
            });
            return;
        }

        let mut content_text = String::new();
        let mut redacted_text = String::new();
        if is_text_like(path) {
            if size > MAX_FILE_READ_BYTES {
                truncated = true;
            } else if total_bytes_read.saturating_add(size) > MAX_TOTAL_READ_BYTES {
                truncated = true;
            } else if let Some(file) = file {
                #[cfg(test)]
                project_files::at(project_files::Step::Checked, path);
                let mut raw_text = String::new();
                if file.take(MAX_FILE_READ_BYTES + 1).read_to_string(&mut raw_text).is_ok() {
                    if raw_text.len() as u64 > MAX_FILE_READ_BYTES {
                        truncated = true;
                    } else {
                        total_bytes_read = total_bytes_read.saturating_add(raw_text.len() as u64);
                        redacted_text = redact_delimited_secrets(&raw_text);
                        content_text = raw_text;
                    }
                }
            }
        }

        let searchable = query::SearchableItem {
            kind: "files".into(),
            rel_path: Some(rel),
            title: title.clone(),
            subtitle: redacted_rel.clone(),
            snippet: content_text,
            bytes: Some(size),
        };
        if !query::matches_item(parsed, &searchable) {
            return;
        }
        if items.len() >= limit {
            truncated = true;
            return;
        }

        let preview = if redacted_text.is_empty() {
            String::new()
        } else {
            let preview_needle = parsed
                .terms
                .iter()
                .find(|t| redacted_text.to_ascii_lowercase().contains(&t.to_ascii_lowercase()))
                .map(|s| s.as_str())
                .unwrap_or(first_term);
            query::sanitize_snippet(&make_snippet_from_redacted(&redacted_text, preview_needle))
        };

        items.push(SearchResultItem {
            id: format!("file:{redacted_rel}"),
            kind: "files".into(),
            title,
            subtitle: redacted_rel,
            snippet: preview,
            bytes: Some(size),
            updated_at: None,
        });
    })?;
    Ok((items, truncated || stats.truncated || stats.unreadable_dirs > 0))
}

pub fn search_images_query(
    db: &Database,
    parsed: &query::LibraryQuery,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool), String> {
    let images = crate::images::list_images(db).map_err(|e| format!("Could not read images: {e}"))?;
    let mut items = Vec::new();
    let mut truncated = false;
    let first_term = parsed.terms.first().map(|s| s.as_str()).unwrap_or("");
    for img in images {
        let redacted_prompt = redact_delimited_secrets(&img.prompt);
        let subtitle = format!("Pattern, made on this computer · {} · {}", img.aspect, img.style);
        let searchable = query::SearchableItem {
            kind: "images".into(),
            rel_path: None,
            title: img.prompt.clone(),
            subtitle: subtitle.clone(),
            snippet: img.prompt.clone(),
            bytes: Some(img.bytes),
        };
        if !query::matches_item(parsed, &searchable) {
            continue;
        }
        if items.len() >= limit {
            truncated = true;
            break;
        }
        let preview_needle = parsed
            .terms
            .iter()
            .find(|t| redacted_prompt.to_ascii_lowercase().contains(&t.to_ascii_lowercase()))
            .map(|s| s.as_str())
            .unwrap_or(first_term);
        items.push(SearchResultItem {
            id: format!("image:{}", img.id),
            kind: "images".into(),
            title: redacted_prompt.clone(),
            subtitle,
            snippet: query::sanitize_snippet(&make_snippet_from_redacted(&redacted_prompt, preview_needle)),
            bytes: Some(img.bytes),
            updated_at: Some(img.updated_at),
        });
    }
    Ok((items, truncated))
}

pub fn search_chats_query(
    db: &Database,
    parsed: &query::LibraryQuery,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool, Vec<String>), String> {
    let sessions = db
        .list_sessions()
        .map_err(|e| format!("Could not read chats: {e}"))?;
    let mut truncated = sessions.len() > MAX_SESSIONS_SCANNED;
    let mut items = Vec::new();
    let mut errors = Vec::new();

    for s in sessions.into_iter().take(MAX_SESSIONS_SCANNED) {
        let redacted_title = redact_delimited_secrets(&s.title);
        let subtitle = format!("{} · {}", s.provider, s.model_id);
        let mut raw_events = Vec::new();
        match read_recent_event_texts_raw(db, &s.id) {
            Ok((texts, hit_limit)) => {
                if hit_limit {
                    truncated = true;
                }
                raw_events = texts;
            }
            Err(e) => {
                // One unreadable chat must not fail the entire chat search.
                errors.push(format!("Chat \"{}\" could not be searched: {e}", redacted_title));
            }
        }

        let combined_events = raw_events.join("\n");
        let searchable = query::SearchableItem {
            kind: "chats".into(),
            rel_path: None,
            title: s.title.clone(),
            subtitle: subtitle.clone(),
            snippet: combined_events,
            bytes: None,
        };
        if !query::matches_item(parsed, &searchable) {
            continue;
        }
        if items.len() >= limit {
            truncated = true;
            break;
        }

        let mut snippet = String::new();
        if !parsed.terms.is_empty() {
            for raw_text in &raw_events {
                let redacted_text = redact_delimited_secrets(raw_text);
                let lower = redacted_text.to_ascii_lowercase();
                if let Some(term) = parsed
                    .terms
                    .iter()
                    .find(|t| lower.contains(&t.to_ascii_lowercase()))
                {
                    snippet = query::sanitize_snippet(&make_snippet_from_redacted(&redacted_text, term));
                    break;
                }
            }
        }
        if snippet.is_empty() {
            if let Some(newest) = raw_events.first() {
                let redacted_newest = redact_delimited_secrets(newest);
                snippet = query::sanitize_snippet(&make_snippet_from_redacted(&redacted_newest, ""));
            }
        }

        items.push(SearchResultItem {
            id: format!("chat:{}", s.id),
            kind: "chats".into(),
            title: redacted_title,
            subtitle,
            snippet,
            bytes: None,
            updated_at: Some(s.created_at),
        });
    }
    Ok((items, truncated, errors))
}

pub fn search_chats(
    db: &Database,
    query: &str,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool, Vec<String>), String> {
    let q = query.trim().to_ascii_lowercase();
    let sessions = db
        .list_sessions()
        .map_err(|e| format!("Could not read chats: {e}"))?;
    let mut truncated = sessions.len() > MAX_SESSIONS_SCANNED;
    let mut items = Vec::new();
    let mut errors = Vec::new();

    for s in sessions.into_iter().take(MAX_SESSIONS_SCANNED) {
        let redacted_title = redact_delimited_secrets(&s.title);
        let title_match = q.is_empty() || redacted_title.to_ascii_lowercase().contains(&q);
        let mut snippet = String::new();
        let mut event_match = false;

        match read_recent_event_texts(db, &s.id) {
            Ok((event_texts, hit_limit)) => {
                if hit_limit {
                    truncated = true;
                }
                for redacted_text in event_texts {
                    if !q.is_empty() && redacted_text.to_ascii_lowercase().contains(&q) {
                        event_match = true;
                        snippet = make_snippet_from_redacted(&redacted_text, &q);
                        break;
                    }
                    if snippet.is_empty() {
                        snippet = make_snippet_from_redacted(&redacted_text, "");
                    }
                }
            }
            Err(e) => {
                // One unreadable chat must not fail the entire chat search.
                errors.push(format!("Chat \"{}\" could not be searched: {e}", redacted_title));
            }
        }

        if title_match || event_match {
            if items.len() >= limit {
                truncated = true;
                break;
            }
            items.push(SearchResultItem {
                id: format!("chat:{}", s.id),
                kind: "chats".into(),
                title: redacted_title,
                subtitle: format!("{} · {}", s.provider, s.model_id),
                snippet,
                bytes: None,
                updated_at: Some(s.created_at),
            });
        }
    }
    Ok((items, truncated, errors))
}

pub fn measure_workspace(workspace_root: &Path) -> StorageBucket {
    let mut total_bytes = 0u64;
    let mut count = 0usize;
    match walk_workspace(workspace_root, &|_| false, &mut |_path, size, _file| {
        total_bytes = total_bytes.saturating_add(size);
        count += 1;
    }) {
        Ok(stats) if stats.truncated || stats.unreadable_dirs > 0 => {
            let reason = if stats.truncated {
                format!(
                    "Workspace scan reached limit ({MAX_ENTRIES_VISITED} entries); total is incomplete."
                )
            } else {
                format!(
                    "Could not read {} subfolder(s); workspace total is incomplete.",
                    stats.unreadable_dirs
                )
            };
            StorageBucket {
                readable: false,
                bytes: Some(total_bytes),
                count: Some(count),
                error: Some(reason),
            }
        }
        Ok(_) => StorageBucket {
            readable: true,
            bytes: Some(total_bytes),
            count: Some(count),
            error: None,
        },
        Err(error) => StorageBucket {
            readable: false,
            bytes: None,
            count: None,
            error: Some(error),
        },
    }
}

pub fn measure_images(db: &Database) -> StorageBucket {
    match crate::images::list_images(db) {
        Ok(images) => {
            let bytes = images
                .iter()
                .fold(0u64, |acc, img| acc.saturating_add(img.bytes));
            StorageBucket {
                readable: true,
                bytes: Some(bytes),
                count: Some(images.len()),
                error: None,
            }
        }
        Err(e) => StorageBucket {
            readable: false,
            bytes: None,
            count: None,
            error: Some(format!("Could not read images: {e}")),
        },
    }
}

pub fn measure_database(db_path: &Path) -> StorageBucket {
    match fs::metadata(db_path) {
        Ok(meta) => StorageBucket {
            readable: true,
            bytes: Some(meta.len()),
            count: Some(1),
            error: None,
        },
        Err(e) => StorageBucket {
            readable: false,
            bytes: None,
            count: None,
            error: Some(format!("Could not read database size: {e}")),
        },
    }
}

pub fn measure_chats(db: &Database) -> StorageBucket {
    match db.list_sessions() {
        Ok(sessions) => StorageBucket {
            readable: true,
            bytes: None,
            count: Some(sessions.len()),
            error: None,
        },
        Err(e) => StorageBucket {
            readable: false,
            bytes: None,
            count: None,
            error: Some(format!("Could not read chats: {e}")),
        },
    }
}

fn storage_total_bytes(
    workspace: &StorageBucket,
    images: &StorageBucket,
    database: &StorageBucket,
) -> Option<u64> {
    if !(workspace.readable && images.readable && database.readable) {
        return None;
    }
    Some(
        workspace
            .bytes?
            .saturating_add(images.bytes?)
            .saturating_add(database.bytes?),
    )
}

async fn search_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Response {
    let q = query.q.unwrap_or_default();
    let param_kind = match query
        .kind
        .as_deref()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "all" => query::LibraryKindFilter::All,
        "files" => query::LibraryKindFilter::Files,
        "images" => query::LibraryKindFilter::Images,
        "chats" => query::LibraryKindFilter::Chats,
        _ => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Unknown kind filter." })),
            )
                .into_response();
        }
    };

    let mut parsed = if q.is_empty() {
        query::LibraryQuery {
            kind: query::LibraryKindFilter::All,
            extensions: Vec::new(),
            min_bytes: None,
            max_bytes: None,
            terms: Vec::new(),
        }
    } else {
        match query::parse_library_query(&q) {
            Ok(p) => p,
            Err(e) => {
                return (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
        }
    };

    let effective_kind = match (param_kind, parsed.kind) {
        (query::LibraryKindFilter::All, k) => k,
        (k, query::LibraryKindFilter::All) => k,
        (a, b) if a == b => a,
        _ => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Conflicting kind filter." })),
            )
                .into_response();
        }
    };
    parsed.kind = effective_kind;

    let kind = match effective_kind {
        query::LibraryKindFilter::All => "all",
        query::LibraryKindFilter::Files => "files",
        query::LibraryKindFilter::Images => "images",
        query::LibraryKindFilter::Chats => "chats",
    };
    let per_kind_limit = if effective_kind == query::LibraryKindFilter::All {
        PER_KIND_LIMIT
    } else {
        MAX_RESULTS
    };
    let ws = state.config.data_dir.join("workspace");
    let db = state.db.clone();
    let kind_owned = kind.to_string();

    let outcome = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        let mut errors = Vec::new();
        let mut truncated = false;

        if kind_owned == "all" || kind_owned == "files" {
            match search_files_query(&ws, &parsed, per_kind_limit) {
                Ok((items, trunc)) => {
                    truncated |= trunc;
                    results.extend(items);
                }
                Err(e) => errors.push(e),
            }
        }
        if kind_owned == "all" || kind_owned == "images" {
            match search_images_query(&db, &parsed, per_kind_limit) {
                Ok((items, trunc)) => {
                    truncated |= trunc;
                    results.extend(items);
                }
                Err(e) => errors.push(e),
            }
        }
        if kind_owned == "all" || kind_owned == "chats" {
            match search_chats_query(&db, &parsed, per_kind_limit) {
                Ok((items, trunc, chat_errors)) => {
                    truncated |= trunc;
                    results.extend(items);
                    errors.extend(chat_errors);
                }
                Err(e) => errors.push(e),
            }
        }

        (results, truncated, errors)
    })
    .await;

    match outcome {
        Ok((results, truncated, errors)) => Json(json!({
            "query": q,
            "kind": kind,
            "results": results,
            "truncated": truncated,
            "errors": errors,
        }))
        .into_response(),
        Err(e) => Json(json!({
            "query": q,
            "kind": kind,
            "results": [],
            "truncated": false,
            "errors": [format!("Search failed: {e}")],
        }))
        .into_response(),
    }
}

async fn storage_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let ws = state.config.data_dir.join("workspace");
    let workspace = tokio::task::spawn_blocking(move || measure_workspace(&ws))
        .await
        .unwrap_or_else(|e| StorageBucket {
            readable: false,
            bytes: None,
            count: None,
            error: Some(format!("Workspace scan failed: {e}")),
        });
    let images = measure_images(&state.db);
    let database = measure_database(&state.config.db_path);
    let chats = measure_chats(&state.db);
    let total_bytes = storage_total_bytes(&workspace, &images, &database);

    Json(json!({
        "total_bytes": total_bytes,
        "workspace": workspace,
        "images": images,
        "database": database,
        "chats": chats,
    }))
    .into_response()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::api::{build_router, AppState};
    use crate::config::GatewayConfig;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::{Arc, RwLock};
    use tower::ServiceExt;

    pub(crate) const TEST_OWNER_TOKEN: &str = "owner-test-token-0123456789abcdef0123";

    pub(crate) fn test_state(dir: &Path) -> AppState {
        let mut cfg = GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = TEST_OWNER_TOKEN.into();
        let db = Database::open(&cfg.db_path).unwrap();
        AppState {
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            inbox: crate::inbox::InboxState::open(&cfg.db_path, TEST_OWNER_TOKEN).unwrap(),
            db,
            config: cfg,
            vault: crate::providers::SecretVault::default(),
            warm_pool: crate::runtime::WarmPool::new(1),
            discovery: Arc::new(RwLock::new(None)),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: crate::fleet::FleetState::default(),
            agents: crate::agents::AgentState::default(),
            messaging: crate::messaging::MessagingState::default(),
            blackboard: crate::blackboard::BlackboardState::default(),
            offline: crate::offline::OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        }
    }

    async fn call_status(app: &Router, uri: &str, token: &str) -> StatusCode {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    #[test]
    fn should_skip_name_uses_shared_sensitive_list_and_skip_dirs() {
        assert!(should_skip_name(".git"));
        assert!(should_skip_name(".GIT"));
        assert!(should_skip_name("target"));
        assert!(should_skip_name("node_modules"));
        assert!(should_skip_name(".harness-worktrees"));
        assert!(should_skip_name(".env"));
        assert!(should_skip_name(".ENV.local"));
        assert!(should_skip_name(".envrc"));
        assert!(should_skip_name("credentials.json"));
        assert!(should_skip_name("secrets.yaml"));
        assert!(should_skip_name("id_rsa"));
        assert!(should_skip_name("id_ed25519"));
        assert!(should_skip_name("server.PEM"));
        assert!(should_skip_name("private.key"));
        assert!(should_skip_name("vault.kdbx"));
        assert!(!should_skip_name("notes.md"));
        assert!(!should_skip_name("env_helper.rs"));
    }

    #[test]
    fn file_search_redacts_before_matching_and_skips_sensitive() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("notes")).unwrap();
        fs::create_dir_all(ws.join("node_modules/pkg")).unwrap();
        fs::write(ws.join(".env"), "API_KEY=sk-ant-api03-abcdefghijklmnop12345").unwrap();
        fs::write(ws.join("credentials.json"), "needle secret").unwrap();
        fs::write(ws.join("node_modules/pkg/index.js"), "needle here").unwrap();
        fs::write(
            ws.join("notes/plan.md"),
            "needle found with API_KEY=sk-proj-abcdefghijklmnop12345 and {\"k\":\"sk-ant-api03-abcdefghijklmnop12345\"}",
        )
        .unwrap();

        let (secret_hits, _) = search_files(&ws, "sk-proj-abcdef", 20).unwrap();
        assert!(secret_hits.is_empty());

        let (items, _) = search_files(&ws, "needle", 20).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].subtitle, "notes/plan.md");
        assert!(!items[0].snippet.contains("sk-proj-"));
        assert!(!items[0].snippet.contains("sk-ant-"));
        assert!(items[0].snippet.contains("[REDACTED_SECRET]"));
    }

    #[test]
    fn empty_query_skips_file_reads_and_large_file_sets_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("big.txt"), "x".repeat((MAX_FILE_READ_BYTES + 64) as usize)).unwrap();

        let (empty_items, empty_trunc) = search_files(&ws, "", 20).unwrap();
        assert_eq!(empty_items.len(), 1);
        assert!(empty_items[0].snippet.is_empty());
        assert!(!empty_trunc);

        let (_items, big_trunc) = search_files(&ws, "needle", 20).unwrap();
        assert!(big_trunc);
    }

    #[test]
    fn workspace_symlink_or_junction_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&ws).unwrap();
        fs::write(outside.join("leak.txt"), "secret needle").unwrap();
        fs::write(ws.join("ok.txt"), "safe needle").unwrap();

        #[cfg(windows)]
        let linked = {
            let link = ws.join("escape_link");
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, ws.join("escape_link")).is_ok();

        if linked {
            let (items, _) = search_files(&ws, "needle", 20).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].subtitle, "ok.txt");
        }
    }

    /// Makes a file or a folder one that cannot be opened for reading, while
    /// the result is held. `None` where that cannot be done: the unix way does
    /// not hold for root.
    fn unopenable(path: &Path) -> Option<Box<dyn std::any::Any>> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            // Another program that shares it with nobody.
            let held = fs::OpenOptions::new().read(true).share_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).unwrap();
            Some(Box::new(held))
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            struct Restore(std::path::PathBuf, fs::Permissions);
            impl Drop for Restore {
                fn drop(&mut self) {
                    let _ = fs::set_permissions(&self.0, self.1.clone());
                }
            }
            let was = fs::metadata(path).unwrap().permissions();
            fs::set_permissions(path, fs::Permissions::from_mode(0)).unwrap();
            let held = Restore(path.to_path_buf(), was);
            if fs::File::open(path).is_ok() {
                assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "this runner opens what it may not read");
                println!("SKIPPED: everything can be read here");
                return None;
            }
            Some(Box::new(held))
        }
    }

    #[test]
    fn a_file_that_cannot_be_opened_keeps_its_name_and_size() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("locked.txt"), "needle inside").unwrap();
        fs::write(ws.join("open.txt"), "needle").unwrap();
        let Some(_held) = unopenable(&ws.join("locked.txt")) else { return };

        let (all, truncated) = search_files(&ws, "", 20).unwrap();
        let mut names: Vec<(&str, Option<u64>)> = all.iter().map(|i| (i.subtitle.as_str(), i.bytes)).collect();
        names.sort();
        assert_eq!(names, [("locked.txt", Some(13)), ("open.txt", Some(6))]);
        assert!(!truncated);
        let storage = measure_workspace(&ws);
        assert_eq!((storage.readable, storage.bytes, storage.count), (true, Some(19), Some(2)));
        // Found by name, not by what is in it.
        let (by_name, _) = search_files(&ws, "locked", 20).unwrap();
        assert_eq!(by_name.len(), 1);
        assert!(by_name[0].snippet.is_empty());
        let (by_text, _) = search_files(&ws, "needle", 20).unwrap();
        assert_eq!(by_text.iter().map(|i| i.subtitle.as_str()).collect::<Vec<_>>(), ["open.txt"]);
    }

    #[test]
    fn a_folder_that_cannot_be_opened_makes_the_total_incomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("locked")).unwrap();
        fs::write(ws.join("a.txt"), "a").unwrap();
        {
            let Some(_held) = unopenable(&ws.join("locked")) else { return };
            let storage = measure_workspace(&ws);
            assert_eq!(storage.error.as_deref(), Some("Could not read 1 subfolder(s); workspace total is incomplete."));
            assert_eq!((storage.bytes, storage.count), (Some(1), Some(1)));
            assert!(search_files(&ws, "", 20).unwrap().1);
        }
        // The workspace itself.
        let Some(_held) = unopenable(&ws) else { return };
        let error = measure_workspace(&ws).error.unwrap_or_default();
        assert!(error.starts_with("Could not read workspace folder: "), "{error}");
        assert!(search_files(&ws, "", 20).is_err());
    }

    #[test]
    fn names_and_sizes_are_taken_without_opening_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("sub")).unwrap();
        fs::write(ws.join("a.txt"), "needle").unwrap();
        fs::write(ws.join("sub").join("b.bin"), "needle").unwrap();
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let saw = opened.clone();
        let _hook = project_files::at_step(move |step, path| {
            if matches!(step, project_files::Step::Opened | project_files::Step::Checked) {
                saw.borrow_mut().push(path.file_name().unwrap().to_string_lossy().into_owned());
            }
        });
        assert_eq!(search_files(&ws, "", 20).unwrap().0.len(), 2);
        assert_eq!(measure_workspace(&ws).bytes, Some(12));
        assert!(opened.borrow().is_empty(), "{:?}", opened.borrow());
        // A search of the content opens the files it reads, and only those.
        assert_eq!(search_files(&ws, "needle", 20).unwrap().0.len(), 1);
        assert_eq!(*opened.borrow(), ["a.txt", "a.txt"]);
    }

    /// A link to a file or folder outside, named `name`, is not listed.
    #[test]
    fn a_link_is_not_listed_or_counted() {
        let tmp = tempfile::tempdir().unwrap();
        let (ws, outside) = (tmp.path().join("workspace"), tmp.path().join("outside"));
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("a.txt"), "needle outside").unwrap();
        file_link(&ws.join("link.txt"), &outside);
        for query in ["", "link", "needle"] {
            let (items, _) = search_files(&ws, query, 20).unwrap();
            assert!(items.is_empty(), "{query:?}: {items:?}");
        }
        let storage = measure_workspace(&ws);
        assert_eq!((storage.bytes, storage.count), (Some(0), Some(0)));
    }

    /// A link at `link` to the file `a.txt` of `folder`; where no file link can
    /// be made, a junction to `folder`.
    fn file_link(link: &Path, folder: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(folder.join("a.txt"), link).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(folder.join("a.txt"), link) {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "no file link can be made on this runner: {e}");
            println!("no file link here, a junction instead");
            dir_link(link, folder);
        }
    }

    /// A name becomes a link between its listing and its opening, on unix also
    /// between the look at it and its opening, or once a file is open: nothing
    /// from outside is read.
    #[test]
    fn a_name_that_became_a_link_is_not_read_through() {
        use project_files::Step;
        let mut steps = vec![Step::Listed, Step::Checked];
        if cfg!(unix) {
            steps.push(Step::Looked);
        }
        for (step, folder) in steps.into_iter().flat_map(|step| [(step, false), (step, true)]) {
            // Windows renames no folder while a file in it is open.
            if cfg!(windows) && step == Step::Checked && folder {
                continue;
            }
            let tmp = tempfile::tempdir().unwrap();
            let (ws, outside) = (tmp.path().join("workspace"), tmp.path().join("outside"));
            fs::create_dir_all(ws.join("sub")).unwrap();
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("a.txt"), "needle outside").unwrap();
            fs::write(ws.join("sub").join("a.txt"), "needle inside").unwrap();
            let (sub, aside, out) = (ws.join("sub"), ws.join("target"), outside.clone());
            // Once the file is open its folder is past: the change is made to
            // the name the step is about.
            let name = if folder && step != Step::Checked { "sub" } else { "a.txt" };
            let ran = std::rc::Rc::new(std::cell::Cell::new(false));
            let done = ran.clone();
            let _hook = project_files::at_step(move |at, path| {
                if done.get() || at != step || !path.ends_with(name) {
                    return;
                }
                done.set(true);
                if folder {
                    fs::rename(&sub, &aside).unwrap();
                    dir_link(&sub, &out);
                } else {
                    let file = sub.join("a.txt");
                    fs::remove_file(&file).unwrap();
                    file_link(&file, &out);
                }
            });
            let (items, _) = search_files(&ws, "needle", 20).unwrap();
            assert!(ran.get(), "{step:?} {folder}");
            let found: Vec<&str> = items.iter().map(|i| i.snippet.as_str()).collect();
            // What was open already is read; nothing else is found.
            let wanted: &[&str] = if step == Step::Checked { &["needle inside"] } else { &[] };
            assert_eq!(found, wanted, "{step:?} folder {folder}");
        }
    }

    fn dir_link(link: &Path, target: &Path) {
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// Another file takes the name once the file is open: what is read is what
    /// was opened.
    #[test]
    fn a_file_is_read_as_it_was_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("a.txt"), "needle first").unwrap();
        let file = ws.join("a.txt");
        let _hook = project_files::at_step(move |step, _| {
            if step == project_files::Step::Checked {
                fs::remove_file(&file).unwrap();
                fs::write(&file, "needle another").unwrap();
            }
        });
        let (items, _) = search_files(&ws, "needle", 20).unwrap();
        assert_eq!(items.iter().map(|i| i.snippet.as_str()).collect::<Vec<_>>(), ["needle first"]);
    }

    #[test]
    fn a_file_that_grows_past_the_limit_is_not_searched() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("grow.txt"), "needle").unwrap();
        let grow = ws.join("grow.txt");
        let _hook = project_files::at_step(move |step, path| {
            if step == project_files::Step::Checked && path.ends_with("grow.txt") {
                fs::write(&grow, "needle ".repeat(MAX_FILE_READ_BYTES as usize)).unwrap();
            }
        });
        let (items, truncated) = search_files(&ws, "needle", 20).unwrap();
        assert!(items.is_empty() && truncated, "{items:?} {truncated}");
    }

    #[test]
    fn the_walk_goes_8_folders_deep() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        let deep = |folders: usize| format!("{}f.txt", "d/".repeat(folders));
        fs::create_dir_all(ws.join("d/".repeat(MAX_DEPTH + 1))).unwrap();
        for folders in [MAX_DEPTH, MAX_DEPTH + 1] {
            fs::write(ws.join(deep(folders)), "needle").unwrap();
        }
        let (items, truncated) = search_files(&ws, "needle", 20).unwrap();
        assert_eq!(items.iter().map(|i| i.subtitle.clone()).collect::<Vec<_>>(), [deep(MAX_DEPTH)]);
        assert!(!truncated);
    }

    #[test]
    fn missing_or_file_workspace_reports_unreadable_not_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = measure_workspace(&tmp.path().join("does-not-exist"));
        assert!(!missing.readable);
        assert!(missing.bytes.is_none());
        assert!(missing.count.is_none());
        assert!(missing.error.is_some());

        let not_dir = tmp.path().join("plain.txt");
        fs::write(&not_dir, "hello").unwrap();
        let file_bucket = measure_workspace(&not_dir);
        assert!(!file_bucket.readable);
        assert!(file_bucket.error.is_some());
    }

    #[test]
    fn incomplete_storage_scan_reports_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        for i in 0..=MAX_ENTRIES_VISITED {
            fs::write(ws.join(format!("f{i}.txt")), "a").unwrap();
        }
        let bucket = measure_workspace(&ws);
        assert!(!bucket.readable);
        assert!(bucket.error.unwrap_or_default().contains("incomplete"));
    }

    #[test]
    fn a_folder_listed_part_way_makes_the_total_incomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("sub")).unwrap();
        for name in ["a.txt", "b.txt"] {
            fs::write(ws.join("sub").join(name), "a").unwrap();
        }
        let _fail = project_files::fail_listing("sub");
        let bucket = measure_workspace(&ws);
        assert_eq!(bucket.error.as_deref(), Some("Could not read 1 subfolder(s); workspace total is incomplete."));
        assert!(search_files(&ws, "", 20).unwrap().1);
    }

    /// As many entries as are counted, over two folders, are not too many.
    #[test]
    fn as_many_entries_as_are_counted_are_a_complete_total() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("sub")).unwrap();
        for i in 1..MAX_ENTRIES_VISITED {
            fs::write(ws.join("sub").join(format!("f{i}.txt")), "a").unwrap();
        }
        let bucket = measure_workspace(&ws);
        assert_eq!((bucket.readable, bucket.count), (true, Some((MAX_ENTRIES_VISITED - 1) as _)), "{:?}", bucket.error);
        fs::write(ws.join("sub").join("one-more.txt"), "a").unwrap();
        assert!(!measure_workspace(&ws).readable);
    }

    #[test]
    fn storage_total_bytes_is_none_when_any_bucket_unreadable() {
        let ok = StorageBucket {
            readable: true,
            bytes: Some(10),
            count: Some(1),
            error: None,
        };
        let bad = StorageBucket {
            readable: false,
            bytes: Some(5),
            count: Some(1),
            error: Some("incomplete".into()),
        };
        assert_eq!(storage_total_bytes(&ok, &ok, &ok), Some(30));
        assert_eq!(storage_total_bytes(&bad, &ok, &ok), None);
        assert_eq!(storage_total_bytes(&ok, &bad, &ok), None);
        assert_eq!(storage_total_bytes(&ok, &ok, &bad), None);
    }

    #[test]
    fn search_chats_redacts_and_marks_truncated_over_40_events() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("chat.db")).unwrap();
        let s = db
            .create_session(
                "Demo chat",
                "local_only",
                "test-model",
                "local",
                "Balanced",
                "Standard",
                "builtin",
            )
            .unwrap();
        for i in 0..42 {
            db.append_event(
                &s.id,
                "user",
                "user",
                "message",
                serde_json::json!({ "text": format!("msg {i} hello key=sk-proj-abcdefghijklmnop12345") }),
                false,
            )
            .unwrap();
        }

        let (secret_hits, _, _) = search_chats(&db, "sk-proj-abcdef", 10).unwrap();
        assert!(secret_hits.is_empty());

        let (hits, truncated, errors) = search_chats(&db, "hello", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(truncated);
        assert!(errors.is_empty());
        assert!(!hits[0].snippet.contains("sk-proj-"));
        assert!(hits[0].snippet.contains("[REDACTED_SECRET]"));
    }

    #[tokio::test]
    async fn all_kind_gives_each_kind_its_own_share_and_rejects_non_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        for i in 0..25 {
            fs::write(ws.join(format!("item_{i}.txt")), "alpha").unwrap();
        }
        let s = state
            .db
            .create_session(
                "Alpha chat",
                "local_only",
                "test-model",
                "local",
                "Balanced",
                "Standard",
                "builtin",
            )
            .unwrap();
        state
            .db
            .append_event(
                &s.id,
                "user",
                "user",
                "message",
                json!({ "text": "alpha" }),
                false,
            )
            .unwrap();
        crate::images::create_local_image(&state.db, "alpha pattern", None, None, None, 1).unwrap();

        let (_, agent_token) = crate::principal::issue_agent(
            &state.db,
            &crate::principal::IssueAgent {
                agent_id: "worker-1".into(),
                session_id: "sess-1".into(),
                caps: vec![],
                max_sandbox_mode: None,
                ttl_minutes: Some(10),
                max_calls: None,
                max_depth: None,
            },
        )
        .unwrap();
        let (_, phone_token) = crate::principal::issue_device(
            &state.db,
            &crate::principal::IssueDevice {
                name: "phone-1".into(),
                scopes: vec![crate::principal::DeviceScope::ReadApprovals],
                ttl_days: Some(1),
            },
        )
        .unwrap();
        let app = build_router(state);

        assert_eq!(
            call_status(&app, "/api/library/search?q=alpha&kind=all", &agent_token).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_status(&app, "/api/library/storage", &phone_token).await,
            StatusCode::FORBIDDEN
        );

        let req = Request::builder()
            .method("GET")
            .uri("/api/library/search?q=alpha&kind=all")
            .header("authorization", format!("Bearer {TEST_OWNER_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["truncated"], true);
        let items = body["results"].as_array().unwrap();
        let files_n = items.iter().filter(|i| i["kind"] == "files").count();
        let images_n = items.iter().filter(|i| i["kind"] == "images").count();
        let chats_n = items.iter().filter(|i| i["kind"] == "chats").count();
        assert_eq!(files_n, PER_KIND_LIMIT);
        assert_eq!(images_n, 1);
        assert_eq!(chats_n, 1);
    }

    async fn call_json(app: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("authorization", format!("Bearer {TEST_OWNER_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (status, body)
    }

    #[tokio::test]
    async fn search_handler_filters_by_ext_and_byte_bounds() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("small.md"), "short note").unwrap();
        fs::write(ws.join("large.md"), "m".repeat(1200)).unwrap();
        fs::write(ws.join("main.rs"), "fn main() {}".repeat(120)).unwrap();
        let app = build_router(state);

        let (status, body) = call_json(&app, "/api/library/search?q=ext%3Amd&kind=all").await;
        assert_eq!(status, StatusCode::OK);
        let mut names: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["subtitle"].as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["large.md", "small.md"]);

        let (status, body) =
            call_json(&app, "/api/library/search?q=ext%3Amd%20min_bytes%3A1024&kind=all").await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["subtitle"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["large.md"]);

        let (status, body) =
            call_json(&app, "/api/library/search?q=ext%3Amd%20max_bytes%3A100&kind=all").await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["subtitle"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["small.md"]);
    }

    #[tokio::test]
    async fn search_handler_supports_kind_token_and_multi_term() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("both.md"), "beta appears before alpha here").unwrap();
        fs::write(ws.join("only_alpha.md"), "alpha alone").unwrap();
        crate::images::create_local_image(&state.db, "alpha beta pattern", None, None, None, 1)
            .unwrap();
        let app = build_router(state);

        let (status, body) =
            call_json(&app, "/api/library/search?q=kind%3Afiles%20alpha%20beta&kind=all").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "files");
        let names: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["subtitle"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["both.md"]);

        let (status, body) =
            call_json(&app, "/api/library/search?q=kind%3Afiles%20alpha&kind=files").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "files");
        assert_eq!(body["results"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn search_handler_rejects_invalid_queries_with_400() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let app = build_router(state);

        for uri in [
            "/api/library/search?q=min_bytes%3A200%20max_bytes%3A100",
            "/api/library/search?q=kind%3Afiles&kind=images",
            "/api/library/search?q=hello%00world",
            "/api/library/search?q=hello%E2%80%8Bworld",
            "/api/library/search?q=kind%3Aaudio",
            "/api/library/search?q=hello&kind=audio",
        ] {
            let (status, body) = call_json(&app, uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(body["error"].is_string(), "{uri}: {body}");
        }
    }

    #[tokio::test]
    async fn search_handler_avoids_cap_starvation_on_filtered_query() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        for i in 0..25 {
            fs::write(ws.join(format!("aaa_{i:02}.txt")), "noise").unwrap();
        }
        fs::write(ws.join("zzz_target.md"), "important note").unwrap();
        let app = build_router(state);

        let (status, body) = call_json(&app, "/api/library/search?q=ext%3Amd&kind=all").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["truncated"], false);
        let names: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["subtitle"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["zzz_target.md"]);
    }

    #[tokio::test]
    async fn search_handler_matches_multi_term_far_apart_in_file_and_across_chat_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        let filler = "x ".repeat(150); // > 300 chars apart
        fs::write(ws.join("long.md"), format!("alpha {filler} beta")).unwrap();
        let s = state
            .db
            .create_session(
                "Cross message chat",
                "local_only",
                "test-model",
                "local",
                "Balanced",
                "Standard",
                "builtin",
            )
            .unwrap();
        state
            .db
            .append_event(
                &s.id,
                "user",
                "user",
                "message",
                json!({ "text": "first message has alpha" }),
                false,
            )
            .unwrap();
        state
            .db
            .append_event(
                &s.id,
                "assistant",
                "assistant",
                "message",
                json!({ "text": "second message has beta" }),
                false,
            )
            .unwrap();
        let app = build_router(state);

        let (status, body) = call_json(&app, "/api/library/search?q=alpha%20beta&kind=all").await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"file:long.md"), "{ids:?}");
        assert!(ids.contains(&format!("chat:{}", s.id).as_str()), "{ids:?}");
    }

    #[tokio::test]
    async fn search_handler_blocks_redacted_secret_oracle_and_hidden_split_secrets_and_redacts_file_id() {
        let tmp = tempfile::tempdir().unwrap();
        let state = test_state(tmp.path());
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        let secret_filename = "note sk-proj-abcdefghijklmnop12345.md";
        fs::write(ws.join(secret_filename), "plain file body").unwrap();
        fs::write(
            ws.join("hidden_secret.md"),
            "token sk-ant-\u{200B}api03-abcdefghijklmnop12345 end",
        )
        .unwrap();
        let app = build_router(state);

        // Neither "redacted_secret" nor the hidden-char-split secret fragment may match.
        let (status, body) =
            call_json(&app, "/api/library/search?q=redacted_secret&kind=files").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["results"].as_array().unwrap().is_empty(), "{body}");
        assert_eq!(body["truncated"], false);

        let (status, body) =
            call_json(&app, "/api/library/search?q=api03-abcdef&kind=files").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["results"].as_array().unwrap().is_empty(), "{body}");

        // Filename containing secret must be redacted in SearchResultItem.id as well as title/subtitle.
        let (status, body) = call_json(&app, "/api/library/search?q=plain&kind=files").await;
        assert_eq!(status, StatusCode::OK);
        let item = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["snippet"].as_str().unwrap_or("").contains("plain"))
            .expect("expected plain file result");
        let id = item["id"].as_str().unwrap();
        assert!(id.starts_with("file:"), "{id}");
        assert!(!id.contains("sk-proj-"), "id leaked secret: {id}");
        assert!(id.contains("[REDACTED_SECRET]"), "{id}");
    }
}
