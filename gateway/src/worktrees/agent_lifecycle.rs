//! One git worktree per agent token, and advisory device claims (#32).
//!
//! Identity is the #99 agent token: the server derives the principal from
//! the bearer token, never from the body. There is no second credential.
//! The owner forks a worktree for an agent principal; from then on that
//! agent's tool calls (`/api/tools/call`, `/api/sandbox/exec`) run with the
//! worktree as their workspace instead of `<data_dir>/workspace`.
//!
//! Stated plainly:
//! - A fork is a separate checkout so parallel agents do not overwrite each
//!   other's files. It is not a security boundary of its own: confinement
//!   comes from the workspace path checks and the OS sandbox, which are now
//!   pointed at the fork. An agent WITHOUT a fork still works in the main
//!   workspace, which contains `.harness-worktrees/` (every fork).
//! - `git commit` inside the sandbox most likely fails: the fork's git data
//!   lives in `<workspace>/.git/worktrees/<id>`, outside the fork. Untested.
//! - Device claims are advisory: nothing stops a program from using a GPU or
//!   simulator it has not claimed. They only stop two agents that both ask.
//! - Leases and claims are stored in the database and survive a restart.

use crate::db::Database;
use crate::principal::{json_error, OwnerOnly, Principal};
use anyhow::Result;
use axum::{
    extract::{Path as AxPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};

const ROOT_DIR: &str = ".harness-worktrees";
/// Device claims last 5 minutes by default, at most 1 hour.
pub const CLAIM_DEFAULT_TTL_SECS: i64 = 300;
pub const CLAIM_MAX_TTL_SECS: i64 = 3600;

/// Called from `Database::migrate`.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        -- One worktree per agent principal (#32).
        CREATE TABLE IF NOT EXISTS agent_worktrees (
            principal_id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL UNIQUE,
            path TEXT NOT NULL,
            branch TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        -- Advisory exclusive device claims (#32).
        CREATE TABLE IF NOT EXISTS device_claims (
            device_id TEXT PRIMARY KEY,
            principal_id TEXT NOT NULL,
            claimed_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        "#,
    )
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AgentWorktree {
    pub principal_id: String,
    pub task_id: String,
    pub path: String,
    pub branch: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DeviceClaim {
    pub device_id: String,
    pub principal_id: String,
    pub claimed_at: i64,
    pub expires_at: i64,
}

/// Errors the HTTP layer maps to a status.
#[derive(Debug)]
pub enum LeaseError {
    NotFound(String),
    Conflict(String),
    Forbidden(String),
    Bad(String),
    Internal(String),
}

impl LeaseError {
    fn into_response(self) -> Response {
        match self {
            LeaseError::NotFound(m) => json_error(StatusCode::NOT_FOUND, &m),
            LeaseError::Conflict(m) => json_error(StatusCode::CONFLICT, &m),
            LeaseError::Forbidden(m) => json_error(StatusCode::FORBIDDEN, &m),
            LeaseError::Bad(m) => json_error(StatusCode::BAD_REQUEST, &m),
            LeaseError::Internal(m) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &m),
        }
    }
}

impl From<anyhow::Error> for LeaseError {
    fn from(e: anyhow::Error) -> Self {
        LeaseError::Internal(e.to_string())
    }
}

fn now_unix() -> i64 {
    Utc::now().timestamp()
}

/// True for symlinks and (on Windows) junctions and other name-surrogate
/// reparse points, which Rust reports as symlinks.
fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.file_type().is_symlink()).unwrap_or(false)
}

/// The workspace must itself be a git repository (a real `.git` directory,
/// so git does not discover a parent repository), and the worktree root
/// must not be a link that leads elsewhere.
fn check_workspace(ws: &Path) -> Result<(), LeaseError> {
    let dotgit = ws.join(".git");
    match std::fs::symlink_metadata(&dotgit) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
        _ => {
            return Err(LeaseError::Conflict(
                "The workspace is not a git repository of its own (no .git folder in it), so no worktree was made. Run `git init` in the workspace first.".into(),
            ))
        }
    }
    let root = ws.join(ROOT_DIR);
    if is_link(&root) {
        return Err(LeaseError::Conflict(format!(
            "{} in the workspace is a link to another folder, so no worktree was made. Remove the link first.",
            ROOT_DIR
        )));
    }
    if root.exists() {
        let ok = match (std::fs::canonicalize(&root), std::fs::canonicalize(ws)) {
            (Ok(r), Ok(w)) => r == w.join(ROOT_DIR),
            _ => false,
        };
        if !ok {
            return Err(LeaseError::Conflict(format!("{} does not resolve inside the workspace. No worktree was made.", ROOT_DIR)));
        }
    }
    Ok(())
}

