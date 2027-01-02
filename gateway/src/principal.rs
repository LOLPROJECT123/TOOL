//! Server-derived identity: who is calling, decided by the gateway from the
//! bearer token, never from the request body.
//!
//! Before this module every caller shared one bearer token and said who it
//! was in the body (`actor`, `approver`, `decided_by`, `source_trust`), so
//! access checks and approvals could not tell the owner from an agent.
//!
//! Principals:
//! - `Owner`: the root token (`HARNESS_TOKEN` or `<data_dir>/auth-token`,
//!   for the CLI and scripts) or an owner session minted by redeeming a
//!   one-time pairing code (the web UI). Owner sessions can be revoked.
//! - `Agent`: a token the owner issues for one agent in one chat session,
//!   with capabilities, a sandbox-mode ceiling and an expiry. Agents reach
//!   only a short deny-by-default allowlist of routes (`AGENT_ROUTES`), and
//!   their identity fields in the body are replaced by the server.
//!
//! - `Device`: a phone token the owner issues (#45, #54). Scopes are
//!   `read_approvals` and `decide_approvals`; it reaches only `DEVICE_ROUTES`
//!   (health, the phone approval list, and deciding one approval with its
//!   code). The `Principal` extractor refuses it, so no handler written for
//!   owners or agents can be reached with a phone token.
//!
//! The database stores only the SHA-256 of each issued token and pairing
//! code. The raw token is returned once, at issue time.
//!
//! Limits (stated plainly): a process running as the same OS user can read
//! `<data_dir>/auth-token` (the root owner token) and the database, so this
//! separates agents the gateway launches or hands a token to; it does not
//! contain an unconfined program running as you. Tool commands run in the OS
//! sandbox, which cannot read the data dir (see `sandbox::register_protected_dir`).

use crate::db::Database;
use crate::sandbox::SandboxMode;
use anyhow::{anyhow, Result};
use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::{request::Parts, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Owner sessions (web UI after pairing) last 30 days unless revoked.
pub const OWNER_SESSION_TTL_SECS: i64 = 30 * 24 * 3600;
/// A pairing code works once, within 10 minutes.
pub const PAIRING_TTL_SECS: i64 = 10 * 60;
/// A pairing code is `<32 hex id><64 hex secret>`. The id names the code
/// (so wrong guesses can be counted per code); the secret proves it.
pub const PAIRING_ID_LEN: usize = 32;
pub const PAIRING_CODE_LEN: usize = 96;
/// Wrong secrets for one live code before that code is burned.
pub const PAIRING_MAX_FAILED_PER_CODE: i64 = 5;
/// Attempts naming no live code (unknown, used, expired or malformed)
/// allowed per window before such attempts are refused unchecked.
pub const PAIRING_MAX_FAILED_GLOBAL: i64 = 20;
pub const PAIRING_FAILURE_WINDOW_SECS: i64 = 10 * 60;
/// Agent tokens: 60 minutes by default, at most 7 days.
pub const AGENT_DEFAULT_TTL_MINUTES: i64 = 60;
pub const AGENT_MAX_TTL_MINUTES: i64 = 7 * 24 * 60;
/// Most open inbox cards an agent's chat session may have waiting at once.
pub const MAX_OPEN_AGENT_CARDS: usize = 10;

/// What an agent token may do. Each allowlisted agent route needs one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cap {
    #[serde(rename = "tools.call")]
    ToolsCall,
    #[serde(rename = "sandbox.exec")]
    SandboxExec,
    #[serde(rename = "inbox.cards")]
    InboxCards,
    /// Propose a curated memory note for the owner to review (#35).
    #[serde(rename = "memory.propose")]
    MemoryPropose,
    /// Claim and release advisory device claims (GPU, simulator; #32).
    #[serde(rename = "devices")]
    Devices,
    /// Call an outside API through the egress credential proxy, using a
    /// manifest entry that lists this agent (#37). The agent never sees the key.
    #[serde(rename = "egress.proxy")]
    EgressProxy,
    /// Make a helper token with at most this token's power (#27). Also
    /// needs delegation depth left (`max_depth` when the owner issues it).
    #[serde(rename = "agents.delegate")]
    Delegate,
    /// Read the pull request fixes the owner approved for this token, and
    /// report back (#38).
    #[serde(rename = "pr.requests")]
    PrRequests,
    /// See the other agents of this chat that have this permission, and
    /// exchange short messages with them (#33).
    #[serde(rename = "agents.team")]
    Team,
}

pub mod delegation;
pub use delegation::Lineage;
// Nothing listens for a phone yet, so only tests build pairing.
#[cfg(test)]
pub mod phone_pairing;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnerPrincipal {
    /// `None` for the root token; the principal id for an owner session.
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentPrincipal {
    /// Principal id (used to revoke).
    pub id: String,
    pub agent_id: String,
    /// The one chat session this token may act in.
    pub session_id: String,
    pub caps: Vec<Cap>,
    pub max_sandbox_mode: SandboxMode,
    /// Unix seconds.
    pub expires_at: i64,
    /// Parent, ancestors, delegation depth and call budget (#27).
    #[serde(flatten)]
    pub lineage: Lineage,
}

/// Phone tokens: 7 days by default, at most 30.
pub const DEVICE_DEFAULT_TTL_DAYS: i64 = 7;
pub const DEVICE_MAX_TTL_DAYS: i64 = 30;

/// What a phone token may do. Unknown names are refused when issuing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScope {
    /// See pending approvals (redacted summary, risk, expiry).
    ReadApprovals,
    /// Approve or deny one, with its single-use code.
    DecideApprovals,
}

