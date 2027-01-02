//! An agent says it is working on a file (#33), and other agents' file tools
//! leave that file alone until the time is up.
//!
//! A claim is kept under the file's one name (`seen_files::file_key` of the
//! path as the file tools reach it), and its holder is a chat and an agent
//! name, as the file tools know who asks. It holds while its time runs and
//! while the token that made it, and every token above that one, works; this
//! is looked at when the claim is used. Claims are in memory only: after a
//! restart there are none.
//!
//! Only agents are held back (see `sandbox/seen_files.rs` for where). A claim
//! gives no right to write and is no approval.

#[cfg(test)]
#[path = "file_claims_tests.rs"]
mod tests;

use crate::agents::team;
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{chain_state, json_error, ChainState, OwnerOnly, Principal};
use crate::sandbox::{git_guard, redact_persisted, seen_files};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard};

pub const DEFAULT_MINUTES: i64 = 10;
pub const MAX_MINUTES: i64 = 30;
/// Claims one agent of a chat holds at once.
pub const MAX_PER_HOLDER: usize = 20;
/// Claims held by all agents together.
pub const MAX_ALL: usize = 2000;

const BAD_BODY: &str = "Send {\"path\":\"<file>\"} and, for a claim, optionally \"minutes\". Nothing else.";
const BAD_MINUTES: &str = "minutes must be 1 to 30.";
const NO_COPY: &str = "Your own copy of the project cannot be used, so nothing was claimed.";

type E = (StatusCode, String);

/// Who a claim is made by: everything comes from the sign-in.
#[derive(Debug, Clone)]
struct Holder {
    session_id: String,
    /// `agent:<name>`, as the file tools name the caller.
    actor: String,
    name: String,
    /// The token and every token above it.
    chain: Vec<String>,
}

#[derive(Debug, Clone)]
struct Claim {
    id: String,
    holder: Holder,
    /// The path inside the project.
    shown: String,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
}

impl Claim {
    fn is_of(&self, session_id: &str, actor: &str) -> bool {
        self.holder.session_id == session_id && self.holder.actor == actor
    }

    /// A database that cannot say leaves the claim standing until its time.
    fn holds(&self, db: &Database, now: DateTime<Utc>) -> bool {
        self.until > now && !matches!(chain_state(db, &self.holder.chain), Ok(ChainState::Revoked | ChainState::Expired))
    }

    /// The sentence another agent gets. The holder's name is said only inside
    /// its own chat.
    fn refusal(&self, asking_session: &str) -> String {
        let who = if self.holder.session_id == asking_session { format!(" ({})", self.holder.name) } else { String::new() };
        format!(
            "{} is claimed by another agent{who} until {}. Nothing was changed.",
            redact_persisted(&self.shown),
            self.until.format("%H:%M UTC")
        )
    }
}

/// Claims by file.
#[derive(Default)]
struct Registry(HashMap<String, Claim>);

impl Registry {
    /// Make or renew a claim; the answer is when it ends.
    fn claim(&mut self, db: &Database, file: String, holder: Holder, shown: String, minutes: i64, now: DateTime<Utc>) -> Result<DateTime<Utc>, E> {
        self.0.retain(|_, c| c.until > now);
        let mine = |c: &Claim| c.is_of(&holder.session_id, &holder.actor);
        let old = self.0.get(&file);
        if let Some(other) = old.filter(|c| !mine(c) && c.holds(db, now)) {
            return Err((StatusCode::CONFLICT, other.refusal(&holder.session_id)));
        }
        let renewed = old.filter(|c| mine(c)).map(|c| (c.id.clone(), c.since));
        if renewed.is_none() {
            let held = |r: &Registry| r.0.values().filter(|c| mine(c)).count();
            if held(self) >= MAX_PER_HOLDER || self.0.len() >= MAX_ALL {
                // Claims of tokens that have ended make room.
                self.0.retain(|_, c| c.holds(db, now));
            }
            let full = |why| Err((StatusCode::TOO_MANY_REQUESTS, why));
            if held(self) >= MAX_PER_HOLDER {
                return full(format!("You hold {MAX_PER_HOLDER} claims. Release one first."));
            }
            if self.0.len() >= MAX_ALL && !self.0.contains_key(&file) {
                return full(format!("{MAX_ALL} files are claimed. Try again later."));
            }
        }
        let (id, since) = renewed.unwrap_or_else(|| (format!("claim_{}", uuid::Uuid::new_v4().simple()), now));
        let until = now + chrono::Duration::minutes(minutes);
        self.0.insert(file, Claim { id, holder, shown, since, until });
        Ok(until)
    }

