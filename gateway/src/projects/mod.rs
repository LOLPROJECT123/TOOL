//! Which projects the owner pinned, kept in the gateway's database (#139). A
//! project is a chat's workspace id. Every route is for the owner only, one
//! change touches one entry, and nothing here reaches the network.

#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::db::{begin_step, Database};
use crate::principal::{json_error, OwnerOnly};
use axum::extract::{rejection::JsonRejection, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const MAX_PINS: i64 = 100;
pub const MAX_ID: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    workspace_id: String,
    pinned: bool,
}

#[derive(Serialize)]
struct Pin {
    workspace_id: String,
    pinned_at: String,
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    // `seq` keeps the order of pinning, whatever the clock does.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_pins (seq INTEGER PRIMARY KEY, workspace_id TEXT NOT NULL UNIQUE, pinned_at TEXT NOT NULL);",
    )
}

fn read(conn: &Connection) -> rusqlite::Result<Vec<Pin>> {
    let mut all = conn.prepare("SELECT workspace_id, pinned_at FROM project_pins ORDER BY seq")?;
    let pins = all.query_map([], |r| Ok(Pin { workspace_id: r.get(0)?, pinned_at: r.get(1)? }))?;
    pins.collect()
}

/// One statement: no transaction, so no writer is waited for.
fn list(db: &Database) -> anyhow::Result<Vec<Pin>> {
    db.with_conn(|conn| Ok(read(conn)?))
}

/// Pins or unpins one project and gives the pins as they are then. `None`:
/// there is no room for one more, and nothing was changed.
fn pin(db: &Database, id: &str, pinned: bool) -> anyhow::Result<Option<Vec<Pin>>> {
    db.with_conn(|conn| {
        let step = begin_step(conn)?;
        if pinned {
            let (held, count): (bool, i64) = step.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_pins WHERE workspace_id = ?1), COUNT(*) FROM project_pins",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if !held && count >= MAX_PINS {
                return Ok(None);
            }
            step.execute(
                "INSERT OR IGNORE INTO project_pins (workspace_id, pinned_at) VALUES (?1, ?2)",
                params![id, chrono::Utc::now().to_rfc3339()],
            )?;
        } else {
            step.execute("DELETE FROM project_pins WHERE workspace_id = ?1", [id])?;
        }
        let now = read(&step)?;
        step.commit()?;
        Ok(Some(now))
    })
}

fn failed(e: anyhow::Error) -> Response {
    tracing::warn!(error = %e, "Pinned projects could not be read or saved");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, "Pinned projects could not be read or saved.")
}

fn refused(why: &str) -> Response {
    json_error(StatusCode::BAD_REQUEST, why)
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/projects/pins", get(list_handler).post(change_handler))
}

async fn list_handler(OwnerOnly(_): OwnerOnly, State(state): State<AppState>) -> Result<Response, Response> {
    Ok(Json(json!({ "pins": list(&state.db).map_err(failed)? })).into_response())
}

async fn change_handler(
    OwnerOnly(_): OwnerOnly,
    State(state): State<AppState>,
    sent: Result<Json<Change>, JsonRejection>,
) -> Result<Response, Response> {
    // No refusal here repeats any of what was sent.
    let Json(change) = sent.map_err(|_| refused("Send workspace_id and pinned (true or false), and nothing else."))?;
    let id = change.workspace_id.as_str();
    // The same ids the phone's project cards accept.
    let fits = |c: char| c.is_ascii_alphanumeric() || "._:@/-".contains(c);
    if id.is_empty() || id.len() > MAX_ID || !id.chars().all(fits) {
        return Err(refused(&format!("That is not a project id. It has 1 to {MAX_ID} letters, digits or . _ : @ / - characters.")));
    }
    // No secrets in rows. Unpinning stays possible.
    if change.pinned && crate::sandbox::redact_persisted(id) != id {
        return Err(refused("Not pinned: that id looks like a key or password."));
    }
    match pin(&state.db, id, change.pinned).map_err(failed)? {
        Some(pins) => Ok(Json(json!({ "pins": pins })).into_response()),
        None => Err(refused(&format!("Not pinned: at most {MAX_PINS} projects can be pinned. Unpin one first."))),
    }
}