impl DeviceScope {
    /// The permission as the owner reads it.
    pub fn words(self) -> &'static str {
        match self {
            DeviceScope::ReadApprovals => "See what waits for your approval",
            DeviceScope::DecideApprovals => "Approve or deny, with the code from the computer's screen",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DevicePrincipal {
    /// Device id (used to revoke).
    pub id: String,
    pub name: String,
    pub scopes: Vec<DeviceScope>,
    /// Unix seconds.
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Principal {
    Owner(OwnerPrincipal),
    Agent(AgentPrincipal),
    Device(DevicePrincipal),
}

impl Principal {
    /// Server-derived name written to audit rows and `decided_by`.
    pub fn label(&self) -> String {
        match self {
            Principal::Owner(o) => match &o.session_id {
                None => "owner".into(),
                Some(id) => format!("owner:{}", id.chars().take(8).collect::<String>()),
            },
            Principal::Agent(a) => format!("agent:{}", a.agent_id),
            Principal::Device(d) => format!("phone:{}", d.id.chars().take(8).collect::<String>()),
        }
    }
    /// Server-derived requester an approval is bound to (part of the
    /// approval action hash, shown in `list_approvals`). Stable across
    /// tokens: every owner credential (root token or any paired browser) is
    /// `owner`, so an owner who re-pairs can still use their approvals; an
    /// agent is `agent:<agent_id>`, so a re-issued token for the same agent
    /// keeps its approvals and a different agent in the same session cannot
    /// use them.
    pub fn binding_actor(&self) -> String {
        match self {
            Principal::Owner(_) => "owner".into(),
            Principal::Agent(a) => format!("agent:{}", a.agent_id),
            // Phones only see and decide approvals; they never request one.
            // Distinct from `owner`, so nothing a phone could request would
            // match an owner approval.
            Principal::Device(d) => format!("phone:{}", d.id),
        }
    }
    pub fn is_owner(&self) -> bool {
        matches!(self, Principal::Owner(_))
    }
    /// For handlers of other PRs that need the agent's scope.
    #[allow(dead_code)]
    pub fn as_agent(&self) -> Option<&AgentPrincipal> {
        match self {
            Principal::Agent(a) => Some(a),
            _ => None,
        }
    }
}

fn now_unix() -> i64 {
    Utc::now().timestamp()
}

pub fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

/// 244 random bits (two v4 UUIDs, OS CSPRNG) as hex.
fn random_hex() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn mode_rank(m: &SandboxMode) -> u8 {
    match m {
        SandboxMode::ReadOnly => 0,
        SandboxMode::WorkspaceWrite => 1,
        SandboxMode::Container => 2,
    }
}

fn mode_str(m: &SandboxMode) -> &'static str {
    match m {
        SandboxMode::ReadOnly => "read_only",
        SandboxMode::WorkspaceWrite => "workspace_write",
        SandboxMode::Container => "container",
    }
}

fn parse_mode(s: &str) -> Option<SandboxMode> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

/// Called from `Database::migrate`.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        -- Issued tokens. Only the SHA-256 of a token is stored.
        CREATE TABLE IF NOT EXISTS principals (
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL CHECK (kind IN ('owner_session', 'agent')),
            token_sha256 TEXT NOT NULL UNIQUE,
            agent_id TEXT,
            session_id TEXT,
            caps_json TEXT NOT NULL DEFAULT '[]',
            max_sandbox_mode TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            revoked_at INTEGER
        );
        -- One-time pairing codes for the web UI. Only the SHA-256 is stored.
        CREATE TABLE IF NOT EXISTS pairing_codes (
            code_sha256 TEXT PRIMARY KEY,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            consumed_at INTEGER
        );
        -- Phone tokens (#45, #54). Only the SHA-256 is stored. One row per
        -- phone; revoking sets revoked_at, a single-row UPDATE (no settings
        -- blob that a later write could put back).
        CREATE TABLE IF NOT EXISTS device_tokens (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            token_sha256 TEXT NOT NULL UNIQUE,
            scopes_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            revoked_at INTEGER
        );
        -- The one open code for pairing a phone. Only its SHA-256 is stored.
        CREATE TABLE IF NOT EXISTS phone_pairing_codes (
            one INTEGER PRIMARY KEY CHECK (one = 1),
            code_sha256 TEXT NOT NULL,
            name TEXT NOT NULL,
            scopes_json TEXT NOT NULL,
            ttl_days INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            wrong_tries INTEGER NOT NULL DEFAULT 0,
            last_from TEXT
        );
        -- Wrong codes sent by phones (rate limit, apart from the computer's).
        CREATE TABLE IF NOT EXISTS phone_pairing_failures (
            at_unix INTEGER NOT NULL,
            peer TEXT NOT NULL
        );
        -- Pairing attempts that named no live code (rate limit).
        CREATE TABLE IF NOT EXISTS pairing_failures (
            at_unix INTEGER NOT NULL
        );
        "#,
    )?;
    // Per-code id and wrong-secret counter. Codes minted before these
    // columns existed have no id and can no longer be redeemed (they
    // expire within 10 minutes anyway).
    for (col, ddl) in [
        ("code_id", "ALTER TABLE pairing_codes ADD COLUMN code_id TEXT"),
        ("failed_attempts", "ALTER TABLE pairing_codes ADD COLUMN failed_attempts INTEGER NOT NULL DEFAULT 0"),
    ] {
        let has: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('pairing_codes') WHERE name = ?1")?
            .exists(params![col])?;
        if !has {
            conn.execute_batch(ddl)?;
        }
    }
    conn.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS pairing_codes_id ON pairing_codes(code_id);")?;
    // The one address a phone's token may be used from over a private network.
    // Tokens made on this computer have none.
    let has: bool = conn
        .prepare("SELECT 1 FROM pragma_table_info('device_tokens') WHERE name = 'bound_address'")?
        .exists([])?;
    if !has {
        conn.execute_batch("ALTER TABLE device_tokens ADD COLUMN bound_address TEXT")?;
    }
    delegation::migrate(conn)
}

/// Constant-time comparison (same as `auth::token_matches`).
fn ct_eq(a: &str, b: &str) -> bool {
    crate::auth::token_matches(a, b)
}

/// What looking a token up found.
pub enum SignIn {
    /// `bound` is the address a phone's token was paired from, as stored. Such
    /// a token works only from there.
    Known { principal: Principal, bound: Option<String> },
    /// Unknown, revoked or expired.
    Unknown,
    /// The database could not be read, so nothing is known about the token.
    Unchecked,
}

pub const UNCHECKED_SIGN_IN: &str =
    "TOOL couldn't check the sign-in because its database couldn't be read. Try again in a moment.";

/// Who presented `token` on the computer itself? A token bound to an address is
/// nobody here.
#[cfg(test)]
pub fn resolve(db: &Database, root_token: &str, token: &str) -> Option<Principal> {
    match look_up(db, root_token, token) {
        SignIn::Known { principal, bound: None } => Some(principal),
        _ => None,
    }
}

pub fn look_up(db: &Database, root_token: &str, token: &str) -> SignIn {
    let known = |principal| SignIn::Known { principal, bound: None };
    if token.is_empty() {
        return SignIn::Unknown;
    }
    if ct_eq(token, root_token) {
        return known(Principal::Owner(OwnerPrincipal { session_id: None }));
    }
    let hash = sha256_hex(token);
    let now = now_unix();
    struct Row {
        id: String,
        kind: String,
        agent_id: Option<String>,
        session_id: Option<String>,
        caps_json: String,
        max_mode: Option<String>,
        expires_at: i64,
        revoked_at: Option<i64>,
        parent_id: Option<String>,
        depth_left: i64,
        max_calls: Option<i64>,
        used_calls: i64,
    }
    // The row and its ancestor walk are read under one lock, so a revoke
    // between the two reads cannot be missed.
    let found: Result<Option<(Row, Option<Vec<String>>)>> = db
        .with_conn(|c| {
            let row = c
                .query_row(
                    "SELECT id, kind, agent_id, session_id, caps_json, max_sandbox_mode, expires_at, revoked_at,
                            parent_id, depth_left, max_calls, used_calls
                     FROM principals WHERE token_sha256 = ?1",
                    params![hash],
                    |r| {
                        Ok(Row {
                            id: r.get(0)?,
                            kind: r.get(1)?,
                            agent_id: r.get(2)?,
                            session_id: r.get(3)?,
                            caps_json: r.get(4)?,
                            max_mode: r.get(5)?,
                            expires_at: r.get(6)?,
                            revoked_at: r.get(7)?,
                            parent_id: r.get(8)?,
                            depth_left: r.get(9)?,
                            max_calls: r.get(10)?,
                            used_calls: r.get(11)?,
                        })
                    },
                )
                .optional()?;
            Ok(row.map(|row| {
                // Ancestors: `Some(vec![])` for an owner-issued token,
                // `None` if the chain is broken (the token is refused).
                let ancestors = match (&row.parent_id, &row.session_id) {
                    (None, _) => Some(Vec::new()),
                    (Some(p), Some(s)) => delegation::walk_ancestors(c, &row.id, s, p, now),
                    (Some(_), None) => None,
                };
                (row, ancestors)
            }))
        });
    let (row, ancestors) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return look_up_device(db, &hash, now),
        Err(_) => return SignIn::Unchecked,
    };
    if row.revoked_at.is_some() || row.expires_at <= now {
        return SignIn::Unknown;
    }
    let principal = || -> Option<Principal> {
        match row.kind.as_str() {
            "owner_session" => Some(Principal::Owner(OwnerPrincipal { session_id: Some(row.id) })),
            "agent" => {
                let ancestors = ancestors?;
                let caps: Vec<Cap> = serde_json::from_str(&row.caps_json).ok()?;
                Some(Principal::Agent(AgentPrincipal {
                    id: row.id,
                    agent_id: row.agent_id?,
                    session_id: row.session_id?,
                    caps,
                    // Unknown mode in storage: fail closed to read-only.
                    max_sandbox_mode: row.max_mode.as_deref().and_then(parse_mode).unwrap_or(SandboxMode::ReadOnly),
                    expires_at: row.expires_at,
                    lineage: Lineage {
                        parent_id: row.parent_id,
                        ancestors,
                        depth_left: row.depth_left,
                        max_calls: row.max_calls,
                        used_calls: row.used_calls,
                    },
                }))
            }
            _ => None,
        }
    };
    principal().map_or(SignIn::Unknown, known)
}

/// A phone token by hash. Revoked, expired or unreadable scopes are unknown.
fn look_up_device(db: &Database, hash: &str, now: i64) -> SignIn {
    type Row = (String, String, String, i64, Option<i64>, Option<String>);
    let row: Result<Option<Row>> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT id, name, scopes_json, expires_at, revoked_at, bound_address
             FROM device_tokens WHERE token_sha256 = ?1",
            params![hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?)
    });
    let (id, name, scopes_json, expires_at, revoked_at, bound) = match row {
        Ok(Some(row)) => row,
        Ok(None) => return SignIn::Unknown,
        Err(_) => return SignIn::Unchecked,
    };
    if revoked_at.is_some() || expires_at <= now {
        return SignIn::Unknown;
    }
    let Ok(scopes) = serde_json::from_str::<Vec<DeviceScope>>(&scopes_json) else {
        return SignIn::Unknown;
    };
    let principal = Principal::Device(DevicePrincipal { id, name, scopes, expires_at });
    SignIn::Known { principal, bound }
}

