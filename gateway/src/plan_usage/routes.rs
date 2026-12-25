//! Owner-only routes. Agent and phone tokens are refused by their route
//! allowlists and, again, by `OwnerOnly`.

use super::forward::{COMMAND, DATA_DIR_FLAG};
use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{Local, Utc};
use serde::Deserialize;
use serde_json::{json, Value as Body};
use std::path::{Path, PathBuf};

const PATH: &str = "/plan-usage";

pub fn routes() -> Router<AppState> {
    Router::new().route(PATH, get(show).put(set))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    enabled: bool,
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// A word of the command line as the shell takes it literally.
fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/_.:~-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Forward slashes: on Windows the shell Claude Code uses eats backslashes.
fn shown_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.strip_prefix(r"\\?\").unwrap_or(&text).replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The command for the status line. The data folder is named only when it is
/// not the usual one.
pub(super) fn command(program: &Path, data: &Path, usual: Option<PathBuf>) -> String {
    let mut line = format!("{} {COMMAND}", quoted(&shown_path(program)));
    if usual.map(|u| u.join("harness")).as_deref() != Some(data) {
        line.push_str(&format!(" {DATA_DIR_FLAG} {}", quoted(&shown_path(data))));
    }
    line
}

/// Whether a program runs out of a mounted AppImage, so that it is somewhere
/// else at each start.
pub(super) fn mounted(running: &Path) -> bool {
    running.components().any(|c| c.as_os_str().to_string_lossy().starts_with(".mount_"))
}

/// What the owner has to know about the shown line.
pub(super) fn notes(line: &str, windows: bool, moves: bool) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if windows && line.starts_with('\'') {
        notes.push("Without Git Bash, Claude Code runs this with PowerShell: put `& ` in front of a path with a space.");
    }
    if moves {
        notes.push("This path is inside an AppImage and changes at each start, so the line stops working after a restart.");
    }
    notes
}

/// What the owner adds to Claude Code's settings. TOOL only shows it.
fn setup(data: &Path) -> Body {
    let Ok(program) = std::env::current_exe() else { return Body::Null };
    let line = command(&program, data, dirs::data_local_dir());
    let block = json!({ "statusLine": { "type": "command", "command": line } });
    json!({
        "settings_file": "~/.claude/settings.json",
        "block": serde_json::to_string_pretty(&block).unwrap_or_default(),
        "own_script_line": format!("printf '%s' \"$input\" | {line}"),
        "notes": notes(&line, cfg!(windows), mounted(&program)),
        "terms": [
            "https://code.claude.com/docs/en/statusline",
            "https://code.claude.com/docs/en/legal-and-compliance",
        ],
    })
}

/// The answer, read off the async threads.
async fn answer(data: PathBuf) -> Response {
    let read = tokio::task::spawn_blocking(move || {
        let mut body = super::status(&data, &Local, Utc::now().timestamp());
        body["setup"] = if data.is_absolute() { setup(&data) } else { Body::Null };
        body
    });
    match read.await {
        Ok(body) => Json(body).into_response(),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the plan report."),
    }
}

async fn show(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    answer(state.config.data_dir.clone()).await
}

async fn set(OwnerOnly(owner): OwnerOnly, State(state): State<AppState>, Json(setting): Json<Setting>) -> Response {
    let data = state.config.data_dir.clone();
    if setting.enabled && !data.is_absolute() {
        return fail(StatusCode::CONFLICT, "TOOL has no data folder of its own here, so this cannot be turned on.");
    }
    let (folder, on) = (data.clone(), setting.enabled);
    let changed = tokio::task::spawn_blocking(move || super::set_enabled(&folder, on)).await;
    if !matches!(changed, Ok(Ok(()))) {
        tracing::warn!("plan usage: the switch could not be changed");
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not change the setting.");
    }
    let actor = owner.label();
    let action = if on { "turn_on" } else { "turn_off" };
    let what = json!({ "source": "claude_code", "action": action }).to_string();
    if let Err(e) = state.db.record_audit("plan_usage", &actor, "plan_usage", &what, "n/a", None, Some(&actor), "ok", "") {
        tracing::warn!(error = %e, "plan usage: could not write the audit log");
    }
    answer(data).await
}
