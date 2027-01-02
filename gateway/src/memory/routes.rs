//! Owner-only HTTP routes for memory supersession, temporal recall,
//! contradiction detection, and scoped export/import (#52).
//!
//! All routes require [`OwnerOnly`] and fail closed on invalid/empty scopes
//! or missing scope IDs. Request JSON and query structs use
//! `#[serde(deny_unknown_fields)]`.

use super::{validate_scope_id, MemoryItem, MemoryProvenance, MemoryScope, NewMemory, ReadAllowList};
use crate::api::AppState;
use crate::principal::{json_error, OwnerOnly};
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, DefaultBodyLimit, Query, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

/// Maximum body size for `POST /memory/supersede` (64 KiB).
pub const MAX_SUPERSEDE_BYTES: usize = 64 * 1024;
/// Maximum body size for `POST /memory/import` (1 MiB).
pub const MAX_IMPORT_BYTES: usize = 1024 * 1024;
/// Maximum number of items accepted in a single `POST /memory/import`.
pub const MAX_IMPORT_ITEMS: usize = 500;
/// Default result limit for `search`, `as-of`, and `contradictions` queries.
pub const DEFAULT_QUERY_LIMIT: usize = 50;
/// Maximum allowed result limit for `search`, `as-of`, and `contradictions` queries.
pub const MAX_QUERY_LIMIT: usize = 50;
/// Maximum allowed UTF-8 byte length for a `GET /memory/search` query string.
pub const MAX_SEARCH_QUERY_BYTES: usize = 256;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/memory/search", get(search_handler))
        .route(
            "/memory/supersede",
            post(supersede_handler).layer(DefaultBodyLimit::max(MAX_SUPERSEDE_BYTES)),
        )
        .route("/memory/as-of", get(as_of_handler))
        .route("/memory/contradictions", get(contradictions_handler))
        .route("/memory/export", get(export_handler))
        .route(
            "/memory/import",
            post(import_handler).layer(DefaultBodyLimit::max(MAX_IMPORT_BYTES)),
        )
}

fn default_category() -> String {
    "note".to_string()
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn parse_scope(scope_kind: &str, scope_id: Option<&str>) -> Result<MemoryScope, Response> {
    match scope_kind {
        "global" => {
            if let Some(id) = scope_id {
                if !id.is_empty() {
                    return Err(json_error(
                        StatusCode::BAD_REQUEST,
                        "global scope must not include a scope_id.",
                    ));
                }
            }
            Ok(MemoryScope::Global)
        }
        "bot" => {
            let id = scope_id
                .filter(|s| !s.is_empty())
                .ok_or_else(|| json_error(StatusCode::BAD_REQUEST, "bot scope requires scope_id."))?;
            validate_scope_id(id)
                .map_err(|_| json_error(StatusCode::BAD_REQUEST, "Invalid memory scope_id."))?;
            Ok(MemoryScope::Bot(id.to_string()))
        }
        "session" => {
            let id = scope_id
                .filter(|s| !s.is_empty())
                .ok_or_else(|| json_error(StatusCode::BAD_REQUEST, "session scope requires scope_id."))?;
            validate_scope_id(id)
                .map_err(|_| json_error(StatusCode::BAD_REQUEST, "Invalid memory scope_id."))?;
            Ok(MemoryScope::Session(id.to_string()))
        }
        _ => Err(json_error(
            StatusCode::BAD_REQUEST,
            "Invalid scope_kind; expected global, bot, or session.",
        )),
    }
}

fn validate_limit(limit: Option<usize>) -> Result<usize, Response> {
    let lim = limit.unwrap_or(DEFAULT_QUERY_LIMIT);
    if lim == 0 || lim > MAX_QUERY_LIMIT {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            "limit must be between 1 and 50.",
        ));
    }
    Ok(lim)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeDto {
    kind: String,
    #[serde(default)]
    id: Option<String>,
}

