//! Documents and their versions, kept in the gateway's database (#139).
//! Every route is for the owner only. Who made a version is taken from the
//! caller, never from what was sent.

mod store;
#[cfg(test)]
mod tests;

pub use store::migrate;

use crate::api::AppState;
use crate::principal::{json_error, OwnerOnly};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{routing::get, routing::post, Json, Router};
use serde_json::json;
use store::{NewDocument, NewVersion, Refusal};

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Refusal::Bad(why) => json_error(StatusCode::BAD_REQUEST, &why),
            Refusal::NotFound => json_error(StatusCode::NOT_FOUND, "That document does not exist."),
            Refusal::NoVersion => json_error(StatusCode::NOT_FOUND, "That version does not exist."),
            Refusal::Stale =>json_error(StatusCode::CONFLICT, "Not saved: the document has a newer version. Open it again, then make your change."),
            Refusal::StaleDelete => json_error(StatusCode::CONFLICT, "Not deleted: the document has a newer version. Open it again, then decide."),
            Refusal::TooLarge => {
                let most = store::MAX_TEXT;
                json_error(StatusCode::PAYLOAD_TOO_LARGE, &format!("Not saved: that is too large. A document's text can be at most {most} characters."))
            }
            Refusal::Failed(e) => {
                tracing::warn!(error = %e, "Documents could not be read or saved");
                json_error(StatusCode::INTERNAL_SERVER_ERROR, "Documents could not be read or saved.")
            }
        }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/artifacts", get(list_handler).post(create_handler))
        .route("/artifacts/{id}", get(read_handler).delete(delete_handler))
        .route("/artifacts/{id}/versions", post(save_handler))
        .route("/artifacts/{id}/versions/{n}", get(version_handler))
}

/// A body that does not fit is answered with a sentence of our own, which
/// repeats nothing that was sent.
fn body<T>(sent: Result<Json<T>, JsonRejection>) -> Result<T, Refusal> {
    sent.map(|Json(v)| v).map_err(|e| match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => Refusal::TooLarge,
        _ => Refusal::Bad("That request could not be read. Send only the fields a document has.".into()),
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DecidedOn {
    base_version: i64,
}

async fn list_handler(OwnerOnly(_): OwnerOnly, State(state): State<AppState>) -> Result<Response, Refusal> {
    Ok(Json(json!({ "documents": store::list(&state.db)? })).into_response())
}

async fn create_handler(
    OwnerOnly(who): OwnerOnly,
    State(state): State<AppState>,
    sent: Result<Json<NewDocument>, JsonRejection>,
) -> Result<Response, Refusal> {
    let made = store::create(&state.db, body(sent)?, &who.label())?;
    Ok((StatusCode::CREATED, Json(json!({ "document": made }))).into_response())
}

async fn read_handler(OwnerOnly(_): OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Result<Response, Refusal> {
    let (found, content, versions) = store::read(&state.db, &id)?;
    Ok(Json(json!({ "document": found, "content": content, "versions": versions })).into_response())
}

async fn version_handler(OwnerOnly(_): OwnerOnly, State(state): State<AppState>, Path((id, n)): Path<(String, String)>) -> Result<Response, Refusal> {
    // No version has a number that is not one.
    let found = store::read_version(&state.db, &id, n.parse().unwrap_or(0))?;
    Ok(Json(json!({ "version": found })).into_response())
}

async fn save_handler(
    OwnerOnly(who): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    sent: Result<Json<NewVersion>, JsonRejection>,
) -> Result<Response, Refusal> {
    let saved = store::save(&state.db, &id, body(sent)?, &who.label())?;
    Ok((StatusCode::CREATED, Json(json!({ "document": saved }))).into_response())
}

async fn delete_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    sent: Result<Query<DecidedOn>, QueryRejection>,
) -> Result<Response, Refusal> {
    let Ok(Query(decided)) = sent else {
        return Err(Refusal::Bad("Say which version you are deleting (base_version).".into()));
    };
    store::delete(&state.db, &id, decided.base_version)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
