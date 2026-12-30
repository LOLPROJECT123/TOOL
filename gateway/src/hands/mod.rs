//! Computer control: the rules, ahead of any code that reads a screen or sends
//! input. Nothing here can read or control anything; the one address says so.

// Nothing outside the tests starts a session until a route does.
#![cfg_attr(not(test), allow(dead_code))]

mod never;
mod rules;
mod types;

// The session and its gate, and what they need from the computer.
mod desk;
mod gate;
mod record_db;
mod run;
mod session;
mod sign;
mod state;
mod trace_report;
mod watch;

// Cards and the owner's yes or no.
mod cards;

// The running program's one session and the thread that runs it.
mod host;

/// Called as the program ends: ends a session that runs, and never waits
/// without a limit.
pub fn shutdown() {
    host::shutdown();
}

#[cfg(test)]
mod answer_tests;
#[cfg(test)]
mod cards_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod record_db_tests;
#[cfg(test)]
mod rig;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tick_tests;
#[cfg(test)]
mod trace_report_tests;

#[cfg(test)]
mod http_tests;
#[cfg(test)]
mod never_tests;
#[cfg(test)]
mod rules_tests;
#[cfg(test)]
mod samples;
#[cfg(test)]
mod types_tests;

use crate::principal::OwnerOnly;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

const NOT_BUILT: &str = "Computer control is not built into this version yet.";

pub fn routes() -> Router<crate::api::AppState> {
    Router::new().route("/hands/status", get(status))
}

async fn status(_owner: OwnerOnly) -> Json<Value> {
    Json(json!({ "available": false, "state": "off", "why": NOT_BUILT }))
}