    /// Only the holder's own claim goes.
    fn release(&mut self, file: &str, session_id: &str, actor: &str, now: DateTime<Utc>) -> bool {
        let own = self.0.get(file).is_some_and(|c| c.until > now && c.is_of(session_id, actor));
        if own {
            self.0.remove(file);
        }
        own
    }

    fn refusal(&self, db: &Database, file: &str, session_id: &str, actor: &str, now: DateTime<Utc>) -> Option<String> {
        let claim = self.0.get(file).filter(|c| !c.is_of(session_id, actor))?;
        claim.holds(db, now).then(|| claim.refusal(session_id))
    }

    /// The claims that hold, by path.
    fn live(&self, db: &Database, now: DateTime<Utc>) -> Vec<&Claim> {
        let mut live: Vec<&Claim> = self.0.values().filter(|c| c.holds(db, now)).collect();
        live.sort_by(|a, b| a.shown.cmp(&b.shown));
        live
    }
}

static CLAIMS: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

fn claims() -> MutexGuard<'static, Registry> {
    CLAIMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why `actor` of this chat may not write `file` (a `seen_files::file_key`).
pub(crate) fn refusal(db: &Database, session_id: &str, actor: &str, file: &str) -> Option<String> {
    claims().refusal(db, file, session_id, actor, Utc::now())
}

/// A ten-minute claim made at `at`, by a token that has not ended.
#[cfg(test)]
pub(crate) fn hold_for_test(db: &Database, session_id: &str, name: &str, file: String, shown: String, at: DateTime<Utc>) {
    let holder = Holder { session_id: session_id.into(), actor: format!("agent:{name}"), name: name.into(), chain: Vec::new() };
    claims().claim(db, file, holder, shown, DEFAULT_MINUTES, at).unwrap();
}

/// The project folder this agent's tool calls work in.
fn workspace(state: &AppState, who: &Principal) -> Result<PathBuf, E> {
    let main = state.config.data_dir.join("workspace");
    let _ = std::fs::create_dir_all(&main);
    crate::worktrees::agent_lifecycle::exec_workspace(&state.db, &main, who).map_err(|refused| (refused.status(), NO_COPY.to_string()))
}

/// Who, what and which path; the log redacts it as it does a tool's.
fn audit(db: &Database, session_id: &str, actor: &str, line: &str, by: &str) {
    if let Err(e) = db.record_audit(session_id, actor, "file_claim", line, "none", None, None, "allowed", by) {
        tracing::warn!(error = %e, "The claim changed; the audit log could not be written.");
    }
}

pub(super) fn claim(state: &AppState, who: &Principal, path: &str, minutes: Option<i64>) -> Result<Value, E> {
    let agent = team::member(who)?;
    let minutes = minutes.unwrap_or(DEFAULT_MINUTES);
    if !(1..=MAX_MINUTES).contains(&minutes) {
        return Err((StatusCode::BAD_REQUEST, BAD_MINUTES.to_string()));
    }
    let ws = workspace(state, who)?;
    let holder = Holder {
        session_id: agent.session_id.clone(),
        actor: format!("agent:{}", agent.agent_id),
        name: agent.agent_id.clone(),
        chain: std::iter::once(&agent.id).chain(agent.lineage.ancestors.iter()).cloned().collect(),
    };
    let actor = holder.actor.clone();
    let (shown, until) = {
        // No file tool writes while the claim is made.
        let _turn = git_guard::turn();
        let (file, shown) = seen_files::claimable(&ws, path).map_err(|why| (StatusCode::BAD_REQUEST, why))?;
        let until = claims().claim(&state.db, file, holder, shown.clone(), minutes, Utc::now())?;
        (shown, until.to_rfc3339())
    };
    audit(&state.db, &agent.session_id, &actor, &format!("claim path={shown} until={until}"), "agent");
    Ok(json!({ "path": redact_persisted(&shown), "until": until }))
}

