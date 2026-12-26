//! Attenuating delegation (#27): an agent token with `agents.delegate` can
//! make a helper token for itself, with at most its own power.
//!
//! Rules (each is a refusal, never a silent clamp):
//! - Capabilities: a subset of the parent's. `agents.delegate` only if the
//!   helper may delegate again (depth left after this step is above 0).
//! - Sandbox mode: at most the parent's ceiling.
//! - Expiry: no later than the parent's.
//! - Calls: if the parent or any ancestor has a call limit, the helper must
//!   ask for one, no larger than the smallest remaining budget in its chain.
//! - Depth: the parent's `depth_left` must be at least 1; the helper gets one
//!   less. Owner-issued agents get `max_depth` (default 0: cannot delegate).
//! - Session: always the parent's. agent_id: always server-made
//!   (`sub:<hex>`); owners cannot issue that prefix.
//! - Live helpers per parent are capped (`MAX_LIVE_CHILDREN`).
//! - Below one owner-issued agent, at every depth together: live helpers are
//!   capped (`MAX_LIVE_TREE_HELPERS`), and so are helpers made in all
//!   (`MAX_TREE_HELPERS_EVER`), ended ones included.
//!
//! Making a helper is not a metered call: the caps above bound it, with or
//! without a call limit, and charging it would shrink the budgets of existing
//! tokens.
//!
//! At every request the token's ancestors are walked (`walk_ancestors`): a
//! missing, revoked or expired ancestor, a different session, or a cycle
//! makes the token unknown (401). Revoking a principal also marks its whole
//! subtree revoked. Each metered call (tool call, sandbox exec, egress proxy)
//! is charged to the caller and every ancestor in one transaction; if any of
//! them is out of calls, or the database fails, nothing is charged and the
//! request is refused (429) before the handler runs.
//!
//! Limits (stated plainly): budgets count requests that reach a metered
//! route, not tokens or money, and a request the handler then refuses (for
//! example one that needs an approval) still counts. The one in-repo caller
//! is `delegate` of `adapters/cli`, a command that is run, not an agent.

use super::*;
use rusqlite::{Transaction, TransactionBehavior};
use std::collections::HashSet;

/// Most delegation steps an owner can allow below one owner-issued agent.
pub const MAX_DELEGATION_DEPTH: i64 = 3;
/// Most live (unrevoked, unexpired) helpers one agent token may have at once.
pub const MAX_LIVE_CHILDREN: i64 = 8;
/// Most live helpers below one owner-issued agent, at every depth together.
pub const MAX_LIVE_TREE_HELPERS: i64 = 32;
/// Most helpers ever made below one owner-issued agent.
pub const MAX_TREE_HELPERS_EVER: i64 = 500;
/// Longest ancestor chain the walk follows before giving up (401). Above
/// `MAX_DELEGATION_DEPTH`, so only corrupt rows reach it.
pub const MAX_ANCESTOR_WALK: usize = 16;
/// Prefix of every server-made helper agent_id.
pub const SUB_PREFIX: &str = "sub:";

/// Where an agent token sits in a delegation tree, and its call budget.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Lineage {
    /// The principal that made this one (`None` for owner-issued agents).
    pub parent_id: Option<String>,
    /// Ancestor principal ids, nearest first (parent, grandparent, ...).
    pub ancestors: Vec<String>,
    /// How many more delegation steps this token may take.
    pub depth_left: i64,
    /// Call budget (`None`: unlimited) and calls used so far.
    pub max_calls: Option<i64>,
    pub used_calls: i64,
}

/// Called from `principal::migrate`.
pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    for (col, ddl) in [
        ("parent_id", "ALTER TABLE principals ADD COLUMN parent_id TEXT"),
        ("depth_left", "ALTER TABLE principals ADD COLUMN depth_left INTEGER NOT NULL DEFAULT 0"),
        ("max_calls", "ALTER TABLE principals ADD COLUMN max_calls INTEGER"),
        ("used_calls", "ALTER TABLE principals ADD COLUMN used_calls INTEGER NOT NULL DEFAULT 0"),
    ] {
        let has: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('principals') WHERE name = ?1")?
            .exists(params![col])?;
        if !has {
            conn.execute_batch(ddl)?;
        }
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS principals_parent ON principals(parent_id);")
}