/// Binds a token made by `issue_device`, for tests of the phone's router.
#[cfg(test)]
pub fn bind_device(db: &Database, id: &str, address: std::net::IpAddr) -> Result<()> {
    db.with_conn(|c| {
        c.execute("UPDATE device_tokens SET bound_address = ?1 WHERE id = ?2", params![address.to_string(), id])?;
        Ok(())
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueDevice {
    /// What the owner calls this phone ("Pixel 8").
    pub name: String,
    pub scopes: Vec<DeviceScope>,
    pub ttl_days: Option<i64>,
}

/// The name, the permissions without repeats and the days of a request for a
/// phone token, or why it is refused.
fn checked_device(req: &IssueDevice) -> Result<(&str, Vec<DeviceScope>, i64)> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(|c| c.is_control()) {
        return Err(anyhow!("Give the phone a name of 1-64 characters."));
    }
    let mut scopes = Vec::new();
    for s in &req.scopes {
        if !scopes.contains(s) {
            scopes.push(*s);
        }
    }
    if scopes.is_empty() {
        return Err(anyhow!("Choose at least one permission: read_approvals or decide_approvals."));
    }
    let ttl = req.ttl_days.unwrap_or(DEVICE_DEFAULT_TTL_DAYS);
    if !(1..=DEVICE_MAX_TTL_DAYS).contains(&ttl) {
        return Err(anyhow!("A phone token lasts 1 to {} days.", DEVICE_MAX_TTL_DAYS));
    }
    Ok((name, scopes, ttl))
}

/// Issue a phone token. Returns the device and the raw token, which is
/// shown once and never stored.
pub fn issue_device(db: &Database, req: &IssueDevice) -> Result<(DevicePrincipal, String)> {
    let (name, scopes, ttl) = checked_device(req)?;
    let token = format!("hpd_{}", random_hex());
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_unix();
    let expires_at = now + ttl * 86_400;
    let scopes_json = serde_json::to_string(&scopes)?;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO device_tokens (id, name, token_sha256, scopes_json, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, name, sha256_hex(&token), scopes_json, now, expires_at],
        )?;
        Ok(())
    })?;
    Ok((DevicePrincipal { id, name: name.to_string(), scopes, expires_at }, token))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueAgent {
    pub agent_id: String,
    pub session_id: String,
    #[serde(default)]
    pub caps: Vec<Cap>,
    pub max_sandbox_mode: Option<SandboxMode>,
    pub ttl_minutes: Option<i64>,
    /// Call budget for this agent and every helper below it (absent: unlimited).
    #[serde(default)]
    pub max_calls: Option<i64>,
    /// How many levels of helpers it may make (absent: 0, none).
    #[serde(default)]
    pub max_depth: Option<i64>,
}

fn valid_label(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// Issue an agent token. Returns the principal and the raw token, which is
/// shown once and never stored.
pub fn issue_agent(db: &Database, req: &IssueAgent) -> Result<(AgentPrincipal, String)> {
    if !valid_label(&req.agent_id, 64) {
        return Err(anyhow!("agent_id must be 1-64 characters: letters, digits, '-', '_', '.', ':'."));
    }
    if !valid_label(&req.session_id, 128) {
        return Err(anyhow!("session_id must be 1-128 characters: letters, digits, '-', '_', '.', ':'."));
    }
    // Helper ids are made by the server only, so an owner-issued agent can
    // never share a helper's approvals or manifest listings.
    if req.agent_id.to_ascii_lowercase().starts_with(delegation::SUB_PREFIX) {
        return Err(anyhow!("agent_id must not start with '{}': that prefix is reserved for helpers agents make.", delegation::SUB_PREFIX));
    }
    let depth_left = req.max_depth.unwrap_or(0);
    if !(0..=delegation::MAX_DELEGATION_DEPTH).contains(&depth_left) {
        return Err(anyhow!("max_depth must be 0 to {}.", delegation::MAX_DELEGATION_DEPTH));
    }
    if req.max_calls.is_some_and(|m| m < 1) {
        return Err(anyhow!("max_calls must be at least 1 (leave it out for no limit)."));
    }
    let ttl = req.ttl_minutes.unwrap_or(AGENT_DEFAULT_TTL_MINUTES).clamp(1, AGENT_MAX_TTL_MINUTES);
    let mut caps = req.caps.clone();
    caps.dedup();
    let max_mode = req.max_sandbox_mode.clone().unwrap_or(SandboxMode::ReadOnly);
    let token = format!("hpa_{}", random_hex());
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_unix();
    let expires_at = now + ttl * 60;
    let caps_json = serde_json::to_string(&caps)?;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO principals (id, kind, token_sha256, agent_id, session_id, caps_json, max_sandbox_mode, created_at, expires_at,
                                     depth_left, max_calls)
             VALUES (?1, 'agent', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![id, sha256_hex(&token), req.agent_id, req.session_id, caps_json, mode_str(&max_mode), now, expires_at, depth_left, req.max_calls],
        )?;
        Ok(())
    })?;
    Ok((
        AgentPrincipal {
            id,
            agent_id: req.agent_id.clone(),
            session_id: req.session_id.clone(),
            caps,
            max_sandbox_mode: max_mode,
            expires_at,
            lineage: Lineage { depth_left, max_calls: req.max_calls, ..Lineage::default() },
        },
        token,
    ))
}

