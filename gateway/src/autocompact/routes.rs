//! Settings and outlook of automatic compaction. Owner only.
//!
//! - `GET|PUT /api/autocompact` — the setting for every chat.
//! - `GET|PUT /api/sessions/{id}/autocompact` — one chat's setting, and what
//!   the next message would do. `GET` takes what a message can name and the
//!   window depends on: `provider`, `model_id`, `endpoint`, `context_limit`.
//! - `POST /api/autocompact/prune-preview` — read-only pre-summarization prune
//!   plan for a supplied item list.

use super::prune::{ContextItem, ItemKind, PrunePlanner};
use super::{store, Target};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

const MAX_LIMIT: i64 = 10_000_000;
const PRUNE_PREVIEW_MAX_BODY: usize = 256 * 1024;
const PRUNE_PREVIEW_MAX_ITEMS: usize = 512;
const PRUNE_PREVIEW_MAX_ID_BYTES: usize = 128;
const PRUNE_PREVIEW_MAX_TEXT_BYTES: usize = 65_536;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/autocompact", get(get_global).put(put_global))
        .route("/sessions/{id}/autocompact", get(get_chat).put(put_chat))
        .route(
            "/autocompact/prune-preview",
            post(prune_preview).layer(DefaultBodyLimit::max(PRUNE_PREVIEW_MAX_BODY)),
        )
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn unreadable(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "auto-compaction: could not read or write its settings");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "The compaction settings could not be read or saved.")
}

fn checked(s: store::Setting) -> Result<store::Setting, Response> {
    match s.limit_tokens {
        Some(n) if !(1..=MAX_LIMIT).contains(&n) => {
            Err(fail(StatusCode::BAD_REQUEST, "limit_tokens must be between 1 and 10000000."))
        }
        _ => Ok(s),
    }
}

async fn get_global(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    match state.db.with_conn(|c| Ok(store::global(c)?)) {
        Ok(s) => Json(s).into_response(),
        Err(e) => unreadable(e),
    }
}

async fn put_global(_owner: OwnerOnly, State(state): State<AppState>, Json(s): Json<store::Setting>) -> Response {
    let s = match checked(s) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state.db.with_conn(|c| Ok(store::put_global(c, s)?)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => unreadable(e),
    }
}

#[derive(serde::Deserialize)]
struct Next {
    provider: Option<String>,
    model_id: Option<String>,
    endpoint: Option<String>,
    context_limit: Option<i64>,
}

async fn get_chat(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Query(next): Query<Next>,
) -> Response {
    let session = match state.db.get_session(&sid) {
        Ok(Some(s)) => s,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return unreadable(e),
    };
    let provider = next.provider.unwrap_or(session.provider);
    let model = next.model_id.unwrap_or(session.model_id);
    // As a send reads them: only an engine on this computer is asked.
    let target =
        Target { provider: &provider, model: &model, stated: next.context_limit, endpoint: next.endpoint.as_deref() };
    let outlook = match super::outlook(&state, &sid, &target).await {
        Ok(o) => o,
        Err(e) => return unreadable(e),
    };
    let settings = state.db.with_conn(|c| Ok((store::effective(c, &sid)?, store::chat(c, &sid)?, store::global(c)?)));
    match settings {
        Ok((effective, chat, global)) => Json(json!({
            "enabled": effective.enabled,
            "paused": effective.paused,
            "limit_tokens": effective.limit_tokens,
            "chat": chat,
            "global": global,
            "outlook": outlook,
        }))
        .into_response(),
        Err(e) => unreadable(e),
    }
}

async fn put_chat(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(s): Json<store::Setting>,
) -> Response {
    let s = match checked(s) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state.db.get_session(&sid) {
        Ok(Some(_)) => {}
        Ok(None) => return fail(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return unreadable(e),
    }
    match state.db.with_conn(|c| Ok(store::put_chat(c, &sid, s)?)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => unreadable(e),
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum PruneKindInput {
    Message,
    ToolOutput,
    WriteRefusal,
    Summary,
}

impl From<PruneKindInput> for ItemKind {
    fn from(kind: PruneKindInput) -> Self {
        match kind {
            PruneKindInput::Message => ItemKind::Message,
            PruneKindInput::ToolOutput => ItemKind::ToolOutput,
            PruneKindInput::WriteRefusal => ItemKind::WriteRefusal,
            PruneKindInput::Summary => ItemKind::Summary,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PruneItemInput {
    id: String,
    kind: PruneKindInput,
    #[serde(default)]
    pinned: bool,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrunePreviewReq {
    target_tokens: usize,
    verbatim_tail: usize,
    items: Vec<PruneItemInput>,
}

async fn prune_preview(
    _owner: OwnerOnly,
    body: Result<Json<PrunePreviewReq>, JsonRejection>,
) -> Response {
    let Json(req) = match body {
        Ok(b) => b,
        Err(e) => return fail(e.status(), "Invalid prune preview request."),
    };
    if req.target_tokens == 0 || req.target_tokens > MAX_LIMIT as usize {
        return fail(StatusCode::BAD_REQUEST, "target_tokens must be between 1 and 10000000.");
    }
    if req.items.len() > PRUNE_PREVIEW_MAX_ITEMS {
        return fail(StatusCode::BAD_REQUEST, "items must not exceed 512 entries.");
    }

    let mut context_items = Vec::new();
    for item in req.items {
        if item.id.trim().is_empty()
            || item.id.len() > PRUNE_PREVIEW_MAX_ID_BYTES
            || item
                .id
                .chars()
                .any(|c| c.is_control() || crate::pr_feedback::classify::is_hidden(c))
        {
            return fail(
                StatusCode::BAD_REQUEST,
                "Each item id must be non-empty, at most 128 bytes, and contain no control or hidden characters.",
            );
        }
        if item.text.len() > PRUNE_PREVIEW_MAX_TEXT_BYTES {
            return fail(
                StatusCode::BAD_REQUEST,
                "Each item text must be at most 65536 bytes.",
            );
        }
        context_items.push(ContextItem {
            id: item.id,
            kind: item.kind.into(),
            pinned: item.pinned,
            text: item.text,
        });
    }

    let report = PrunePlanner::plan(&context_items, req.target_tokens, req.verbatim_tail);
    let masked_items: Vec<serde_json::Value> = report
        .masked_items
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "pointer": m.pointer,
                "original_bytes": m.original_bytes,
                "original_sha256": m.original_sha256,
            })
        })
        .collect();

    Json(json!({
        "read_only": true,
        "tokens_before": report.tokens_before,
        "tokens_after": report.tokens_after,
        "masked_items": masked_items,
        "pruned_ids": report.pruned_ids,
        "preserved_verbatim_ids": report.preserved_verbatim_ids,
        "preserved_refusal_ids": report.preserved_refusal_ids,
        "still_needs_summary": report.still_needs_summary,
    }))
    .into_response()
}
