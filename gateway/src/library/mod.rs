//! Mobile Library universal search & honest storage summary (#138).
//!
//! - Searches local workspace files, saved mobile images, and chats.
//! - Workspace-confined traversal: skips `.git`, `target`, `node_modules`,
//!   `.harness-worktrees`, `.env*`, credential files, and symlinks escaping the
//!   workspace root (including symlinked workspace root).
//! - Redacts full text FIRST via `sandbox::redact_persisted` + delimiter-aware
//!   token scrubbing BEFORE matching or snippet slicing.
//! - Honest storage reporting: unreadable or truncated sources report
//!   `readable: false` and an explicit error instead of fabricating `0`/partial totals.

use crate::api::AppState;
use crate::db::Database;
use crate::images::redact_delimited_secrets;
use crate::principal::OwnerOnly;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const SKIP_NAMES: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".next",
    "dist",
    ".harness-worktrees",
    ".env",
    ".envrc",
    ".npmrc",
    ".pypirc",
    ".netrc",
    "id_rsa",
    "id_ed25519",
];
const MAX_ENTRIES_VISITED: usize = 2_000;
const MAX_FILE_READ_BYTES: u64 = 256 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_RESULTS: usize = 60;
const MAX_SESSIONS_SCANNED: usize = 200;
const MAX_EVENTS_PER_SESSION: i64 = 40;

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

fn should_skip_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SKIP_NAMES.contains(&lower.as_str())
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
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

fn walk_workspace(
    root: &Path,
    visit: &mut impl FnMut(&Path, &str, &fs::Metadata),
) -> Result<WalkStats, String> {
    let root_meta = fs::symlink_metadata(root)
        .map_err(|e| format!("Workspace folder could not be accessed: {e}"))?;
    if root_meta.file_type().is_symlink() {
        return Err("Refusing to traverse a symlinked workspace folder.".into());
    }
    if !root_meta.is_dir() {
        return Err("Workspace path is not a directory.".into());
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("Could not resolve workspace folder: {e}"))?;

    let mut stack: Vec<(PathBuf, usize)> = vec![(canon_root.clone(), 0)];
    let mut entries_seen = 0usize;
    let mut truncated = false;
    let mut unreadable_dirs = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if truncated {
            break;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                if depth == 0 {
                    return Err(format!("Could not read workspace folder: {e}"));
                }
                unreadable_dirs += 1;
                continue;
            }
        };
        for entry in entries {
            if entries_seen >= MAX_ENTRIES_VISITED {
                truncated = true;
                break;
            }
            entries_seen += 1;
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    unreadable_dirs += 1;
                    continue;
                }
            };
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
                let rel = canon_path
                    .strip_prefix(&canon_root)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| name.to_string());
                visit(&canon_path, &rel, &meta);
            }
        }
    }
    Ok(WalkStats {
        truncated,
        unreadable_dirs,
    })
}

pub fn search_files(
    workspace_root: &Path,
    query: &str,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool), String> {
    let q = query.trim().to_ascii_lowercase();
    let mut items = Vec::new();
    let stats = walk_workspace(workspace_root, &mut |path, rel, meta| {
        if items.len() >= limit {
            return;
        }
        let redacted_rel = redact_delimited_secrets(rel);
        let rel_match = q.is_empty() || redacted_rel.to_ascii_lowercase().contains(&q);
        let mut snippet = String::new();
        let mut content_match = false;
        if meta.len() <= MAX_FILE_READ_BYTES && is_text_like(path) {
            if let Ok(raw_text) = fs::read_to_string(path) {
                // Redact FULL text BEFORE matching or slicing.
                let redacted_text = redact_delimited_secrets(&raw_text);
                if !q.is_empty() && redacted_text.to_ascii_lowercase().contains(&q) {
                    content_match = true;
                }
                if rel_match || content_match {
                    snippet = make_snippet_from_redacted(&redacted_text, &q);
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
                bytes: Some(meta.len()),
                updated_at: None,
            });
        }
    })?;
    Ok((items, stats.truncated || stats.unreadable_dirs > 0))
}

pub fn search_images(
    db: &Database,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    let q = query.trim().to_ascii_lowercase();
    let images = crate::images::list_images(db).map_err(|e| format!("Could not read images: {e}"))?;
    let mut items = Vec::new();
    for img in images {
        if items.len() >= limit {
            break;
        }
        let redacted_prompt = redact_delimited_secrets(&img.prompt);
        let matched = q.is_empty()
            || redacted_prompt.to_ascii_lowercase().contains(&q)
            || img.style.to_ascii_lowercase().contains(&q)
            || img.backend.to_ascii_lowercase().contains(&q);
        if matched {
            items.push(SearchResultItem {
                id: format!("image:{}", img.id),
                kind: "images".into(),
                title: redacted_prompt.clone(),
                subtitle: format!("{} · {} · {}", img.aspect, img.style, img.cost_label),
                snippet: make_snippet_from_redacted(&redacted_prompt, &q),
                bytes: Some(img.bytes),
                updated_at: Some(img.updated_at),
            });
        }
    }
    Ok(items)
}