/// Issue a revocable owner session. Returns (id, raw token, expires_at).
pub fn issue_owner_session(db: &Database) -> Result<(String, String, i64)> {
    let token = format!("hpo_{}", random_hex());
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_unix();
    let expires_at = now + OWNER_SESSION_TTL_SECS;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO principals (id, kind, token_sha256, created_at, expires_at) VALUES (?1, 'owner_session', ?2, ?3, ?4)",
            params![id, sha256_hex(&token), now, expires_at],
        )?;
        Ok(())
    })?;
    Ok((id, token, expires_at))
}

/// One audit row about a phone. Never carries a code or a token.
fn audit_phone(db: &Database, actor: &str, phone: &str, outcome: &str, reason: &str) {
    let what = format!("phone {phone}");
    if let Err(e) = db.record_audit("phone-access", actor, "phone_access", &what, "none", None, None, outcome, reason) {
        tracing::warn!(cause = %e, "A phone access audit entry could not be written.");
    }
}

/// Revoke an agent token, owner session or phone, and every helper below
/// it (#27). True if it was active.
pub fn revoke(db: &Database, id: &str) -> Result<bool> {
    delegation::revoke_tree(db, id).map(|(active, _)| active)
}

/// Whether a chain of agent principals (an agent, then its ancestors) may
/// still act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainState {
    Live,
    /// One of them is revoked (or no longer exists).
    Revoked,
    /// None is revoked, but one has expired.
    Expired,
}

/// Check every principal in `ids` (background commands call this for the
/// agent that started them and its ancestors).
pub fn chain_state(db: &Database, ids: &[String]) -> Result<ChainState> {
    let now = now_unix();
    db.with_conn(|c| {
        let mut expired = false;
        for id in ids {
            let row: Option<(Option<i64>, i64)> = c
                .query_row("SELECT revoked_at, expires_at FROM principals WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match row {
                None | Some((Some(_), _)) => return Ok(ChainState::Revoked),
                Some((None, exp)) if exp <= now => expired = true,
                Some(_) => {}
            }
        }
        Ok(if expired { ChainState::Expired } else { ChainState::Live })
    })
}

/// Most ended (expired or revoked) rows in one list answer, of all kinds
/// together. Rows that can still act are all in it, however many there are.
pub const MAX_ENDED_LISTED: usize = 200;

/// Phones: every one that can still act and the newest ended ones. Never
/// includes the token or its hash.
fn device_rows(c: &Connection, now: i64) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT id, name, scopes_json, created_at, expires_at, revoked_at, bound_address
         FROM device_tokens WHERE revoked_at IS NULL AND expires_at > ?1
         UNION ALL
         SELECT * FROM (
             SELECT id, name, scopes_json, created_at, expires_at, revoked_at, bound_address
             FROM device_tokens WHERE revoked_at IS NOT NULL OR expires_at <= ?1
             ORDER BY created_at DESC LIMIT ?2)",
    )?;
    let rows = stmt
        .query_map(params![now, MAX_ENDED_LISTED as i64], |r| {
            let scopes: String = r.get(2)?;
            let expires_at: i64 = r.get(4)?;
            let revoked_at: Option<i64> = r.get(5)?;
            let created_at: i64 = r.get(3)?;
            let mut row = json!({
                "id": r.get::<_, String>(0)?,
                "kind": "device",
                "name": r.get::<_, String>(1)?,
                "scopes": serde_json::from_str::<Value>(&scopes).unwrap_or(Value::Null),
                "created_at": created_at,
                "expires_at": expires_at,
                "revoked_at": revoked_at,
                "active": revoked_at.is_none() && expires_at > now,
            });
            if let Some(address) = r.get::<_, Option<String>>(6)? {
                let lately = if now - created_at < PAIRING_TTL_SECS { "just now " } else { "" };
                // Null when they cannot be read: unknown is not none.
                let rights: Option<Vec<&str>> = serde_json::from_str::<Vec<DeviceScope>>(&scopes)
                    .ok()
                    .map(|all| all.into_iter().map(DeviceScope::words).collect());
                row["paired"] = json!(format!("paired {lately}from {address}"));
                // A part of a day left counts as a day.
                row["days_left"] = json!((expires_at - now).max(0).saturating_add(86_399) / 86_400);
                row["rights"] = json!(rights);
            }
            Ok(row)
        })?
        .collect();
    rows
}

/// Agents and owner sessions, chosen as in `device_rows`.
fn principal_rows(c: &Connection, now: i64) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = c.prepare(
        "SELECT id, kind, agent_id, session_id, caps_json, max_sandbox_mode, created_at, expires_at, revoked_at,
                parent_id, depth_left, max_calls, used_calls
         FROM principals WHERE revoked_at IS NULL AND expires_at > ?1
         UNION ALL
         SELECT * FROM (
             SELECT id, kind, agent_id, session_id, caps_json, max_sandbox_mode, created_at, expires_at, revoked_at,
                    parent_id, depth_left, max_calls, used_calls
             FROM principals WHERE revoked_at IS NOT NULL OR expires_at <= ?1
             ORDER BY created_at DESC LIMIT ?2)",
    )?;
    let rows = stmt
        .query_map(params![now, MAX_ENDED_LISTED as i64], |r| {
            let caps: String = r.get(4)?;
            let expires_at: i64 = r.get(7)?;
            let revoked_at: Option<i64> = r.get(8)?;
            Ok(json!({
                "parent_id": r.get::<_, Option<String>>(9)?,
                "depth_left": r.get::<_, i64>(10)?,
                "max_calls": r.get::<_, Option<i64>>(11)?,
                "used_calls": r.get::<_, i64>(12)?,
                "id": r.get::<_, String>(0)?,
                "kind": r.get::<_, String>(1)?,
                "agent_id": r.get::<_, Option<String>>(2)?,
                "session_id": r.get::<_, Option<String>>(3)?,
                "caps": serde_json::from_str::<Value>(&caps).unwrap_or(Value::Null),
                "max_sandbox_mode": r.get::<_, Option<String>>(5)?,
                "created_at": r.get::<_, i64>(6)?,
                "expires_at": expires_at,
                "revoked_at": revoked_at,
                "active": revoked_at.is_none() && expires_at > now,
            }))
        })?
        .collect();
    rows
}

