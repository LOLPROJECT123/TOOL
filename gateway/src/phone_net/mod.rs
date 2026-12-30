//! Phone access, first part: which network interfaces TOOL would accept.
//! It opens nothing, stores nothing and contacts nothing.

pub mod checks;
pub mod interfaces;
mod routes;
pub mod settings_guard;
// Nothing listens for a phone yet, so only tests build the router.
#[cfg(test)]
mod router;
#[cfg(test)]
mod pairing_tests;
#[cfg(test)]
mod router_tests;
#[cfg(test)]
mod routes_tests;
#[cfg(test)]
mod settings_guard_tests;
#[cfg(test)]
mod tests;

use crate::principal::{peer_is_loopback, OwnerOnly};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};

pub fn routes() -> Router<crate::api::AppState> {
    let routes = Router::new()
        .route("/phone-access/networks", get(networks))
        .merge(settings_guard::routes());
    // A code is of no use until something listens for a phone.
    #[cfg(test)]
    let routes = routes.merge(crate::principal::phone_pairing::owner_routes());
    routes
}

async fn networks(_owner: OwnerOnly, request: axum::extract::Request) -> Response {
    if !peer_is_loopback(&request) {
        let error = "The list of networks is shown only on the computer running TOOL.";
        return (StatusCode::FORBIDDEN, Json(json!({ "error": error }))).into_response();
    }
    let read = tokio::task::spawn_blocking(interfaces::read).await;
    Json(answer(finished(read))).into_response()
}

type Read = Result<Vec<checks::Interface>, String>;

/// A reading task that failed gives a fixed sentence, never its own text.
fn finished<E>(task: Result<Read, E>) -> Read {
    task.unwrap_or_else(|_| Err("TOOL couldn't read the list of interfaces.".into()))
}

fn answer(read: Read) -> Value {
    let can_tell = read.is_ok();
    let reason = read.as_ref().err().cloned();
    let interfaces: Vec<Value> = read
        .unwrap_or_default()
        .iter()
        .map(|i| {
            let verdict = checks::accepted(i);
            json!({
                "name": i.name,
                "kind": i.kind,
                "addresses": i.addresses,
                "carries_other_traffic": checks::carries_other_traffic(i),
                "accepted": verdict.is_ok(),
                "reason": verdict.as_ref().err().map_or("A private network's tunnel.", String::as_str),
                "accepted_addresses": verdict.as_deref().unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "phone_access": "not_built",
        "message": "Phone access isn't built yet. This only lists the networks TOOL would accept.",
        "can_tell": can_tell,
        "reason": reason,
        "interfaces": interfaces,
    })
}