fn read_recent_event_texts(db: &Database, session_id: &str) -> Result<Vec<String>, String> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT payload_json FROM events
             WHERE session_id = ?1
             ORDER BY seq DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![session_id, MAX_EVENTS_PER_SESSION], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .map_err(|e| format!("Could not read chat events: {e}"))
    .map(|payloads| {
        payloads
            .into_iter()
            .map(|raw| {
                let text = serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| {
                        v.get("text")
                            .or_else(|| v.get("content"))
                            .and_then(|s| s.as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or(raw);
                redact_delimited_secrets(&text)
            })
            .collect()
    })
}

pub fn search_chats(
    db: &Database,
    query: &str,
    limit: usize,
) -> Result<(Vec<SearchResultItem>, bool), String> {
    let q = query.trim().to_ascii_lowercase();
    let sessions = db
        .list_sessions()
        .map_err(|e| format!("Could not read chats: {e}"))?;
    let mut truncated = sessions.len() > MAX_SESSIONS_SCANNED;
    let mut items = Vec::new();
    for s in sessions.into_iter().take(MAX_SESSIONS_SCANNED) {
        if items.len() >= limit {
            truncated = true;
            break;
        }
        let redacted_title = redact_delimited_secrets(&s.title);
        let title_match = q.is_empty() || redacted_title.to_ascii_lowercase().contains(&q);
        let event_texts = read_recent_event_texts(db, &s.id)?;
        let mut snippet = String::new();
        let mut event_match = false;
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
        if title_match || event_match {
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
    Ok((items, truncated))
}

pub fn measure_workspace(workspace_root: &Path) -> StorageBucket {
    let mut total_bytes = 0u64;
    let mut count = 0usize;
    match walk_workspace(workspace_root, &mut |_path, _rel, meta| {
        total_bytes = total_bytes.saturating_add(meta.len());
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
    let kind = match query
        .kind
        .as_deref()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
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
        let q_files = q.clone();
        match tokio::task::spawn_blocking(move || search_files(&ws, &q_files, MAX_RESULTS)).await {
            Ok(Ok((items, trunc))) => {
                truncated |= trunc;
                results.extend(items);
            }
            Ok(Err(e)) => errors.push(e),
            Err(e) => errors.push(format!("File search failed: {e}")),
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
            Ok((items, trunc)) => {
                truncated |= trunc;
                results.extend(items);
            }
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
mod tests {
    use super::*;

    #[test]
    fn skips_sensitive_and_build_directories_case_insensitive() {
        assert!(should_skip_name(".git"));
        assert!(should_skip_name(".GIT"));
        assert!(should_skip_name("target"));
        assert!(should_skip_name("node_modules"));
        assert!(should_skip_name(".harness-worktrees"));
        assert!(should_skip_name(".env"));
        assert!(should_skip_name(".ENV.local"));
        assert!(should_skip_name(".envrc"));
        assert!(should_skip_name(".npmrc"));
        assert!(should_skip_name(".pypirc"));
        assert!(should_skip_name(".netrc"));
        assert!(should_skip_name("id_rsa"));
        assert!(should_skip_name("id_ed25519"));
        assert!(should_skip_name("server.PEM"));
        assert!(should_skip_name("private.key"));
        assert!(!should_skip_name("notes.md"));
        assert!(!should_skip_name("env_helper.rs"));
    }

    #[test]
    fn file_search_redacts_before_matching_and_skips_env() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(ws.join("notes")).unwrap();
        fs::create_dir_all(ws.join("node_modules/pkg")).unwrap();
        fs::write(ws.join(".env"), "API_KEY=sk-ant-api03-abcdefghijklmnop12345").unwrap();
        fs::write(ws.join("node_modules/pkg/index.js"), "needle here").unwrap();
        fs::write(
            ws.join("notes/plan.md"),
            "needle found with API_KEY=sk-proj-abcdefghijklmnop12345 and {\"k\":\"sk-ant-api03-abcdefghijklmnop12345\"}",
        )
        .unwrap();

        // Must NOT match secret text because full text is redacted before matching.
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

    #[test]
    fn search_chats_redacts_event_text_before_matching() {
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
        db.append_event(
            &s.id,
            "user",
            "user",
            "message",
            serde_json::json!({ "text": "hello key=sk-proj-abcdefghijklmnop12345" }),
            false,
        )
        .unwrap();

        let (secret_hits, _) = search_chats(&db, "sk-proj-abcdef", 10).unwrap();
        assert!(secret_hits.is_empty());

        let (hits, _) = search_chats(&db, "hello", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].snippet.contains("sk-proj-"));
        assert!(hits[0].snippet.contains("[REDACTED_SECRET]"));
    }
}