/// Issued principals (agents, owner sessions, phones), without any token
/// material: every one that can still act, newest first, then the newest ended
/// ones up to `MAX_ENDED_LISTED`. Also how many ended ones are not in it.
pub fn list_counted(db: &Database) -> Result<(Vec<Value>, i64)> {
    let now = now_unix();
    // Read under one lock, so the rows and the count are of the same moment.
    db.with_conn(|c| {
        let mut all = principal_rows(c, now)?;
        all.extend(device_rows(c, now)?);
        let ended: i64 = c.query_row(
            "SELECT (SELECT COUNT(*) FROM principals WHERE revoked_at IS NOT NULL OR expires_at <= ?1)
                  + (SELECT COUNT(*) FROM device_tokens WHERE revoked_at IS NOT NULL OR expires_at <= ?1)",
            params![now],
            |r| r.get(0),
        )?;
        all.sort_by_key(|v| std::cmp::Reverse((v["active"] == true, v["created_at"].as_i64().unwrap_or(0))));
        let live = all.iter().take_while(|v| v["active"] == true).count();
        all.truncate(live + MAX_ENDED_LISTED);
        let shown = (all.len() - live) as i64;
        Ok((all, ended - shown))
    })
}

#[cfg(test)]
pub fn list(db: &Database) -> Result<Vec<Value>> {
    list_counted(db).map(|(rows, _)| rows)
}

#[cfg(test)]
pub fn list_devices(db: &Database) -> Result<Vec<Value>> {
    let now = now_unix();
    db.with_conn(|c| {
        let mut rows = device_rows(c, now)?;
        rows.sort_by_key(|v| std::cmp::Reverse(v["created_at"].as_i64().unwrap_or(0)));
        Ok(rows)
    })
}

/// Mint a one-time pairing code (printed on first start and by
/// `harnessd pair`). Returns (raw code, expires_at). The code is
/// `<32 hex id><64 hex secret>`; only its SHA-256 and the id are stored.
pub fn mint_pairing_code(db: &Database) -> Result<(String, i64)> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let code = format!("{}{}", id, random_hex());
    debug_assert_eq!(code.len(), PAIRING_CODE_LEN);
    let now = now_unix();
    let expires_at = now + PAIRING_TTL_SECS;
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO pairing_codes (code_sha256, code_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![sha256_hex(&code), id, now, expires_at],
        )?;
        // Housekeeping: forget codes that can no longer be used.
        c.execute("DELETE FROM pairing_codes WHERE expires_at < ?1", params![now - 86_400])?;
        Ok(())
    })?;
    Ok((code, expires_at))
}

/// True if at least one paired browser (owner session) is still signed in.
pub fn has_active_owner_session(db: &Database) -> Result<bool> {
    let now = now_unix();
    db.with_conn(|c| {
        Ok(c
            .prepare("SELECT 1 FROM principals WHERE kind = 'owner_session' AND revoked_at IS NULL AND expires_at > ?1")?
            .exists(params![now])?)
    })
}

/// At gateway start: a pairing code only on first run, i.e. while no
/// browser is signed in as the owner. Otherwise `None`: the owner runs
/// `harnessd pair` for a link (that also works after losing a session).
pub fn startup_pairing_code(db: &Database) -> Result<Option<(String, i64)>> {
    if has_active_owner_session(db)? {
        return Ok(None);
    }
    mint_pairing_code(db).map(Some)
}

/// Result of `POST /api/auth/pair`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairOutcome {
    /// New owner session: (principal id, raw token, expires_at).
    Paired(String, String, i64),
    /// Unknown, already used, expired, malformed or wrong secret.
    Invalid,
    /// Too many attempts naming no live code; refused without checking.
    RateLimited { retry_after_secs: i64 },
}

