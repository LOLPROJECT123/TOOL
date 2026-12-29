//! Skill import gate (#41): the owner imports a skill (a folder with
//! `SKILL.md`, the Agent Skills / Gemini Skills format) from a local git
//! repository at an exact commit. It is license-checked and statically
//! scanned, the owner approves the exact text, versions can be rolled back,
//! and an approved skill can be turned on for one chat.
//!
//! The gateway never runs anything from a skill and never fetches one from
//! the network. The scan is a filter, not proof that a skill is safe: the
//! owner reading the text is the real check.
//!
//! * `source.rs`: reads git objects at the pinned commit, never the working
//!   tree.
//! * `scan.rs`: license gate and static findings.
//! * `store.rs`: SQLite versions, approvals, lockfile, per-chat switch.
//! * `prompt.rs`: puts approved skills into the owner's chat requests.
//!
//! Every route is owner only; identity comes from the principal.

#[cfg(test)]
mod eval_tests;
pub mod prompt;
pub mod scan;
pub mod source;
pub mod store;
#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::principal::{json_error, OwnerOnly, Principal};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

/// There is no skill eval yet (#42), so no score or verdict is ever shown.
/// The benchmark runs that used a version are listed as they were measured.
pub const EVAL_STATUS: &str = "not evaluated";

/// Why a request was refused.
#[derive(Debug)]
pub enum Refusal {
    Bad(String),
    NotFound(String),
    Conflict(String),
    Internal(String),
}

