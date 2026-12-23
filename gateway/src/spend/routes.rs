//! Owner-only routes for utility slots, price rows and the Pareto
//! suggestion (#71). Agent tokens are refused by the route allowlist and,
//! again, by the `OwnerOnly` extractor.

use super::{account_notes, prices, slots};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::Deserialize;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/utility-slots", get(list_slots))
        .route("/utility-slots/{slot}", axum::routing::put(put_slot))
        .route("/spend/prices", get(list_prices).put(put_price))
        .route("/spend/summary", get(summary))
        .route("/spend/account-notes", get(account_notes::list))
        .route("/spend/account-notes/{provider}", axum::routing::put(account_notes::put))
        .route("/router/pareto", get(pareto))
}

fn bad(status: StatusCode, msg: impl Into<String>) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

async fn list_slots(_o: OwnerOnly, State(state): State<AppState>) -> impl IntoResponse {
    match slots::list(&state.db) {
        Ok(rows) => Json(serde_json::json!({ "slots": rows, "names": slots::SLOTS })).into_response(),
        Err(e) => bad(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    }
}

#[derive(Deserialize)]
struct SlotReq {
    provider: String,
    model_id: String,
    endpoint: Option<String>,
}

async fn put_slot(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Path(slot): Path<String>,
    Json(req): Json<SlotReq>,
) -> impl IntoResponse {
    match slots::set(&state.db, &slot, &req.provider, &req.model_id, req.endpoint.as_deref(), &owner.label()) {
        Ok(row) => Json(row).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn list_prices(_o: OwnerOnly, State(state): State<AppState>) -> impl IntoResponse {
    match prices::list(&state.db) {
        Ok(rows) => Json(serde_json::json!({ "prices": rows })).into_response(),
        Err(e) => bad(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    }
}

async fn put_price(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Json(mut row): Json<prices::PriceRow>,
) -> impl IntoResponse {
    // The row says who entered it; the label is server-derived.
    row.source = format!("{} (entered by {})", row.source.trim(), owner.label());
    match prices::upsert(&state.db, row) {
        Ok(r) => Json(r).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

/// Per paid provider: spent (settled + reserved + unconfirmed) and cap.
async fn summary(_o: OwnerOnly, State(state): State<AppState>) -> impl IntoResponse {
    Json(super::budget_rows(&state.db)).into_response()
}

#[derive(Deserialize)]
struct ParetoQuery {
    floor: Option<f64>,
    min_samples: Option<u32>,
    task_kind: Option<String>,
}

async fn pareto(_o: OwnerOnly, State(state): State<AppState>, Query(q): Query<ParetoQuery>) -> impl IntoResponse {
    let floor = q.floor.unwrap_or(0.8);
    if !floor.is_finite() || !(0.0..=1.0).contains(&floor) {
        return bad(StatusCode::BAD_REQUEST, "floor must be between 0 and 1");
    }
    let min_samples = q.min_samples.unwrap_or(3);
    let kind = q.task_kind.unwrap_or_else(|| "python_tests".into());
    let configured = state.vault.configured_providers();
    let cands: Vec<_> = match crate::router::pareto::candidates(&state.db, &kind) {
        Ok(c) => c
            .into_iter()
            // Local models, plus paid providers that have a key here.
            .filter(|c| !crate::providers::is_third_party_api(&c.provider) || configured.contains(&c.provider))
            .collect(),
        Err(e) => return bad(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
    };
    let suggestion = crate::router::pareto::pick(&cands, floor, min_samples);
    Json(serde_json::json!({
        "suggestion": suggestion,
        "candidates": cands,
        "floor": floor,
        "min_samples": min_samples,
        "task_kind": kind,
        "note": "A suggestion from sandbox-verified results on this machine. Nothing is switched automatically.",
    }))
    .into_response()
}