/// Redeem a pairing code once for a new owner session.
///
/// Rate limits (neither can be reset over HTTP; both are counted in the
/// database by the gateway itself):
/// - Per code: after `PAIRING_MAX_FAILED_PER_CODE` wrong secrets for a live
///   code id, that code is burned.
/// - Global: attempts that name no live code are recorded; once
///   `PAIRING_MAX_FAILED_GLOBAL` fall inside `PAIRING_FAILURE_WINDOW_SECS`,
///   such attempts are refused unchecked (and not counted) until the oldest
///   ages out. An attempt whose id names a live code is always checked, so
///   this limit cannot lock the owner out: a fresh link from `harnessd pair`
///   carries a fresh 128-bit id that only the owner's terminal has seen.
pub fn redeem_pairing_code(db: &Database, code: &str) -> Result<PairOutcome> {
    let code = code.trim().to_ascii_lowercase();
    let now = now_unix();
    let well_formed = code.len() == PAIRING_CODE_LEN && code.bytes().all(|b| b.is_ascii_hexdigit());
    enum Step {
        Redeemed,
        Invalid,
        Limited(i64),
    }
    let step = db.with_conn(|c| {
        if well_formed {
            let id = &code[..PAIRING_ID_LEN];
            let live: Option<String> = c
                .query_row(
                    "SELECT code_sha256 FROM pairing_codes WHERE code_id = ?1 AND consumed_at IS NULL AND expires_at > ?2",
                    params![id, now],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(stored) = live {
                if ct_eq(&sha256_hex(&code), &stored) {
                    let used = c.execute(
                        "UPDATE pairing_codes SET consumed_at = ?1 WHERE code_id = ?2 AND code_sha256 = ?3 AND consumed_at IS NULL AND expires_at > ?1",
                        params![now, id, stored],
                    )? == 1;
                    return Ok(if used { Step::Redeemed } else { Step::Invalid });
                }
                // Wrong secret for a live code: count it, burn the code at the limit.
                c.execute(
                    "UPDATE pairing_codes SET failed_attempts = failed_attempts + 1,
                        consumed_at = CASE WHEN failed_attempts + 1 >= ?2 THEN ?3 ELSE consumed_at END
                     WHERE code_id = ?1",
                    params![id, PAIRING_MAX_FAILED_PER_CODE, now],
                )?;
                return Ok(Step::Invalid);
            }
        }
        // Names no live code: global limit.
        let window_start = now - PAIRING_FAILURE_WINDOW_SECS;
        c.execute("DELETE FROM pairing_failures WHERE at_unix <= ?1", params![window_start])?;
        let (n, oldest): (i64, Option<i64>) = c.query_row(
            "SELECT COUNT(*), MIN(at_unix) FROM pairing_failures WHERE at_unix > ?1",
            params![window_start],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if n >= PAIRING_MAX_FAILED_GLOBAL {
            return Ok(Step::Limited((oldest.unwrap_or(now) + PAIRING_FAILURE_WINDOW_SECS - now).max(1)));
        }
        c.execute("INSERT INTO pairing_failures (at_unix) VALUES (?1)", params![now])?;
        Ok(Step::Invalid)
    })?;
    match step {
        Step::Redeemed => {
            let (id, token, exp) = issue_owner_session(db)?;
            Ok(PairOutcome::Paired(id, token, exp))
        }
        Step::Invalid => Ok(PairOutcome::Invalid),
        Step::Limited(retry_after_secs) => Ok(PairOutcome::RateLimited { retry_after_secs }),
    }
}

// ---------------------------------------------------------------------------
// Agent route allowlist and body confinement (used by `auth::auth_middleware`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyRule {
    /// No body handling.
    None,
    /// Tool execution: session must match; actor, approver and source_trust
    /// replaced; approval codes refused; sandbox mode clamped.
    Exec,
    /// `Exec`, plus: tools that run programs need `Cap::SandboxExec`.
    ToolCall,
    /// Session must match the token.
    SessionOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct AgentRoute {
    pub method: &'static str,
    pub path: &'static str,
    pub cap: Option<Cap>,
    pub body: BodyRule,
    /// Charged against the call budget of the token and every ancestor
    /// before the handler runs (#27). Every route that runs a program,
    /// performs a tool effect or sends a request out must be metered.
    pub metered: bool,
}

/// Everything an agent token can reach. Anything else is 403. Never add
/// approvals, decide, secrets, answers, settings, keys or routes that take
/// host paths. The only principals route is delegate, whose parent is the
/// token itself.
pub const AGENT_ROUTES: &[AgentRoute] = &[
    AgentRoute { method: "GET", path: "/api/health", cap: None, body: BodyRule::None, metered: false },
    AgentRoute { method: "POST", path: "/api/tools/call", cap: Some(Cap::ToolsCall), body: BodyRule::ToolCall, metered: true },
    AgentRoute { method: "POST", path: "/api/sandbox/exec", cap: Some(Cap::SandboxExec), body: BodyRule::Exec, metered: true },
    AgentRoute { method: "POST", path: "/api/inbox/cards", cap: Some(Cap::InboxCards), body: BodyRule::SessionOnly, metered: false },
    AgentRoute { method: "GET", path: "/api/inbox/my-questions", cap: Some(Cap::InboxCards), body: BodyRule::None, metered: false },
    // Background commands (`sandbox::lifecycle`). The handlers also scope
    // listing and stopping to the commands the agent itself or its helpers
    // started (never another agent's or the owner's, even in the same chat).
    // Starting is an effect: metered (#27). Stopping only ends the caller's
    // own work and must work when the budget is used up, so it is never
    // charged; listing only reads.
    AgentRoute { method: "POST", path: "/api/sandbox/bg/spawn", cap: Some(Cap::SandboxExec), body: BodyRule::Exec, metered: true },
    AgentRoute { method: "GET", path: "/api/sandbox/bg", cap: Some(Cap::SandboxExec), body: BodyRule::None, metered: false },
    AgentRoute { method: "POST", path: "/api/sandbox/bg/stop", cap: Some(Cap::SandboxExec), body: BodyRule::SessionOnly, metered: false },
    AgentRoute { method: "POST", path: "/api/memory/curated/propose", cap: Some(Cap::MemoryPropose), body: BodyRule::SessionOnly, metered: false },
    // The holder is the token's principal; the body has only device_id (and ttl).
    AgentRoute { method: "POST", path: "/api/worktrees/agents/claim-device", cap: Some(Cap::Devices), body: BodyRule::None, metered: false },
    AgentRoute { method: "POST", path: "/api/worktrees/agents/release-device", cap: Some(Cap::Devices), body: BodyRule::None, metered: false },
    // The key is added by the gateway; the handler also checks the agent is
    // listed in the manifest entry.
    AgentRoute { method: "POST", path: "/api/egress/proxy", cap: Some(Cap::EgressProxy), body: BodyRule::SessionOnly, metered: true },
    // #27: the parent is the bearer token; the body has only caps, mode,
    // ttl and max_calls (unknown fields are refused).
    AgentRoute { method: "POST", path: "/api/principals/agents/delegate", cap: Some(Cap::Delegate), body: BodyRule::None, metered: false },
    // #38: the handlers answer only for the token's own principal id. Both
    // only read and write TOOL's own records, so neither is metered.
    AgentRoute { method: "GET", path: "/api/pr-feedback/my-requests", cap: Some(Cap::PrRequests), body: BodyRule::None, metered: false },
    AgentRoute { method: "POST", path: "/api/pr-feedback/my-requests/report", cap: Some(Cap::PrRequests), body: BodyRule::None, metered: false },
    AgentRoute { method: "GET", path: "/api/agents/team", cap: Some(Cap::Team), body: BodyRule::None, metered: false },
    AgentRoute { method: "POST", path: "/api/agents/team/messages", cap: Some(Cap::Team), body: BodyRule::None, metered: false },
    AgentRoute { method: "GET", path: "/api/agents/team/messages", cap: Some(Cap::Team), body: BodyRule::None, metered: false },
    // #33: claims on files, read and written in memory only.
    AgentRoute { method: "POST", path: "/api/agents/claims", cap: Some(Cap::Team), body: BodyRule::None, metered: false },
    AgentRoute { method: "GET", path: "/api/agents/claims", cap: Some(Cap::Team), body: BodyRule::None, metered: false },
    AgentRoute { method: "POST", path: "/api/agents/claims/release", cap: Some(Cap::Team), body: BodyRule::None, metered: false },
    // #33: MCP. No permission here, each tool checks its own. A tool that runs
    // a program or sends anything out may never be added behind this route.
    // GET and DELETE only answer 405 (there is no stream and no session): the
    // handler reads nothing and does nothing.
    AgentRoute { method: "POST", path: "/api/agents/mcp", cap: None, body: BodyRule::None, metered: false },
    AgentRoute { method: "GET", path: "/api/agents/mcp", cap: None, body: BodyRule::None, metered: false },
    AgentRoute { method: "DELETE", path: "/api/agents/mcp", cap: None, body: BodyRule::None, metered: false },
];

pub fn agent_route(method: &Method, path: &str) -> Option<&'static AgentRoute> {
    AGENT_ROUTES.iter().find(|r| r.method == method.as_str() && r.path == path)
}

/// Agent routes refused outright on hosts without an OS sandbox: everything
/// that runs a program, plus stopping background commands.
pub fn needs_os_sandbox(route: &AgentRoute) -> bool {
    matches!(route.body, BodyRule::Exec | BodyRule::ToolCall) || route.path == "/api/sandbox/bg/stop"
}

#[derive(Debug, Clone, Copy)]
pub struct DeviceRoute {
    pub method: &'static str,
    /// `{name}` matches exactly one non-empty path segment.
    pub template: &'static str,
    pub scope: Option<DeviceScope>,
}

/// Everything a phone token can reach. Anything else is 403. The decide
/// route needs the approval's single-use code; there is no decide-by-id.
pub const DEVICE_ROUTES: &[DeviceRoute] = &[
    DeviceRoute { method: "GET", template: "/api/health", scope: None },
    DeviceRoute { method: "GET", template: "/api/phone/approvals", scope: Some(DeviceScope::ReadApprovals) },
    DeviceRoute {
        method: "POST",
        template: "/api/phone/approvals/{id}/decide",
        scope: Some(DeviceScope::DecideApprovals),
    },
];

/// Segment-by-segment match of a path against a route template.
pub fn path_matches_template(template: &str, path: &str) -> bool {
    let t: Vec<&str> = template.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    t.len() == p.len()
        && t.iter().zip(&p).all(|(t, p)| {
            if t.starts_with('{') && t.ends_with('}') {
                !p.is_empty()
            } else {
                t == p
            }
        })
}

pub fn device_route(method: &Method, path: &str) -> Option<&'static DeviceRoute> {
    DEVICE_ROUTES
        .iter()
        .find(|r| r.method == method.as_str() && path_matches_template(r.template, path))
}