impl Refusal {
    pub fn message(&self) -> &str {
        match self {
            Refusal::Bad(m) | Refusal::NotFound(m) | Refusal::Conflict(m) | Refusal::Internal(m) => m,
        }
    }
    fn status(&self) -> StatusCode {
        match self {
            Refusal::Bad(_) => StatusCode::BAD_REQUEST,
            Refusal::NotFound(_) => StatusCode::NOT_FOUND,
            Refusal::Conflict(_) => StatusCode::CONFLICT,
            Refusal::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<anyhow::Error> for Refusal {
    fn from(e: anyhow::Error) -> Self {
        Refusal::Internal(e.to_string())
    }
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        Refusal::Internal(e.to_string())
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/skill-packs", get(list_handler))
        .route("/skill-packs/import", post(import_handler))
        .route("/skill-packs/versions/{id}", get(version_handler))
        .route("/skill-packs/versions/{id}/decide", post(decide_handler))
        .route("/skill-packs/versions/{id}/benchmark-runs", get(runs_handler))
        .route("/skill-packs/by-name/{name}/activate", post(activate_handler))
        .route("/skill-packs/by-name/{name}/disable", post(disable_handler))
        .route("/skill-packs/lock", get(lock_handler))
        .route("/skill-packs/lock/check", post(lock_check_handler))
        .route("/skill-packs/session/{session_id}", get(session_get_handler).put(session_put_handler))
}

/// One audit row: names, hashes and outcome only, never file text.
fn audit(state: &AppState, session_id: &str, p: &Principal, action: &str, what: Value, result: &Result<(), &str>) {
    let actor = p.label();
    let (outcome, reason) = match result {
        Ok(()) => ("ok", ""),
        Err(e) => ("refused", *e),
    };
    if let Err(e) = state.db.record_audit(
        session_id,
        &actor,
        action,
        &what.to_string(),
        "none",
        None,
        Some(&actor),
        outcome,
        reason,
    ) {
        tracing::warn!(error = %e, "could not write the skill audit row");
    }
}

/// Audit id for changes that belong to no chat.
const NO_CHAT: &str = "skill_packs";

fn respond<T: serde::Serialize>(r: Result<T, Refusal>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => json_error(e.status(), e.message()),
    }
}

fn outcome<T>(r: &Result<T, Refusal>) -> Result<(), &str> {
    match r {
        Ok(_) => Ok(()),
        Err(e) => Err(e.message()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportReq {
    repo_path: String,
    commit: String,
    path: String,
    #[serde(default)]
    own_work: bool,
    expected_content_sha256: Option<String>,
}

fn import(state: &AppState, req: &ImportReq, actor: &str) -> Result<store::Imported, Refusal> {
    let workspace = state.config.data_dir.join("workspace");
    let snap = source::read(&workspace, &req.repo_path, &req.commit, &req.path)?;
    let content_sha256 = store::content_sha256(snap.files.iter().map(|f| (f.path.as_str(), f.body.as_str())));
    if req.expected_content_sha256.as_deref().is_some_and(|e| e != content_sha256) {
        return Err(Refusal::Conflict(
            "The skill at this commit does not match the expected content hash. Nothing was stored.".into(),
        ));
    }
    let mut report = scan::scan(&snap.files, &snap.front, req.own_work);
    scan::warn_unused_licenses(&mut report, &snap.unused_licenses);
    store::import(&state.db, &snap, report, content_sha256, actor)
}

async fn import_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Json(req): Json<ImportReq>) -> Response {
    let actor = p.label();
    let st = state.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let r = import(&st, &req, &actor);
        (r, req.commit)
    })
    .await;
    let (result, commit) = match joined {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let what = match &result {
        Ok(i) => json!({ "name": i.name, "commit": commit, "content_sha256": i.content_sha256, "version_id": i.version_id }),
        // Only a well-formed commit id is echoed into the log.
        Err(_) => json!({ "commit": if source::is_commit_id(&commit) { commit.as_str() } else { "(not a commit id)" } }),
    };
    audit(&state, NO_CHAT, &p, "skill_pack.import", what, &outcome(&result));
    respond(result)
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    respond(store::list(&state.db).map(|skills| json!({ "skills": skills, "eval_status": EVAL_STATUS })))
}

async fn version_handler(_o: OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(store::detail(&state.db, &id))
}

/// The benchmark runs that sent exactly this version's text. Reads the
/// database only; starts and changes nothing.
async fn runs_handler(_o: OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let db = state.db.clone();
    let result = tokio::task::spawn_blocking(move || {
        let version = store::detail(&db, &id)?;
        let name = version["name"].as_str().unwrap_or_default();
        let sha = version["content_sha256"].as_str().unwrap_or_default();
        crate::benchmark::routes::runs_using_skill(&db, name, &id, sha).map_err(Refusal::from)
    })
    .await
    .unwrap_or_else(|e| Err(Refusal::Internal(e.to_string())));
    respond(result)
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Reject,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideReq {
    decision: Decision,
    content_sha256: String,
    findings_sha256: String,
}

async fn decide_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<DecideReq>,
) -> Response {
    let approve = matches!(req.decision, Decision::Approve);
    let result = store::decide(&state.db, &id, approve, &req.content_sha256, &req.findings_sha256, &p.label());
    let what = match &result {
        Ok(d) => json!({ "name": d.name, "version_id": id, "content_sha256": d.content_sha256, "state": d.state }),
        Err(_) => json!({ "version_id": id, "approve": approve }),
    };
    audit(&state, NO_CHAT, &p, "skill_pack.decide", what, &outcome(&result));
    respond(result)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivateReq {
    version_id: String,
}

async fn activate_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<ActivateReq>,
) -> Response {
    // Reading, hashing and scanning happen off the async threads.
    let (db, n, id) = (state.db.clone(), name.clone(), req.version_id.clone());
    let result = tokio::task::spawn_blocking(move || store::activate(&db, &n, &id))
        .await
        .unwrap_or_else(|e| Err(Refusal::Internal(e.to_string())));
    let what = json!({ "name": name, "version_id": req.version_id, "content_sha256": result.as_ref().ok() });
    audit(&state, NO_CHAT, &p, "skill_pack.activate", what, &outcome(&result));
    respond(result.map(|_| json!({ "name": name, "active_version_id": req.version_id })))
}

async fn disable_handler(OwnerOnly(p): OwnerOnly, State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let result = store::disable(&state.db, &name);
    audit(&state, NO_CHAT, &p, "skill_pack.disable", json!({ "name": name }), &outcome(&result));
    respond(result.map(|_| json!({ "name": name, "active_version_id": Value::Null })))
}

async fn lock_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    respond(store::lock(&state.db))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LockCheckReq {
    lock: store::Lockfile,
}

async fn lock_check_handler(_o: OwnerOnly, State(state): State<AppState>, Json(req): Json<LockCheckReq>) -> Response {
    respond(store::check_lock(&state.db, &req.lock))
}

/// Each skill's switch for one chat. `last_result` is what happened when the
/// last message was prepared: `used` means the skill was included then, even
/// if that message was afterwards refused (for example by a spending cap).
async fn session_get_handler(_o: OwnerOnly, State(state): State<AppState>, Path(session_id): Path<String>) -> Response {
    respond(store::session_skills(&state.db, &session_id).map(|s| json!({ "skills": s })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionReq {
    name: String,
    on: bool,
}

async fn session_put_handler(
    OwnerOnly(p): OwnerOnly,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(req): Json<SessionReq>,
) -> Response {
    let result = store::set_session(&state.db, &session_id, &req.name, req.on);
    let what = json!({ "name": req.name, "on": req.on });
    audit(&state, &session_id, &p, "skill_pack.session", what, &outcome(&result));
    respond(result.and_then(|_| store::session_skills(&state.db, &session_id)).map(|s| json!({ "skills": s })))
}