/// Ancestors of a token whose parent is `first_parent`, nearest first.
/// `None` (the token is refused) if any ancestor is missing, not an agent,
/// revoked, expired, in another session, or the chain loops or is too long.
pub(super) fn walk_ancestors(c: &Connection, self_id: &str, session_id: &str, first_parent: &str, now: i64) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([self_id.to_string()]);
    let mut next = Some(first_parent.to_string());
    while let Some(id) = next {
        if !seen.insert(id.clone()) || out.len() >= MAX_ANCESTOR_WALK {
            return None;
        }
        type Row = (String, Option<String>, i64, Option<i64>, Option<String>);
        let row: Row = c
            .query_row(
                "SELECT kind, session_id, expires_at, revoked_at, parent_id FROM principals WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .ok()
            .flatten()?;
        let (kind, sess, expires_at, revoked_at, parent) = row;
        if kind != "agent" || revoked_at.is_some() || expires_at <= now || sess.as_deref() != Some(session_id) {
            return None;
        }
        out.push(id);
        next = parent;
    }
    Some(out)
}

/// Body of `POST /api/principals/agents/delegate`. The parent comes from the
/// bearer token; agent_id, session_id and parent_id are never accepted.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegateReq {
    #[serde(default)]
    pub caps: Vec<Cap>,
    pub max_sandbox_mode: Option<SandboxMode>,
    pub ttl_minutes: Option<i64>,
    pub max_calls: Option<i64>,
}

#[derive(Debug)]
pub enum DelegateError {
    /// Asks for more than the parent has (403).
    Refused(String),
    /// Malformed numbers (400).
    Bad(String),
    /// A helper cap is reached (409).
    TooMany(String),
    Internal(String),
}

impl DelegateError {
    pub fn into_response(self) -> Response {
        match self {
            DelegateError::Refused(m) => json_error(StatusCode::FORBIDDEN, &m),
            DelegateError::Bad(m) => json_error(StatusCode::BAD_REQUEST, &m),
            DelegateError::TooMany(m) => json_error(StatusCode::CONFLICT, &m),
            DelegateError::Internal(m) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &m),
        }
    }
}

fn cap_name(c: Cap) -> String {
    serde_json::to_value(c).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| format!("{:?}", c))
}