pub(super) fn release(state: &AppState, who: &Principal, path: &str) -> Result<Value, E> {
    let agent = team::member(who)?;
    let ws = workspace(state, who)?;
    let (file, shown) = seen_files::claimable(&ws, path).map_err(|why| (StatusCode::BAD_REQUEST, why))?;
    let actor = format!("agent:{}", agent.agent_id);
    let released = claims().release(&file, &agent.session_id, &actor, Utc::now());
    if released {
        audit(&state.db, &agent.session_id, &actor, &format!("release path={shown}"), "agent");
    }
    Ok(json!({ "released": released }))
}

/// The claims of the agents of the caller's chat, its own among them.
pub(super) fn list(state: &AppState, who: &Principal) -> Result<Value, E> {
    let agent = team::member(who)?;
    let actor = format!("agent:{}", agent.agent_id);
    let listed: Vec<Value> = claims()
        .live(&state.db, Utc::now())
        .into_iter()
        .filter(|c| c.holder.session_id == agent.session_id)
        .map(|c| {
            json!({ "path": redact_persisted(&c.shown), "until": c.until.to_rfc3339(),
                    "agent": c.holder.name, "you": c.holder.actor == actor })
        })
        .collect();
    Ok(json!({ "claims": listed }))
}

/// The owner's view: every claim that holds.
fn all(db: &Database) -> anyhow::Result<Value> {
    // Copied first: the chat titles are read without the registry held.
    let live: Vec<Claim> = claims().live(db, Utc::now()).into_iter().cloned().collect();
    db.with_conn(|c| {
        let mut shown = Vec::new();
        for claim in &live {
            let chat: Option<String> = c
                .query_row("SELECT title FROM sessions WHERE id = ?1", [&claim.holder.session_id], |r| r.get(0))
                .optional()?;
            shown.push(json!({
                "id": claim.id,
                "path": redact_persisted(&claim.shown),
                "agent": claim.holder.name,
                "session_id": claim.holder.session_id,
                "chat": chat,
                "since": claim.since.to_rfc3339(),
                "until": claim.until.to_rfc3339(),
            }));
        }
        Ok(json!({ "claims": shown }))
    })
}

/// The owner ends a claim, whoever holds it.
fn free(db: &Database, id: &str, by: &str) -> bool {
    let freed = {
        let mut claims = claims();
        let file = claims.0.iter().find(|(_, c)| c.id == id).map(|(file, _)| file.clone());
        file.and_then(|file| claims.0.remove(&file))
    };
    if let Some(claim) = &freed {
        audit(db, &claim.holder.session_id, by, &format!("freed path={} holder={}", claim.shown, claim.holder.actor), "owner");
    }
    freed.is_some()
}

fn answer(result: Result<Value, E>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err((status, said)) => json_error(status, &said),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimReq {
    path: String,
    minutes: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseReq {
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FreeReq {
    id: String,
}

fn body<T>(got: Result<Json<T>, JsonRejection>) -> Result<T, E> {
    got.map(|Json(v)| v).map_err(|_| (StatusCode::BAD_REQUEST, BAD_BODY.to_string()))
}

async fn claim_handler(who: Principal, State(state): State<AppState>, got: Result<Json<ClaimReq>, JsonRejection>) -> Response {
    // The permission first, whatever was sent.
    answer(team::member(&who).and_then(|_| body(got)).and_then(|req| claim(&state, &who, &req.path, req.minutes)))
}

async fn release_handler(who: Principal, State(state): State<AppState>, got: Result<Json<ReleaseReq>, JsonRejection>) -> Response {
    answer(team::member(&who).and_then(|_| body(got)).and_then(|req| release(&state, &who, &req.path)))
}

async fn list_handler(who: Principal, State(state): State<AppState>) -> Response {
    answer(list(&state, &who))
}

async fn all_handler(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    answer(all(&state.db).map_err(|e| team::unsaved("The claimed files could not be read.", e)))
}

async fn free_handler(OwnerOnly(owner): OwnerOnly, State(state): State<AppState>, got: Result<Json<FreeReq>, JsonRejection>) -> Response {
    answer(
        got.map(|Json(req)| json!({ "released": free(&state.db, &req.id, &owner.label()) }))
            .map_err(|_| (StatusCode::BAD_REQUEST, "Send {\"id\":\"...\"} and nothing else.".to_string())),
    )
}

/// Nested under /api. `all` and `free` are the owner's; the others are agents'.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/agents/claims", post(claim_handler).get(list_handler))
        .route("/agents/claims/release", post(release_handler))
        .route("/agents/claims/all", get(all_handler))
        .route("/agents/claims/free", post(free_handler))
}