impl ScopeDto {
    fn into_scope(self) -> Result<MemoryScope, Response> {
        parse_scope(&self.kind, self.id.as_deref())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryItemDto {
    id: String,
    scope: ScopeDto,
    category: String,
    title: String,
    content: String,
    tags: Vec<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    seq: Option<i64>,
    created_at: String,
    #[serde(default)]
    provenance: MemoryProvenance,
    #[serde(default)]
    content_sha256: String,
    #[serde(default)]
    superseded_by: Option<String>,
    #[serde(default)]
    superseded_at: Option<i64>,
}

impl MemoryItemDto {
    fn into_item(self) -> Result<MemoryItem, Response> {
        let scope = self.scope.into_scope()?;
        Ok(MemoryItem {
            id: self.id,
            scope,
            category: self.category,
            title: self.title,
            content: self.content,
            tags: self.tags,
            thread_id: self.thread_id,
            seq: self.seq,
            created_at: self.created_at,
            provenance: self.provenance,
            content_sha256: self.content_sha256,
            superseded_by: self.superseded_by,
            superseded_at: self.superseded_at,
        })
    }
}

fn map_supersede_error(err: &anyhow::Error) -> Response {
    let msg = err.to_string();
    let status = if msg.contains("invalid memory scope id") {
        StatusCode::BAD_REQUEST
    } else if msg.contains("not found") {
        StatusCode::NOT_FOUND
    } else if msg.contains("curated memory items cannot be superseded")
        || msg.contains("already superseded")
        || msg.contains("cross-scope supersession")
    {
        StatusCode::CONFLICT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    json_error(status, &msg)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SupersedeReq {
    old_id: String,
    scope: ScopeDto,
    #[serde(default = "default_category")]
    category: String,
    #[serde(default)]
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    seq: Option<i64>,
    #[serde(default)]
    provenance: MemoryProvenance,
}

/// `POST /api/memory/supersede`
async fn supersede_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    payload: Result<Json<SupersedeReq>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(r) => r,
        Err(rej) if rej.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Supersede payload exceeds 64 KiB limit.",
            );
        }
        Err(rej) => return json_error(StatusCode::BAD_REQUEST, &format!("Invalid JSON body: {rej}")),
    };
    if req.old_id.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "old_id must not be empty.");
    }
    if req.content.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "content must not be empty.");
    }
    let scope = match req.scope.into_scope() {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    if let Some(ref tid) = req.thread_id {
        if validate_scope_id(tid).is_err() {
            return json_error(StatusCode::BAD_REQUEST, "Invalid thread_id.");
        }
    }
    let allow = match ReadAllowList::only(scope.clone()) {
        Ok(a) => a,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    let replacement = NewMemory {
        scope,
        category: req.category,
        title: req.title,
        content: req.content,
        tags: req.tags,
        thread_id: req.thread_id,
        seq: req.seq,
    };
    match state
        .durable
        .memory_store()
        .supersede(&allow, &req.old_id, replacement, req.provenance)
    {
        Ok(item) => (
            StatusCode::CREATED,
            Json(json!({
                "id": item.id,
                "content_sha256": item.content_sha256,
                "old_id": req.old_id,
                "item": item,
            })),
        )
            .into_response(),
        Err(e) => map_supersede_error(&e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchQuery {
    scope_kind: String,
    #[serde(default)]
    scope_id: Option<String>,
    q: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_global: bool,
}

/// `GET /api/memory/search`
async fn search_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    request: Request<Body>,
) -> Response {
    let Query(q) = match Query::<SearchQuery>::try_from_uri(request.uri()) {
        Ok(parsed) => parsed,
        Err(_) => {
            return json_error(StatusCode::BAD_REQUEST, "Invalid search query parameters.");
        }
    };
    let scope = match parse_scope(&q.scope_kind, q.scope_id.as_deref()) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let q_trimmed = q.q.trim();
    if q_trimmed.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "q must not be empty.");
    }
    if q_trimmed.len() > MAX_SEARCH_QUERY_BYTES {
        return json_error(StatusCode::BAD_REQUEST, "q must not exceed 256 bytes.");
    }
    if q_trimmed
        .chars()
        .any(|c| c.is_control() || crate::pr_feedback::classify::is_hidden(c))
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "q contains disallowed control or hidden characters.",
        );
    }
    let limit = match validate_limit(q.limit) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let scopes = if q.include_global && scope != MemoryScope::Global {
        vec![scope.clone(), MemoryScope::Global]
    } else {
        vec![scope.clone()]
    };
    let allow = match ReadAllowList::new(scopes) {
        Ok(a) => a,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    match state
        .durable
        .memory_store()
        .recall(&allow, q_trimmed, limit, false)
    {
        Ok(items) => Json(json!({
            "query": q_trimmed,
            "scope": scope,
            "include_global": q.include_global,
            "items": items,
        }))
        .into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "memory search failed");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "Memory search failed.")
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AsOfQuery {
    scope_kind: String,
    #[serde(default)]
    scope_id: Option<String>,
    query: String,
    as_of_unix: i64,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/memory/as-of`
async fn as_of_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Query(q): Query<AsOfQuery>,
) -> Response {
    let scope = match parse_scope(&q.scope_kind, q.scope_id.as_deref()) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    if q.as_of_unix <= 0 {
        return json_error(StatusCode::BAD_REQUEST, "as_of_unix must be > 0.");
    }
    let limit = match validate_limit(q.limit) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let allow = match ReadAllowList::only(scope.clone()) {
        Ok(a) => a,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    match state
        .durable
        .memory_store()
        .recall_as_of(&allow, &q.query, q.as_of_unix, limit)
    {
        Ok(results) => Json(json!({
            "scope": scope,
            "as_of_unix": q.as_of_unix,
            "results": results,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContradictionsQuery {
    scope_kind: String,
    #[serde(default)]
    scope_id: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/memory/contradictions`
async fn contradictions_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Query(q): Query<ContradictionsQuery>,
) -> Response {
    let scope = match parse_scope(&q.scope_kind, q.scope_id.as_deref()) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let limit = match validate_limit(q.limit) {
        Ok(l) => l,
        Err(resp) => return resp,
    };
    let allow = match ReadAllowList::only(scope.clone()) {
        Ok(a) => a,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    match state
        .durable
        .memory_store()
        .find_contradictions(&allow, q.category.as_deref(), limit)
    {
        Ok(contradictions) => Json(json!({
            "scope": scope,
            "contradictions": contradictions,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportQuery {
    scope_kind: String,
    #[serde(default)]
    scope_id: Option<String>,
    #[serde(default)]
    include_superseded: bool,
}

/// `GET /api/memory/export`
async fn export_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Query(q): Query<ExportQuery>,
) -> Response {
    let scope = match parse_scope(&q.scope_kind, q.scope_id.as_deref()) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let allow = match ReadAllowList::only(scope.clone()) {
        Ok(a) => a,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    match state
        .durable
        .memory_store()
        .export_scoped(&allow, q.include_superseded)
    {
        Ok(items) => Json(json!({
            "scope": scope,
            "include_superseded": q.include_superseded,
            "count": items.len(),
            "items": items,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportReq {
    scope: ScopeDto,
    items: Vec<MemoryItemDto>,
}

/// `POST /api/memory/import`
async fn import_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    payload: Result<Json<ImportReq>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(r) => r,
        Err(rej) if rej.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Import payload exceeds 1 MiB limit.",
            );
        }
        Err(rej) => return json_error(StatusCode::BAD_REQUEST, &format!("Invalid JSON body: {rej}")),
    };
    let target_scope = match req.scope.into_scope() {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    if req.items.len() > MAX_IMPORT_ITEMS {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Import exceeds maximum of 500 items.",
        );
    }
    let mut items = Vec::new();
    for (idx, dto) in req.items.into_iter().enumerate() {
        let item = match dto.into_item() {
            Ok(it) => it,
            Err(resp) => return resp,
        };
        if item.scope != target_scope {
            return json_error(
                StatusCode::CONFLICT,
                &format!("Item {idx} scope does not match target scope."),
            );
        }
        if item.superseded_by.is_some() || item.superseded_at.is_some() {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!(
                    "Item {idx} is superseded/retired and cannot be imported as an active memory."
                ),
            );
        }
        let expected = sha256_hex(&item.content);
        if item.content_sha256.is_empty() || !item.content_sha256.eq_ignore_ascii_case(&expected) {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!("Item {idx} content_sha256 mismatch."),
            );
        }
        items.push(item);
    }
    match state
        .durable
        .memory_store()
        .import_scoped(&target_scope, &items)
    {
        Ok(imported) => (
            StatusCode::CREATED,
            Json(json!({
                "scope": target_scope,
                "imported": imported,
            })),
        )
            .into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}