/// Make a helper token for `parent`. Returns the helper and its raw token
/// (shown once). The check that the parent's chain is still live, the budget
/// check, the helper counts and the insert are one `IMMEDIATE` transaction,
/// so two helpers made at once cannot both take the last of the parent's
/// budget or the last helper place.
pub fn delegate(db: &Database, parent: &AgentPrincipal, req: &DelegateReq) -> Result<(AgentPrincipal, String), DelegateError> {
    let now = now_unix();
    if parent.lineage.depth_left < 1 {
        return Err(DelegateError::Refused(
            "This agent cannot make helpers: its delegation depth is used up (the owner sets max_depth when issuing it). No helper was made.".into(),
        ));
    }
    let depth_left = parent.lineage.depth_left - 1;
    let mut caps: Vec<Cap> = Vec::new();
    for c in &req.caps {
        if !parent.caps.contains(c) {
            return Err(DelegateError::Refused(format!(
                "A helper cannot have a permission its parent lacks ({}). No helper was made.",
                cap_name(*c)
            )));
        }
        if !caps.contains(c) {
            caps.push(*c);
        }
    }
    if caps.contains(&Cap::Delegate) && depth_left < 1 {
        return Err(DelegateError::Refused(
            "This helper could not use agents.delegate: no delegation depth would be left for it. Leave that permission out. No helper was made.".into(),
        ));
    }
    let mode = req.max_sandbox_mode.clone().unwrap_or(SandboxMode::ReadOnly);
    if mode_rank(&mode) > mode_rank(&parent.max_sandbox_mode) {
        return Err(DelegateError::Refused(format!(
            "A helper cannot have a wider sandbox mode ({}) than its parent ({}). No helper was made.",
            mode_str(&mode),
            mode_str(&parent.max_sandbox_mode)
        )));
    }
    let expires_at = match req.ttl_minutes {
        Some(t) if !(1..=AGENT_MAX_TTL_MINUTES).contains(&t) => {
            return Err(DelegateError::Bad(format!("ttl_minutes must be 1 to {}. No helper was made.", AGENT_MAX_TTL_MINUTES)))
        }
        Some(t) => {
            let e = now + t * 60;
            if e > parent.expires_at {
                return Err(DelegateError::Refused(
                    "A helper cannot outlive its parent: ask for a shorter ttl_minutes. No helper was made.".into(),
                ));
            }
            e
        }
        // Not asked: the default, but never past the parent.
        None => (now + AGENT_DEFAULT_TTL_MINUTES * 60).min(parent.expires_at),
    };
    if let Some(m) = req.max_calls {
        if m < 1 {
            return Err(DelegateError::Bad("max_calls must be at least 1. No helper was made.".into()));
        }
    }
    let mut chain = vec![parent.id.clone()];
    chain.extend(parent.lineage.ancestors.iter().cloned());
    let token = format!("hpa_{}", random_hex());
    let id = uuid::Uuid::new_v4().to_string();
    let agent_id = format!("{}{}", SUB_PREFIX, uuid::Uuid::new_v4().simple());
    let caps_json = serde_json::to_string(&caps).map_err(|e| DelegateError::Internal(e.to_string()))?;

    enum Step {
        Made,
        NeedLimit(i64),
        OverLimit(i64),
        TooMany,
        TooManyInTree,
        TooManyEver,
        ChainEnded,
    }
    // The owner-issued agent at the top of this one's chain.
    let top = parent.lineage.ancestors.last().unwrap_or(&parent.id);
    let step = db
        .with_conn(|conn| {
            // The write lock is taken before anything is read, so the checks and
            // the insert hold also with a second process on the same database.
            let c = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            // Signing in was earlier: the parent and all above it must still be live now.
            if walk_ancestors(&c, &id, &parent.session_id, &parent.id, now_unix()).is_none() {
                return Ok(Step::ChainEnded);
            }
            // Smallest remaining budget over the parent and its ancestors.
            let mut remaining: Option<i64> = None;
            for pid in &chain {
                let (max, used): (Option<i64>, i64) =
                    c.query_row("SELECT max_calls, used_calls FROM principals WHERE id = ?1", params![pid], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if let Some(m) = max {
                    let left = (m - used).max(0);
                    remaining = Some(remaining.map_or(left, |r: i64| r.min(left)));
                }
            }
            match (remaining, req.max_calls) {
                (Some(r), None) => return Ok(Step::NeedLimit(r)),
                (Some(r), Some(m)) if m > r => return Ok(Step::OverLimit(r)),
                _ => {}
            }
            let live: i64 = c.query_row(
                "SELECT COUNT(*) FROM principals WHERE parent_id = ?1 AND revoked_at IS NULL AND expires_at > ?2",
                params![parent.id, now],
                |r| r.get(0),
            )?;
            // UNION stops at rows already seen, so a corrupt cycle cannot loop.
            let (tree_ever, tree_live): (i64, i64) = c.query_row(
                "WITH RECURSIVE below(id) AS (
                     SELECT id FROM principals WHERE parent_id = ?1
                     UNION
                     SELECT p.id FROM principals p JOIN below b ON p.parent_id = b.id
                 )
                 SELECT COUNT(*), COUNT(CASE WHEN p.revoked_at IS NULL AND p.expires_at > ?2 THEN 1 END)
                 FROM principals p JOIN below b ON p.id = b.id",
                params![top, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            // The total first: revoking a helper does not help with that one.
            if tree_ever >= MAX_TREE_HELPERS_EVER {
                return Ok(Step::TooManyEver);
            }
            if live >= MAX_LIVE_CHILDREN {
                return Ok(Step::TooMany);
            }
            if tree_live >= MAX_LIVE_TREE_HELPERS {
                return Ok(Step::TooManyInTree);
            }
            c.execute(
                "INSERT INTO principals (id, kind, token_sha256, agent_id, session_id, caps_json, max_sandbox_mode, created_at, expires_at,
                                         parent_id, depth_left, max_calls, used_calls)
                 VALUES (?1, 'agent', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)",
                params![
                    id,
                    sha256_hex(&token),
                    agent_id,
                    parent.session_id,
                    caps_json,
                    mode_str(&mode),
                    now,
                    expires_at,
                    parent.id,
                    depth_left,
                    req.max_calls
                ],
            )?;
            c.commit()?;
            Ok(Step::Made)
        })
        .map_err(|e| {
            let busy = matches!(
                e.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            );
            DelegateError::Internal(if busy { "TOOL is busy. No helper was made. Try again.".into() } else { e.to_string() })
        })?;
    match step {
        Step::Made => Ok((
            AgentPrincipal {
                id,
                agent_id,
                session_id: parent.session_id.clone(),
                caps,
                max_sandbox_mode: mode,
                expires_at,
                lineage: Lineage {
                    parent_id: Some(parent.id.clone()),
                    ancestors: chain,
                    depth_left,
                    max_calls: req.max_calls,
                    used_calls: 0,
                },
            },
            token,
        )),
        Step::NeedLimit(r) => Err(DelegateError::Refused(format!(
            "This agent has a call limit, so its helper needs one too: set max_calls to at most {}. No helper was made.",
            r
        ))),
        Step::OverLimit(r) => Err(DelegateError::Refused(format!(
            "max_calls is more than the {} calls left for this agent. No helper was made.",
            r
        ))),
        Step::TooMany => Err(DelegateError::TooMany(format!(
            "This agent already has {} live helpers. Ask the owner to revoke one, or wait for one to expire. No helper was made.",
            MAX_LIVE_CHILDREN
        ))),
        Step::TooManyInTree => Err(DelegateError::TooMany(format!(
            "The owner's agent and its helpers already have {} live helpers between them. Ask the owner to revoke one, or wait for one to expire. No helper was made.",
            MAX_LIVE_TREE_HELPERS
        ))),
        Step::TooManyEver => Err(DelegateError::TooMany(format!(
            "The owner's agent and its helpers have made {} helpers, the most for one token. Ask the owner for a new one. No helper was made.",
            MAX_TREE_HELPERS_EVER
        ))),
        Step::ChainEnded => Err(DelegateError::Refused(
            "This agent's token, or one above it, has been revoked or has expired. No helper was made.".into(),
        )),
    }
}

/// Why a metered call was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum ChargeError {
    /// This principal id (the caller or an ancestor) has no calls left.
    Exhausted(String),
    /// The count could not be written; nothing runs.
    Db,
}

