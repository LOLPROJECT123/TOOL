//! Mobile Library universal search & honest storage summary (#138).
//!
//! - Searches local workspace files, saved mobile images, and chats.
//! - Workspace-confined traversal: skips `.git`, `target`, `node_modules`, `.env*`,
//!   and symlinks or canonical paths escaping the workspace root.
//! - Redacts snippets via `egress::redact_secrets_and_pii`.
//! - Honest storage reporting: unreadable sources report `readable: false` and an
//!   error message instead of fabricating `0`.

use crate::api::AppState;
use crate::db::Database;
use crate::egress::redact_secrets_and_pii;
use crate::principal::OwnerOnly;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".next", "dist"];
const MAX_FILES_VISITED: usize = 500;
const MAX_FILE_READ_BYTES: u64 = 256 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_RESULTS: usize = 60;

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

fn should_skip_name(name: &str) -> bool {
    if SKIP_DIRS.contains(&name) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower == ".env" || lower.starts_with(".env.")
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

fn make_snippet(text: &str, needle: &str) -> String {
    let raw = if needle.is_empty() {
        text.chars().take(160).collect::<String>()
    } else {
        let lower = text.to_ascii_lowercase();
        let needle_lower = needle.to_ascii_lowercase();
        if let Some(pos) = lower.find(&needle_lower) {
            let start = pos.saturating_sub(48);
            let slice_start = text
                .char_indices()
                .map(|(i, _)| i)
                .find(|&i| i >= start)
                .unwrap_or(0);
            text[slice_start..].chars().take(160).collect::<String>()
        } else {
            text.chars().take(160).collect::<String>()
        }
    };
    let single_line = raw.replace(['\r', '\n'], " ");
    redact_secrets_and_pii(single_line.trim()).0
}

fn walk_workspace(
    root: &Path,
    visit: &mut impl FnMut(&Path, &str, &fs::Metadata),
) -> Result<(bool, usize), String> {
    if !root.exists() {
        return Err("Workspace folder does not exist yet.".into());
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("Could not access workspace folder: {e}"))?;
    let mut stack: Vec<(PathBuf, usize)> = vec![(canon_root.clone(), 0)];
    let mut visited = 0usize;
    let mut truncated = false;

    while let Some((dir, depth)) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if visited >= MAX_FILES_VISITED {
                truncated = true;
                break;
            }
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if should_skip_name(&name) {
                continue;
            }
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            // Skip symlinks that escape the workspace (or all symlinks for safety).
            if meta.file_type().is_symlink() {
                continue;
            }
            let canon_path = match path.canonicalize() {
                Ok(p) => p,
                Err(_) => continue,
            };
            if !canon_path.starts_with(&canon_root) {
                continue;
            }
            if meta.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((canon_path, depth + 1));
                }
            } else if meta.is_file() {
                visited += 1;
                let rel = canon_path
                    .strip_prefix(&canon_root)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| name.to_string());
                visit(&canon_path, &rel, &meta);
            }
        }
    }
    Ok((truncated, visited))
}

pub fn search_files(workspace_root: &Path, query: &str, limit: usize) -> Result<(Vec<SearchResultItem>, bool), String> {
    let q = query.trim().to_ascii_lowercase();
    let mut items = Vec::new();
    let (truncated, _) = walk_workspace(workspace_root, &mut |path, rel, meta| {
        if items.len() >= limit {
            return;
        }
        let rel_match = q.is_empty() || rel.to_ascii_lowercase().contains(&q);
        let mut snippet = String::new();
        let mut content_match = false;
        if meta.len() <= MAX_FILE_READ_BYTES && is_text_like(path) {
            if let Ok(text) = fs::read_to_string(path) {
                if !q.is_empty() && text.to_ascii_lowercase().contains(&q) {
                    content_match = true;
                }
                if rel_match || content_match {
                    snippet = make_snippet(&text, &q);
                }
            }
        }
        if rel_match || content_match {
            items.push(SearchResultItem {
                id: format!("file:{rel}"),
                kind: "files".into(),
                title: path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| rel.to_string()),
                subtitle: rel.to_string(),
                snippet,
                bytes: Some(meta.len()),
                updated_at: None,
            });
        }
    })?;
    Ok((items, truncated))
}

pub fn search_images(db: &Database, query: &str, limit: usize) -> Result<Vec<SearchResultItem>, String> {
    let q = query.trim().to_ascii_lowercase();
    let images = crate::images::list_images(db).map_err(|e| format!("Could not read images: {e}"))?;
    let mut items = Vec::new();
    for img in images {
        if items.len() >= limit {
            break;
        }
        let matched = q.is_empty()
            || img.prompt.to_ascii_lowercase().contains(&q)
            || img.style.to_ascii_lowercase().contains(&q)
            || img.backend.to_ascii_lowercase().contains(&q);
        if matched {
            items.push(SearchResultItem {
                id: format!("image:{}", img.id),
                kind: "images".into(),
                title: redact_secrets_and_pii(&img.prompt).0,
                subtitle: format!("{} · {} · {}", img.aspect, img.style, img.cost_label),
                snippet: make_snippet(&img.prompt, &q),
                bytes: Some(img.bytes),
                updated_at: Some(img.updated_at),
            });
        }
    }
    Ok(items)
}