/// Owner requests to the exec routes: `approver` is replaced by the
/// server-derived owner label.
pub fn is_exec_route(method: &Method, path: &str) -> bool {
    *method == Method::POST && matches!(path, "/api/tools/call" | "/api/sandbox/exec" | "/api/sandbox/bg/spawn")
}

pub fn json_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg, "executed": false }))).into_response()
}

/// Rewrite an agent's request body. Errors are complete responses.
pub fn confine_agent_body(agent: &AgentPrincipal, rule: BodyRule, body: &[u8]) -> Result<Vec<u8>, Response> {
    if rule == BodyRule::None {
        return Ok(body.to_vec());
    }
    let text = std::str::from_utf8(body)
        .map_err(|_| json_error(StatusCode::BAD_REQUEST, "The request body must be JSON text. Nothing was run."))?;
    let mut v = crate::tools::json::parse_strict(text)
        .map_err(|_| json_error(StatusCode::BAD_REQUEST, "The request body must be one valid JSON object without repeated keys. Nothing was run."))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| json_error(StatusCode::BAD_REQUEST, "The request body must be a JSON object. Nothing was run."))?;

    match obj.get("session_id") {
        None | Some(Value::Null) => {
            obj.insert("session_id".into(), Value::String(agent.session_id.clone()));
        }
        Some(Value::String(s)) if *s == agent.session_id => {}
        Some(_) => {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "This agent token belongs to a different chat session. Nothing was run.",
            ))
        }
    }

    if rule == BodyRule::ToolCall {
        // Shell execution needs `sandbox.exec` on either route; `tools.call`
        // alone covers the workspace-confined file tools (read, write, edit,
        // search). Unknown names fall through to the handler, which refuses them.
        let tool = obj.get("tool").and_then(|t| t.as_str()).ok_or_else(|| {
            json_error(StatusCode::BAD_REQUEST, "'tool' must be a tool name (a string). Nothing was run.")
        })?;
        if let Ok((t, _)) = crate::tools::canonical::resolve_tool(tool) {
            let needs_exec = matches!(
                t,
                crate::tools::canonical::CanonicalTool::Bash | crate::tools::canonical::CanonicalTool::Diagnostics
            );
            if needs_exec && !agent.caps.contains(&Cap::SandboxExec) {
                return Err(json_error(
                    StatusCode::FORBIDDEN,
                    "This agent token cannot run programs (it needs the sandbox.exec permission). Nothing was run.",
                ));
            }
        }
    }

    if matches!(rule, BodyRule::Exec | BodyRule::ToolCall) {
        if obj.get("approval_code").is_some_and(|c| !c.is_null()) {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "Agents cannot send approval codes. Ask the owner to approve the request, then send it again with \"approval_id\". Nothing was run.",
            ));
        }
        obj.remove("approval_code");
        obj.remove("approver");
        obj.insert("actor".into(), Value::String(format!("agent:{}", agent.agent_id)));
        // An agent may mark its own input as untrusted (stricter), never as the user.
        let trust = match obj.get("source_trust").and_then(|t| t.as_str()) {
            Some(t @ ("untrusted_web" | "untrusted_tool")) => t.to_string(),
            _ => "agent".to_string(),
        };
        obj.insert("source_trust".into(), Value::String(trust));
        // Enum fields must be plain strings: serde would also accept the
        // externally tagged forms ({"container": null}), which would slip
        // past a string-only check. Anything else is refused, and the
        // effective value is always written back as a string.
        let requested = match obj.get("sandbox_mode") {
            Some(Value::String(m)) => parse_mode(m),
            _ => None,
        }
        .ok_or_else(|| {
            json_error(
                StatusCode::BAD_REQUEST,
                "'sandbox_mode' must be one of \"read_only\", \"workspace_write\" or \"container\". Nothing was run.",
            )
        })?;
        let effective = if mode_rank(&requested) > mode_rank(&agent.max_sandbox_mode) {
            agent.max_sandbox_mode.clone()
        } else {
            requested
        };
        obj.insert("sandbox_mode".into(), Value::String(mode_str(&effective).into()));
        let policy_ok = match obj.get("approval_policy") {
            Some(Value::String(p)) => {
                serde_json::from_value::<crate::sandbox::ApprovalPolicy>(Value::String(p.clone())).is_ok()
            }
            _ => false,
        };
        if !policy_ok {
            return Err(json_error(
                StatusCode::BAD_REQUEST,
                "'approval_policy' must be one of \"untrusted\", \"on_request\" or \"granular\". Nothing was run.",
            ));
        }
        if !matches!(obj.get("approval_id"), None | Some(Value::Null) | Some(Value::String(_))) {
            return Err(json_error(StatusCode::BAD_REQUEST, "'approval_id' must be a string. Nothing was run."));
        }
    }
    Ok(serde_json::to_vec(&v).unwrap_or_default())
}

/// Owner request to an exec route: `actor` := `owner` (the server-derived,
/// stable binding actor; the approval action hash includes it), and a body
/// `approver` is replaced by the owner's server-derived label. Bodies that
/// are not a JSON object are passed on unchanged (`None`) so the handler
/// returns its usual structured error.
pub fn stamp_owner_body(owner: &Principal, body: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(body).ok()?;
    let mut v = crate::tools::json::parse_strict(text).ok()?;
    let obj = v.as_object_mut()?;
    obj.insert("actor".into(), Value::String(owner.binding_actor()));
    if obj.get("approver").is_some_and(|a| !a.is_null()) {
        obj.insert("approver".into(), Value::String(owner.label()));
    }
    serde_json::to_vec(&v).ok()
}

// ---------------------------------------------------------------------------
// Extractors
// ---------------------------------------------------------------------------

/// Owner or agent. A phone token is refused (403) here, so every handler
/// that takes `Principal` or `OwnerOnly` is closed to phones even if the
/// route allowlist were wrong. Phone handlers use `PhoneCaller`.
impl<S: Send + Sync> FromRequestParts<S> for Principal {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Principal>() {
            None => Err(json_error(StatusCode::UNAUTHORIZED, "Not signed in.")),
            Some(Principal::Device(_)) => Err(json_error(
                StatusCode::FORBIDDEN,
                "Phone tokens can only see and decide approvals.",
            )),
            Some(p) => Ok(p.clone()),
        }
    }
}

/// Caller of the phone approval routes: a phone token, or the owner (for
/// trying the routes from this computer). Agents are refused (403).
#[derive(Debug, Clone)]
pub struct PhoneCaller(pub Principal);