/// Charge one call to `agent` and every ancestor in one transaction. If
/// any of them is out of calls, nothing is charged.
pub fn charge_call(db: &Database, agent: &AgentPrincipal) -> std::result::Result<(), ChargeError> {
    let mut ids = vec![agent.id.clone()];
    ids.extend(agent.lineage.ancestors.iter().cloned());
    let out = db.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        for id in &ids {
            let n = tx.execute(
                "UPDATE principals SET used_calls = used_calls + 1
                 WHERE id = ?1 AND kind = 'agent' AND (max_calls IS NULL OR used_calls < max_calls)",
                params![id],
            )?;
            if n != 1 {
                // Dropping `tx` rolls back the charges already made.
                return Ok(Some(id.clone()));
            }
        }
        tx.commit()?;
        Ok(None)
    });
    match out {
        Ok(None) => Ok(()),
        Ok(Some(id)) => Err(ChargeError::Exhausted(id)),
        Err(e) => {
            tracing::warn!(error = %e, "could not charge an agent call; refusing it");
            Err(ChargeError::Db)
        }
    }
}

/// 429 response for a refused charge. Names whose budget ran out (the
/// caller, or "the agent that made this helper").
pub fn charge_refusal(agent: &AgentPrincipal, e: &ChargeError) -> Response {
    let msg = match e {
        ChargeError::Exhausted(id) if *id == agent.id => {
            "This agent token has used all its calls. Ask the owner (or the agent that made it) for a new one. Nothing was run.".to_string()
        }
        ChargeError::Exhausted(_) => {
            "The agent that made this helper (or one above it) has used all its calls, so its helpers cannot make more. Nothing was run.".to_string()
        }
        ChargeError::Db => "The call could not be counted against this agent's budget, so it was not run. Try again.".to_string(),
    };
    json_error(StatusCode::TOO_MANY_REQUESTS, &msg)
}

/// Revoke `id` and every principal below it. Returns (whether `id` itself
/// was active, how many helpers below it were revoked now).
pub fn revoke_tree(db: &Database, id: &str) -> Result<(bool, usize)> {
    let now = now_unix();
    db.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        let p = tx.execute("UPDATE principals SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL", params![now, id])?;
        let d = tx.execute("UPDATE device_tokens SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL", params![now, id])?;
        // UNION (not UNION ALL) stops at rows already seen, so a corrupt
        // cycle cannot loop.
        let below = tx.execute(
            "WITH RECURSIVE below(id) AS (
                 SELECT id FROM principals WHERE parent_id = ?2
                 UNION
                 SELECT p.id FROM principals p JOIN below b ON p.parent_id = b.id
             )
             UPDATE principals SET revoked_at = ?1 WHERE id IN (SELECT id FROM below) AND revoked_at IS NULL",
            params![now, id],
        )?;
        tx.commit()?;
        Ok((p + d == 1, below))
    })
}

/// `POST /api/principals/agents/delegate` (agent token with
/// `agents.delegate`; the allowlist checks the capability).
pub(super) async fn delegate_handler(
    p: Principal,
    State(state): State<crate::api::AppState>,
    Json(req): Json<DelegateReq>,
) -> Response {
    let Principal::Agent(parent) = p else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Helpers are made with an agent token. The owner issues agents with POST /api/principals/agents.",
        );
    };
    match delegate(&state.db, &parent, &req) {
        Ok((child, token)) => (
            StatusCode::CREATED,
            Json(json!({
                "principal": child,
                "token": token,
                "note": "Shown once. This helper works only in its parent's chat session, with at most its parent's permissions, until its parent's expiry at the latest. Revoking the parent revokes it too.",
            })),
        )
            .into_response(),
        Err(e) => e.into_response(),
    }
}