pub fn search_chats(db: &Database, query: &str, limit: usize) -> Result<Vec<SearchResultItem>, String> {
    let q = query.trim().to_ascii_lowercase();
    let sessions = db.list_sessions().map_err(|e| format!("Could not read chats: {e}"))?;
    let mut items = Vec::new();
    for s in sessions {
        if items.len() >= limit {
            break;
        }
        let title_match = q.is_empty() || s.title.to_ascii_lowercase().contains(&q);
        let mut snippet = String::new();
        let mut event_match = false;
        if let Ok(events) = db.list_events_since(&s.id, 0) {
            for ev in events.iter().take(40) {
                let text = ev
                    .payload
                    .get("text")
                    .or_else(|| ev.payload.get("content"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| ev.payload.to_string());
                if !q.is_empty() && text.to_ascii_lowercase().contains(&q) {
                    event_match = true;
                    snippet = make_snippet(&text, &q);
                    break;
                }
                if snippet.is_empty() {
                    snippet = make_snippet(&text, "");
                }
            }
        }
        if title_match || event_match {
            items.push(SearchResultItem {
                id: format!("chat:{}", s.id),
                kind: "chats".into(),
                title: redact_secrets_and_pii(&s.title).0,
                subtitle: format!("{} · {}", s.provider, s.model_id),
                snippet,
                bytes: None,
                updated_at: Some(s.created_at),
            });
        }
    }
    Ok(items)
}

pub fn measure_workspace(workspace_root: &Path) -> StorageBucket {
    let mut total_bytes = 0u64;
    let mut count = 0usize;
    match walk_workspace(workspace_root, &mut |_path, _rel, meta| {
        total_bytes = total_bytes.saturating_add(meta.len());
        count += 1;
    }) {
        Ok((_truncated, _visited)) => StorageBucket {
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
            let bytes = images.iter().fold(0u64, |acc, img| acc.saturating_add(img.bytes));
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

async fn search_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Response {
    let q = query.q.unwrap_or_default();
    let kind = match query.kind.as_deref().unwrap_or("all").trim().to_ascii_lowercase().as_str() {
        "files" => "files",
        "images" => "images",
        "chats" => "chats",
        _ => "all",
    };
    let ws = state.config.data_dir.join("workspace");
    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut truncated = false;

    if kind == "all" || kind == "files" {
        match search_files(&ws, &q, MAX_RESULTS) {
            Ok((items, trunc)) => {
                truncated |= trunc;
                results.extend(items);
            }
            Err(e) => errors.push(e),
        }
    }
    if kind == "all" || kind == "images" {
        match search_images(&state.db, &q, MAX_RESULTS) {
            Ok(items) => results.extend(items),
            Err(e) => errors.push(e),
        }
    }
    if kind == "all" || kind == "chats" {
        match search_chats(&state.db, &q, MAX_RESULTS) {
            Ok(items) => results.extend(items),
            Err(e) => errors.push(e),
        }
    }
    if results.len() > MAX_RESULTS {
        results.truncate(MAX_RESULTS);
        truncated = true;
    }

    Json(json!({
        "query": q,
        "kind": kind,
        "results": results,
        "truncated": truncated,
        "errors": errors,
    }))
    .into_response()
}

async fn storage_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let ws = state.config.data_dir.join("workspace");
    let workspace = measure_workspace(&ws);
    let images = measure_images(&state.db);
    let database = measure_database(&state.config.db_path);
    let chats = measure_chats(&state.db);

    let known_bytes = [workspace.bytes, images.bytes, database.bytes]
        .into_iter()
        .flatten()
        .fold(0u64, |a, b| a.saturating_add(b));
    let any_bytes_readable = workspace.readable || images.readable || database.readable;

    Json(json!({
        "total_bytes": any_bytes_readable.then_some(known_bytes),
        "workspace": workspace,
        "images": images,
        "database": database,
        "chats": chats,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_sensitive_and_build_directories() {
        assert!(should_skip_name(".git"));
        assert!(should_skip_name("target"));
        assert!(should_skip_name("node_modules"));
        assert!(should_skip_name(".env"));
        assert!(should_skip_name(".env.local"));
        assert!(!should_skip_name("notes.md"));
        assert!(!should_skip_name("env_helper.rs"));
    }

    #[test]
    fn file_search_skips_env_and_redacts_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("notes")).unwrap();
        fs::create_dir_all(ws.join("node_modules/pkg")).unwrap();
        fs::write(ws.join(".env"), "API_KEY=sk-ant-api03-abcdefghijklmnop12345").unwrap();
        fs::write(ws.join("node_modules/pkg/index.js"), "needle here").unwrap();
        fs::write(
            ws.join("notes/plan.md"),
            "needle found next to sk-proj-abcdefghijklmnop12345",
        )
        .unwrap();

        let (items, _) = search_files(&ws, "needle", 20).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].subtitle, "notes/plan.md");
        assert!(!items[0].snippet.contains("sk-proj-"));
        assert!(items[0].snippet.contains("[REDACTED_SECRET]"));
    }

    #[test]
    fn missing_workspace_reports_unreadable_not_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let bucket = measure_workspace(&tmp.path().join("does-not-exist"));
        assert!(!bucket.readable);
        assert!(bucket.bytes.is_none());
        assert!(bucket.count.is_none());
        assert!(bucket.error.is_some());
    }

    #[test]
    fn universal_storage_reports_honest_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("lib.db")).unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("hello.txt"), "hello world").unwrap();
        let ws_bucket = measure_workspace(&ws);
        assert!(ws_bucket.readable);
        assert_eq!(ws_bucket.count, Some(1));
        assert_eq!(ws_bucket.bytes, Some(11));

        let db_bucket = measure_database(&tmp.path().join("lib.db"));
        assert!(db_bucket.readable);
        assert!(db_bucket.bytes.unwrap_or(0) > 0);

        let img_bucket = measure_images(&db);
        assert!(img_bucket.readable);
        assert_eq!(img_bucket.count, Some(0));
    }
}