impl PhoneCaller {
    /// The owner has every scope; a phone only the ones it was issued.
    pub fn has_scope(&self, scope: DeviceScope) -> bool {
        match &self.0 {
            Principal::Owner(_) => true,
            Principal::Device(d) => d.scopes.contains(&scope),
            Principal::Agent(_) => false,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for PhoneCaller {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Principal>() {
            None => Err(json_error(StatusCode::UNAUTHORIZED, "Not signed in.")),
            Some(Principal::Agent(_)) => Err(json_error(StatusCode::FORBIDDEN, "Agent tokens cannot use phone routes.")),
            Some(p) => Ok(PhoneCaller(p.clone())),
        }
    }
}

/// Handler argument that only the owner can satisfy (403 for agents).
/// Defense in depth behind the middleware allowlist.
#[derive(Debug, Clone)]
pub struct OwnerOnly(pub Principal);

impl<S: Send + Sync> FromRequestParts<S> for OwnerOnly {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let p = Principal::from_request_parts(parts, state).await?;
        if p.is_owner() {
            Ok(OwnerOnly(p))
        } else {
            Err(json_error(StatusCode::FORBIDDEN, "Only the owner can do this."))
        }
    }
}

// ---------------------------------------------------------------------------
// Routes (nested under /api)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/auth/pair", post(pair_handler))
        .route("/principals", get(list_handler))
        .route("/principals/agents", post(issue_agent_handler))
        .route("/principals/agents/delegate", post(delegation::delegate_handler))
        .route("/principals/devices", post(issue_device_handler))
        .route("/principals/{id}", delete(revoke_handler))
}

#[derive(Deserialize)]
struct PairReq {
    code: String,
}

/// `POST /api/auth/pair {code}` (no token needed): trade a one-time pairing
/// code for a revocable owner session token.
async fn pair_handler(
    State(state): State<crate::api::AppState>,
    req: axum::extract::Request,
) -> Response {
    if !peer_is_loopback(&req) {
        return json_error(StatusCode::FORBIDDEN, "Pairing works only from this computer.");
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 4096).await {
        Ok(b) => b,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "Send {\"code\": \"...\"}."),
    };
    let Ok(body) = serde_json::from_slice::<PairReq>(&bytes) else {
        return json_error(StatusCode::BAD_REQUEST, "Send {\"code\": \"...\"}.");
    };
    match redeem_pairing_code(&state.db, &body.code) {
        Ok(PairOutcome::Paired(id, token, expires_at)) => Json(json!({
            "token": token,
            "token_type": "Bearer",
            "principal_id": id,
            "expires_at": expires_at,
            "note": "This browser is now signed in as the owner. To sign it out later, revoke this principal_id (DELETE /api/principals/<id>, listed by GET /api/principals).",
        }))
        .into_response(),
        Ok(PairOutcome::Invalid) => json_error(
            StatusCode::UNAUTHORIZED,
            "This sign-in link is not valid: it was already used, has expired, or was mistyped. Run `harnessd pair` in a terminal for a new one.",
        ),
        Ok(PairOutcome::RateLimited { retry_after_secs }) => {
            let mut r = json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many sign-in attempts with links that do not work. A new link from `harnessd pair` still works right away.",
            );
            if let Ok(v) = axum::http::HeaderValue::from_str(&retry_after_secs.to_string()) {
                r.headers_mut().insert(axum::http::header::RETRY_AFTER, v);
            }
            r
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// Loopback-only checks fail closed: a request without a known peer
/// address (`ConnectInfo` missing, e.g. a server built without
/// `into_make_service_with_connect_info`) is treated as not local.
pub fn peer_is_loopback(req: &axum::extract::Request) -> bool {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|ci| ci.0.ip().to_canonical().is_loopback())
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    with_counts: bool,
}

/// `GET /api/principals` answers with the rows; with `?with_counts=true`, with
/// `{principals, ended_not_shown}`.
async fn list_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>, Query(q): Query<ListQuery>) -> Response {
    match list_counted(&state.db) {
        Ok((rows, ended_not_shown)) if q.with_counts => {
            Json(json!({ "principals": rows, "ended_not_shown": ended_not_shown })).into_response()
        }
        Ok((rows, _)) => Json(rows).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn issue_agent_handler(
    _o: OwnerOnly,
    State(state): State<crate::api::AppState>,
    Json(req): Json<IssueAgent>,
) -> Response {
    match issue_agent(&state.db, &req) {
        Ok((p, token)) => (
            StatusCode::CREATED,
            Json(json!({
                "principal": p,
                "token": token,
                "note": "Shown once. Give it to this agent only; it works only in its own chat session and only for the listed capabilities.",
            })),
        )
            .into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// `POST /api/principals/devices {name, scopes, ttl_days?}` (owner only).
/// Unknown scopes and unknown fields are refused (422) by the parser.
async fn issue_device_handler(
    _o: OwnerOnly,
    State(state): State<crate::api::AppState>,
    Json(req): Json<IssueDevice>,
) -> Response {
    match issue_device(&state.db, &req) {
        Ok((d, token)) => (
            StatusCode::CREATED,
            Json(json!({
                "device": d,
                "token": token,
                "note": "Shown once. Put it in the phone's approval client. It can only list approvals and approve or deny one with its code. Remove the phone here to stop it at once.",
            })),
        )
            .into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

async fn revoke_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<crate::api::AppState>,
    Path(id): Path<String>,
) -> Response {
    // Only a phone's removal is written to the audit log here.
    let phone: Option<String> = state
        .db
        .with_conn(|c| {
            Ok(c.query_row("SELECT name FROM device_tokens WHERE id = ?1", params![id], |r| r.get(0)).optional()?)
        })
        .ok()
        .flatten();
    let revoked = delegation::revoke_tree(&state.db, &id);
    // #73: running background commands of this agent and of every helper
    // below it are stopped now (whole process tree; the runner records the
    // outcome in GateLog). Done even if the token was already revoked, so
    // nothing it started can outlive it. `reap` also catches anything the
    // database says is revoked or expired.
    let mut stopped = Vec::new();
    if revoked.is_ok() {
        for v in state.bg_procs.stop_subtree(&id, crate::sandbox::lifecycle::StopCause::Revoked) {
            crate::sandbox::lifecycle::audit_revoked_stop(&state.db, &v);
            stopped.push(v.id);
        }
        stopped.extend(state.bg_procs.reap(&state.db).into_iter().map(|v| v.id));
    }
    if let (Some(name), Ok((true, _))) = (&phone, &revoked) {
        audit_phone(&state.db, &owner.label(), name, "removed", "the owner removed the phone");
    }
    match revoked {
        Ok((true, helpers)) => {
            Json(json!({ "ok": true, "revoked": id, "helpers_revoked": helpers, "background_commands_stopped": stopped })).into_response()
        }
        Ok((false, helpers)) if helpers > 0 || !stopped.is_empty() => Json(
            json!({ "ok": true, "revoked": Value::Null, "helpers_revoked": helpers, "background_commands_stopped": stopped }),
        )
        .into_response(),
        Ok((false, _)) => json_error(StatusCode::NOT_FOUND, "No active device or agent has this id."),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests;
