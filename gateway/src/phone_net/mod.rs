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

use crate::api::AppState;
use crate::principal::{peer_is_loopback, OwnerOnly};
use crate::runtime::phone_npu::{
    check_airplane_acceptance, evaluate_phone_npu_budget, BatteryState, ThermalState,
};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const DEFAULT_WINDOW_TOKENS: usize = 8192;
const MAX_WINDOW_TOKENS: usize = 10_000_000;
const MAX_PROVIDER_LEN: usize = 64;

pub fn routes() -> Router<AppState> {
    let routes = Router::new()
        .route("/phone-access/networks", get(networks))
        .route("/phone-access/npu-budget", get(npu_budget))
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NpuBudgetQuery {
    thermal: Option<String>,
    battery_percent: Option<u8>,
    charging: Option<bool>,
    requested_window_tokens: Option<usize>,
    airplane_mode: Option<bool>,
    allow_cloud_fallback: Option<bool>,
    provider: Option<String>,
}

fn parse_thermal_state(raw: &str) -> Result<ThermalState, String> {
    let value = raw.trim().to_ascii_lowercase();
    match value.as_str() {
        "nominal" => Ok(ThermalState::Nominal),
        "fair" => Ok(ThermalState::Fair),
        "serious" => Ok(ThermalState::Serious),
        "critical" => Ok(ThermalState::Critical),
        _ => Err(
            "Invalid thermal state. Expected one of: nominal, fair, serious, critical.".into(),
        ),
    }
}

fn bad_request(error: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error.into() })),
    )
        .into_response()
}

async fn npu_budget(
    State(state): State<AppState>,
    _owner: OwnerOnly,
    request: axum::extract::Request,
) -> Response {
    if !peer_is_loopback(&request) {
        let error = "The phone NPU budget is shown only on the computer running TOOL.";
        return (StatusCode::FORBIDDEN, Json(json!({ "error": error }))).into_response();
    }
    let Query(q) = match Query::<NpuBudgetQuery>::try_from_uri(request.uri()) {
        Ok(q) => q,
        Err(_) => return bad_request("Invalid NPU budget query parameters."),
    };
    // TOOL reads no phone's battery or temperature, so none is assumed.
    let (Some(thermal), Some(percent), Some(charging)) =
        (q.thermal.as_deref(), q.battery_percent, q.charging)
    else {
        return bad_request(
            "thermal, battery_percent and charging are needed: TOOL doesn't read them from a phone.",
        );
    };
    let thermal = match parse_thermal_state(thermal) {
        Ok(t) => t,
        Err(err) => return bad_request(err),
    };
    if percent > 100 {
        return bad_request("battery_percent must be between 0 and 100.");
    }
    let requested_window_tokens = q.requested_window_tokens.unwrap_or(DEFAULT_WINDOW_TOKENS);
    if requested_window_tokens == 0 || requested_window_tokens > MAX_WINDOW_TOKENS {
        return bad_request("requested_window_tokens must be between 1 and 10000000.");
    }
    let provider = match q.provider.as_deref() {
        Some(raw) => {
            if raw
                .chars()
                .any(|c| c.is_control() || crate::pr_feedback::classify::is_hidden(c))
            {
                return bad_request("provider contains invalid control or hidden characters.");
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_PROVIDER_LEN {
                return bad_request("provider must be between 1 and 64 bytes.");
            }
            Some(trimmed)
        }
        None => None,
    };

    let gateway_local_only = crate::privacy::local_only_locked(&state.db);
    let effective_allow_cloud = q.allow_cloud_fallback.unwrap_or(false) && !gateway_local_only;
    let effective_airplane =
        q.airplane_mode.unwrap_or(false) || crate::privacy::airplane_on(&state.db);

    let decision = match evaluate_phone_npu_budget(
        thermal,
        BatteryState { percent, charging },
        requested_window_tokens,
        effective_airplane,
        effective_allow_cloud,
    ) {
        Ok(d) => d,
        Err(err) => return bad_request(err.to_string()),
    };

    let provider_check = provider.map(|provider| {
        let res = check_airplane_acceptance(&decision, provider);
        json!({
            "provider": provider,
            "accepted": res.is_ok(),
            "reason": res.err(),
        })
    });

    Json(json!({
        "read_only": true,
        "gateway_local_only": gateway_local_only,
        "inputs": {
            "source": "request",
            "measured": false,
            "thermal": thermal,
            "battery_percent": percent,
            "charging": charging,
            "requested_window_tokens": requested_window_tokens,
        },
        "decision": decision,
        "provider_check": provider_check,
    }))
    .into_response()
}