/// Active (not revoked, not expired) agent principal: (agent_id, session_id).
fn active_agent(db: &Database, principal_id: &str) -> Result<Option<(String, String)>> {
    let now = now_unix();
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT agent_id, session_id FROM principals
             WHERE id = ?1 AND kind = 'agent' AND revoked_at IS NULL AND expires_at > ?2",
            params![principal_id, now],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .and_then(|(a, s)| Some((a?, s?))))
    })
}

fn row_for(db: &Database, principal_id: &str) -> Result<Option<AgentWorktree>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT principal_id, task_id, path, branch, created_at FROM agent_worktrees WHERE principal_id = ?1",
            params![principal_id],
            |r| {
                Ok(AgentWorktree {
                    principal_id: r.get(0)?,
                    task_id: r.get(1)?,
                    path: r.get(2)?,
                    branch: r.get(3)?,
                    created_at: r.get(4)?,
                })
            },
        )
        .optional()?)
    })
}

pub fn list_worktrees(db: &Database) -> Result<Vec<AgentWorktree>> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT principal_id, task_id, path, branch, created_at FROM agent_worktrees ORDER BY created_at DESC")?;
        let rows = st
            .query_map([], |r| {
                Ok(AgentWorktree {
                    principal_id: r.get(0)?,
                    task_id: r.get(1)?,
                    path: r.get(2)?,
                    branch: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// `agent-<agent_id>-<first 8 of the principal id>`, so two tokens for
/// the same agent get separate worktrees.
fn derive_task_id(agent_id: &str, principal_id: &str) -> Result<String> {
    let agent: String = agent_id.chars().take(40).collect();
    let pid: String = principal_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    crate::worktrees::sanitize_task_id(&format!("agent-{}-{}", agent, pid))
}

/// Fork a worktree for an active agent principal. Agent and session come
/// from the principal's row, never from the request.
pub fn fork(db: &Database, ws: &Path, principal_id: &str, base_ref: Option<&str>) -> Result<AgentWorktree, LeaseError> {
    let (agent_id, _session_id) = active_agent(db, principal_id)?.ok_or_else(|| {
        LeaseError::NotFound("No active agent token has this principal_id (it may be revoked or expired). No worktree was made.".into())
    })?;
    if let Some(b) = base_ref {
        if b.is_empty() || b.starts_with('-') || b.len() > 200 || b.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(LeaseError::Bad("base_ref must be a branch, tag or commit name that does not start with '-'. No worktree was made.".into()));
        }
    }
    check_workspace(ws)?;
    if row_for(db, principal_id)?.is_some() {
        return Err(LeaseError::Conflict("This agent already has a worktree. Delete it first to make a new one.".into()));
    }
    let task_id = derive_task_id(&agent_id, principal_id)?;
    let info = crate::worktrees::create_worktree(ws, &task_id, base_ref)
        .map_err(|e| LeaseError::Conflict(format!("The worktree could not be made: {}", e)))?;
    let row = AgentWorktree {
        principal_id: principal_id.to_string(),
        task_id: info.task_id.clone(),
        path: info.path.clone(),
        branch: info.branch.clone(),
        created_at: now_unix(),
    };
    let inserted = db.with_conn(|c| {
        c.execute(
            "INSERT INTO agent_worktrees (principal_id, task_id, path, branch, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![row.principal_id, row.task_id, row.path, row.branch, row.created_at],
        )?;
        Ok(())
    });
    if let Err(e) = inserted {
        // Do not leave an untracked checkout behind.
        let _ = crate::worktrees::remove_worktree(ws, &info.task_id, true);
        return Err(LeaseError::Conflict(format!("The worktree could not be recorded and was removed again: {}", e)));
    }
    Ok(row)
}

/// The folder an agent's tools must run in: `Ok(None)` if it has no
/// worktree, `Err` if it has one that is missing or has been tampered with.
/// Never falls back to the main workspace when a worktree is recorded.
pub fn lease_path(db: &Database, ws: &Path, principal_id: &str) -> Result<Option<PathBuf>, LeaseError> {
    let Some(row) = row_for(db, principal_id)? else {
        return Ok(None);
    };
    let broken = |why: &str| {
        LeaseError::Conflict(format!(
            "This agent's worktree {} Nothing was run. Ask the owner to delete and re-create it.",
            why
        ))
    };
    let root = ws.join(ROOT_DIR);
    let path = root.join(&row.task_id);
    if Path::new(&row.path) != path {
        return Err(broken("is recorded at an unexpected place."));
    }
    if is_link(&root) || is_link(&path) {
        return Err(broken("goes through a link."));
    }
    let canon_ws = std::fs::canonicalize(ws).map_err(|_| broken("has no workspace."))?;
    let canon_path = std::fs::canonicalize(&path).map_err(|_| broken("is missing."))?;
    if canon_path.parent() != Some(canon_ws.join(ROOT_DIR).as_path()) || !canon_path.is_dir() {
        return Err(broken("is outside the workspace's worktree folder."));
    }
    // `.git` must be the file git writes for a linked worktree, pointing
    // into this workspace's own `.git/worktrees/`.
    let dotgit = path.join(".git");
    let meta = std::fs::symlink_metadata(&dotgit).map_err(|_| broken("has no .git file."))?;
    if !meta.is_file() {
        return Err(broken("has a .git that is not a file."));
    }
    let text = std::fs::read_to_string(&dotgit).map_err(|_| broken("has an unreadable .git file."))?;
    let target = text.trim().strip_prefix("gitdir:").map(str::trim).ok_or_else(|| broken("has a .git file in an unknown format."))?;
    let target = Path::new(target);
    let target = if target.is_absolute() { target.to_path_buf() } else { path.join(target) };
    let canon_target = std::fs::canonicalize(&target).map_err(|_| broken("points at git data that is missing."))?;
    if canon_target.parent() != Some(canon_ws.join(".git").join("worktrees").as_path()) {
        return Err(broken("points at git data outside this workspace."));
    }
    Ok(Some(path))
}

/// Workspace for a tool call: the owner and agents without a worktree use
/// `ws`; an agent with a worktree uses it. A broken worktree is an error
/// response, never a silent fallback.
pub fn exec_workspace(db: &Database, ws: &Path, principal: &Principal) -> Result<PathBuf, Response> {
    match principal {
        Principal::Owner(_) => Ok(ws.to_path_buf()),
        Principal::Agent(a) => match lease_path(db, ws, &a.id) {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Ok(ws.to_path_buf()),
            Err(e) => Err(e.into_response()),
        },
    }
}

/// Remove a worktree by task id and forget it. The row is deleted only when
/// git removed the worktree.
pub fn cleanup(db: &Database, ws: &Path, task_id: &str, force: bool) -> Result<AgentWorktree, LeaseError> {
    let row = db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT principal_id, task_id, path, branch, created_at FROM agent_worktrees WHERE task_id = ?1",
                params![task_id],
                |r| {
                    Ok(AgentWorktree {
                        principal_id: r.get(0)?,
                        task_id: r.get(1)?,
                        path: r.get(2)?,
                        branch: r.get(3)?,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
        })?
        .ok_or_else(|| LeaseError::NotFound("No agent worktree has this task id.".into()))?;
    crate::worktrees::remove_worktree(ws, &row.task_id, force).map_err(|e| {
        LeaseError::Conflict(format!(
            "The worktree was not removed (it is still recorded): {}. If it has changes you want to drop, delete it with ?force=true.",
            e
        ))
    })?;
    db.with_conn(|c| {
        c.execute("DELETE FROM agent_worktrees WHERE task_id = ?1", params![row.task_id])?;
        Ok(())
    })?;
    Ok(row)
}

fn valid_device(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// Claim a device for `principal_id`: one conditional upsert, so two
/// agents racing for a free device cannot both win. The holder may renew.
pub fn claim_device(db: &Database, device_id: &str, principal_id: &str, ttl_secs: i64, now: i64) -> Result<DeviceClaim, LeaseError> {
    if !valid_device(device_id) {
        return Err(LeaseError::Bad("device_id must be 1-128 characters: letters, digits, '-', '_', '.', ':'.".into()));
    }
    let expires_at = now + ttl_secs.clamp(10, CLAIM_MAX_TTL_SECS);
    let changed = db.with_conn(|c| {
        Ok(c.execute(
            "INSERT INTO device_claims (device_id, principal_id, claimed_at, expires_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(device_id) DO UPDATE SET
                principal_id = excluded.principal_id, claimed_at = excluded.claimed_at, expires_at = excluded.expires_at
             WHERE device_claims.expires_at <= ?3 OR device_claims.principal_id = ?2",
            params![device_id, principal_id, now, expires_at],
        )?)
    })?;
    if changed != 1 {
        return Err(LeaseError::Conflict(format!("'{}' is claimed by another agent. Try again after its claim expires.", device_id)));
    }
    Ok(DeviceClaim { device_id: device_id.into(), principal_id: principal_id.into(), claimed_at: now, expires_at })
}

/// Release a claim. Only the principal that holds it can.
pub fn release_device(db: &Database, device_id: &str, principal_id: &str) -> Result<(), LeaseError> {
    let removed = db.with_conn(|c| {
        Ok(c.execute("DELETE FROM device_claims WHERE device_id = ?1 AND principal_id = ?2", params![device_id, principal_id])?)
    })?;
    if removed == 1 {
        return Ok(());
    }
    let exists = db.with_conn(|c| {
        Ok(c.query_row("SELECT 1 FROM device_claims WHERE device_id = ?1", params![device_id], |_| Ok(())).optional()?.is_some())
    })?;
    if exists {
        Err(LeaseError::Forbidden("Another agent holds this claim; only it can release it.".into()))
    } else {
        Err(LeaseError::NotFound("No claim on this device.".into()))
    }
}

pub fn list_claims(db: &Database, now: i64) -> Result<Vec<DeviceClaim>> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT device_id, principal_id, claimed_at, expires_at FROM device_claims WHERE expires_at > ?1 ORDER BY device_id")?;
        let rows = st
            .query_map(params![now], |r| {
                Ok(DeviceClaim { device_id: r.get(0)?, principal_id: r.get(1)?, claimed_at: r.get(2)?, expires_at: r.get(3)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

// ---------------------------------------------------------------------------
// Routes (nested under /api)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/worktrees/agents", get(list_handler))
        .route("/worktrees/agents/fork", post(fork_handler))
        .route("/worktrees/agents/{task_id}", delete(delete_handler))
        .route("/worktrees/agents/claim-device", post(claim_handler))
        .route("/worktrees/agents/release-device", post(release_handler))
}

fn workspace(state: &crate::api::AppState) -> PathBuf {
    state.config.data_dir.join("workspace")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkReq {
    principal_id: String,
    base_ref: Option<String>,
}

async fn fork_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>, Json(req): Json<ForkReq>) -> Response {
    let ws = workspace(&state);
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || fork(&db, &ws, &req.principal_id, req.base_ref.as_deref())).await;
    match res {
        Ok(Ok(row)) => (
            StatusCode::CREATED,
            Json(json!({
                "worktree": row,
                "note": "This agent's tool calls now run in this worktree instead of the main workspace. It is a separate checkout, not a security boundary of its own.",
            })),
        )
            .into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn list_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>) -> Response {
    match (list_worktrees(&state.db), list_claims(&state.db, now_unix())) {
        (Ok(w), Ok(c)) => Json(json!({
            "worktrees": w,
            "device_claims": c,
            "note": "Device claims are advisory: they stop two agents that both ask, not a program that never asks.",
        }))
        .into_response(),
        (Err(e), _) | (_, Err(e)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteQuery {
    #[serde(default)]
    force: bool,
}

async fn delete_handler(
    _o: OwnerOnly,
    State(state): State<crate::api::AppState>,
    AxPath(task_id): AxPath<String>,
    Query(q): Query<DeleteQuery>,
) -> Response {
    let ws = workspace(&state);
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || cleanup(&db, &ws, &task_id, q.force)).await {
        Ok(Ok(row)) => Json(json!({ "removed": row })).into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimReq {
    device_id: String,
    ttl_secs: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseReq {
    device_id: String,
}

fn agent_id_of(p: &Principal) -> Result<String, Response> {
    p.as_agent()
        .map(|a| a.id.clone())
        .ok_or_else(|| json_error(StatusCode::BAD_REQUEST, "Device claims are made with an agent token. The owner can see them in GET /api/worktrees/agents."))
}

async fn claim_handler(p: Principal, State(state): State<crate::api::AppState>, Json(req): Json<ClaimReq>) -> Response {
    let id = match agent_id_of(&p) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match claim_device(&state.db, &req.device_id, &id, req.ttl_secs.unwrap_or(CLAIM_DEFAULT_TTL_SECS), now_unix()) {
        Ok(c) => Json(json!({ "claim": c, "note": "Advisory: other agents asking for this device are refused until it expires or you release it." })).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn release_handler(p: Principal, State(state): State<crate::api::AppState>, Json(req): Json<ReleaseReq>) -> Response {
    let id = match agent_id_of(&p) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match release_device(&state.db, &req.device_id, &id) {
        Ok(()) => Json(json!({ "released": req.device_id })).into_response(),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests;
