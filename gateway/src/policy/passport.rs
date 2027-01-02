//! Agent Passport attenuation, cascade revocation, replay rejection, and
//! hierarchical token/dollar budget accounting (#27).
//!
//! Provides both the core [`PassportRegistry`] and the owner-only live HTTP
//! routes mounted via [`routes`].
//!
//! Note on persistence: the registry is currently held **in memory per gateway
//! instance**. Restarting the gateway clears issued passports (fail closed —
//! never silently widening trust). Persistent storage and live wiring into
//! tool/agent dispatch are separate follow-up work.

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::api::AppState;
use crate::principal::{json_error, OwnerOnly};

/// Maximum delegation depth allowed for a root passport.
pub const MAX_DEPTH: u8 = 4;

/// Maximum number of passports stored in a registry.
pub const MAX_PASSPORTS: usize = 2048;

/// Maximum number of spent redemption IDs retained for replay rejection.
pub const MAX_SPENT_REDEMPTIONS: usize = 4096;

/// Maximum number of scopes allowed on a single passport.
pub const MAX_SCOPES: usize = 64;

/// Maximum Unicode scalar value length for identifiers, scopes, and redemption IDs.
pub const MAX_IDENT_CHARS: usize = 128;

/// Errors returned by [`PassportRegistry`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PassportError {
    InvalidField(&'static str),
    SelfApprovalRejected,
    UnauthorizedIssuer,
    ParentNotFound(String),
    PassportNotFound(String),
    Expired(String),
    Revoked(String),
    DepthExhausted,
    ScopeWidening(String),
    BudgetWidening(&'static str),
    ExpiryWidening,
    DuplicatePassport(String),
    ReplayRejected(String),
    BudgetExceeded(&'static str),
    CapacityExceeded(&'static str),
    Internal(String),
}

impl fmt::Display for PassportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(
                f,
                "invalid passport field '{field}': must be non-empty, trimmed, <= {MAX_IDENT_CHARS} chars, with no control or hidden characters"
            ),
            Self::SelfApprovalRejected => {
                write!(f, "issuer_id and subject_id must not refer to the same identity")
            }
            Self::UnauthorizedIssuer => {
                write!(f, "issuer_id does not match parent passport subject_id")
            }
            Self::ParentNotFound(id) => write!(f, "parent passport not found: {id}"),
            Self::PassportNotFound(id) => write!(f, "passport not found: {id}"),
            Self::Expired(id) => write!(f, "passport expired: {id}"),
            Self::Revoked(id) => write!(f, "passport revoked: {id}"),
            Self::DepthExhausted => write!(f, "passport delegation depth exhausted or exceeds maximum"),
            Self::ScopeWidening(scope) => write!(f, "scope widening rejected: '{scope}' not granted by parent"),
            Self::BudgetWidening(kind) => write!(f, "budget widening rejected for '{kind}'"),
            Self::ExpiryWidening => write!(f, "expiry widening rejected: child expiry must be in (now, parent.expires_at]"),
            Self::DuplicatePassport(id) => write!(f, "duplicate passport id: {id}"),
            Self::ReplayRejected(redemption_id) => {
                write!(f, "replay rejected: redemption_id already spent ({redemption_id})")
            }
            Self::BudgetExceeded(kind) => write!(f, "budget exceeded for '{kind}'"),
            Self::CapacityExceeded(kind) => write!(f, "registry capacity exceeded for '{kind}'"),
            Self::Internal(msg) => write!(f, "internal passport registry error: {msg}"),
        }
    }
}

impl std::error::Error for PassportError {}

/// An issued or attenuated agent passport with tracked hierarchical spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passport {
    pub id: String,
    pub parent_id: Option<String>,
    pub issuer_id: String,
    pub subject_id: String,
    pub scopes: BTreeSet<String>,
    pub max_tokens: u64,
    pub spent_tokens: u64,
    pub max_budget_nano_usd: u128,
    pub spent_nano_usd: u128,
    pub issued_at: i64,
    pub expires_at: i64,
    pub remaining_depth: u8,
    pub revoked: bool,
    pub digest: String,
}

/// Request payload for issuing a root passport or attenuating a child passport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassportRequest {
    pub id: String,
    pub issuer_id: String,
    pub subject_id: String,
    pub scopes: Vec<String>,
    pub max_tokens: u64,
    pub max_budget_nano_usd: u128,
    pub expires_at: i64,
    pub remaining_depth: u8,
}

/// Validates an identifier, scope, or redemption_id string against emptiness,
/// whitespace, length, control characters, and hidden/invisible characters.
pub fn validate_ident<'a>(raw: &'a str, field: &'static str) -> Result<&'a str, PassportError> {
    if raw.is_empty()
        || raw.chars().count() > MAX_IDENT_CHARS
        || raw.chars().any(|c| {
            c.is_whitespace() || c.is_control() || crate::pr_feedback::classify::is_hidden(c)
        })
    {
        return Err(PassportError::InvalidField(field));
    }
    Ok(raw)
}

/// Folds fullwidth ASCII (`FF01..=FF5E`), applies full Unicode case-folding,
/// and repeatedly strips leading `"agent:"` prefixes.
pub fn canonical_identity(s: &str) -> String {
    let folded: String = s
        .chars()
        .map(|c| {
            let u = c as u32;
            if (0xFF01..=0xFF5E).contains(&u) {
                char::from_u32(u - 0xFEE0).unwrap_or(c)
            } else {
                c
            }
        })
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect();
    let mut rest = folded.as_str();
    while let Some(stripped) = rest.strip_prefix("agent:") {
        rest = stripped;
    }
    rest.to_string()
}

fn validate_identity<'a>(raw: &'a str, field: &'static str) -> Result<(&'a str, String), PassportError> {
    let valid = validate_ident(raw, field)?;
    let canon = canonical_identity(valid);
    if canon.is_empty() {
        return Err(PassportError::InvalidField(field));
    }
    Ok((valid, canon))
}

fn validate_scopes(raw_scopes: &[String]) -> Result<BTreeSet<String>, PassportError> {
    if raw_scopes.is_empty() || raw_scopes.len() > MAX_SCOPES {
        return Err(PassportError::InvalidField("scopes"));
    }
    let mut scopes = BTreeSet::new();
    for raw in raw_scopes {
        let valid = validate_ident(raw, "scope")?;
        scopes.insert(valid.to_string());
    }
    Ok(scopes)
}

fn check_not_self_approval(canon_issuer: &str, canon_subject: &str) -> Result<(), PassportError> {
    if canon_issuer == canon_subject {
        return Err(PassportError::SelfApprovalRejected);
    }
    Ok(())
}

fn write_framed_str(hasher: &mut Sha256, s: &str) {
    let bytes = s.as_bytes();
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    hasher.update([0u8]);
}

#[allow(clippy::too_many_arguments)]
fn compute_digest(
    id: &str,
    parent_id: Option<&str>,
    issuer_id: &str,
    subject_id: &str,
    scopes: &BTreeSet<String>,
    max_tokens: u64,
    max_budget_nano_usd: u128,
    issued_at: i64,
    expires_at: i64,
    remaining_depth: u8,
) -> String {
    let mut hasher = Sha256::new();
    write_framed_str(&mut hasher, "agent-passport-v1");
    write_framed_str(&mut hasher, id);
    match parent_id {
        Some(pid) => {
            hasher.update([1u8]);
            write_framed_str(&mut hasher, pid);
        }
        None => {
            hasher.update([0u8]);
        }
    }
    write_framed_str(&mut hasher, issuer_id);
    write_framed_str(&mut hasher, subject_id);
    hasher.update((scopes.len() as u64).to_be_bytes());
    for scope in scopes {
        write_framed_str(&mut hasher, scope);
    }
    hasher.update(max_tokens.to_be_bytes());
    hasher.update(max_budget_nano_usd.to_be_bytes());
    hasher.update(issued_at.to_be_bytes());
    hasher.update(expires_at.to_be_bytes());
    hasher.update([remaining_depth]);

    let raw = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in raw {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// In-memory registry managing root passports, attenuated descendants,
/// cascade revocation, replay redemption IDs, and hierarchical budget accounting.
#[derive(Debug, Clone)]
pub struct PassportRegistry {
    passports: BTreeMap<String, Passport>,
    /// Keyed by `(root_id, redemption_id)` mapping to the root passport's `expires_at`.
    spent_redemptions: HashMap<(String, String), i64>,
    max_passports: usize,
    max_spent_redemptions: usize,
}

impl Default for PassportRegistry {
    fn default() -> Self {
        Self {
            passports: BTreeMap::new(),
            spent_redemptions: HashMap::new(),
            max_passports: MAX_PASSPORTS,
            max_spent_redemptions: MAX_SPENT_REDEMPTIONS,
        }
    }
}

impl PassportRegistry {
    /// Creates an empty registry using the default global limits.
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn with_limits(max_passports: usize, max_spent_redemptions: usize) -> Self {
        Self {
            passports: BTreeMap::new(),
            spent_redemptions: HashMap::new(),
            max_passports,
            max_spent_redemptions,
        }
    }

    /// Removes expired redemption IDs (`exp <= now`) and expired passports (`expires_at <= now`).
    /// Returns the total number of entries removed.
    pub fn prune_expired(&mut self, now: i64) -> usize {
        let before_redemptions = self.spent_redemptions.len();
        self.spent_redemptions.retain(|_, exp| *exp > now);
        let before_passports = self.passports.len();
        self.passports.retain(|_, p| p.expires_at > now);
        (before_redemptions - self.spent_redemptions.len())
            + (before_passports - self.passports.len())
    }

    /// Returns a reference to the passport with `passport_id`, if present.
    pub fn get(&self, passport_id: &str) -> Option<&Passport> {
        self.passports.get(passport_id)
    }

    /// Returns all passports currently in the registry in deterministic ID order.
    pub fn list(&self) -> Vec<Passport> {
        self.passports.values().cloned().collect()
    }

    /// Verifies that `passport_id` and its entire ancestor chain are active at `now`
    /// and grant `scope`.
    pub fn verify_scope(
        &self,
        passport_id: &str,
        scope: &str,
        now: i64,
    ) -> Result<(), PassportError> {
        let passport_id = validate_ident(passport_id, "passport_id")?;
        let scope = validate_ident(scope, "scope")?;
        let chain = self.verify_chain_active(passport_id, now)?;
        for id in &chain {
            let p = self
                .passports
                .get(id)
                .ok_or_else(|| PassportError::Internal(format!("missing passport in chain: {id}")))?;
            if !p.scopes.contains(scope) {
                return Err(PassportError::ScopeWidening(scope.to_string()));
            }
        }
        Ok(())
    }

    /// Issues a new root passport after validating identifiers, scopes, depth,
    /// expiry, uniqueness, and registry capacity.
    pub fn issue_root(&mut self, req: PassportRequest, now: i64) -> Result<Passport, PassportError> {
        let id = validate_ident(&req.id, "id")?;
        let (issuer_id, canon_issuer) = validate_identity(&req.issuer_id, "issuer_id")?;
        let (subject_id, canon_subject) = validate_identity(&req.subject_id, "subject_id")?;
        check_not_self_approval(&canon_issuer, &canon_subject)?;
        let scopes = validate_scopes(&req.scopes)?;

        if req.expires_at <= now {
            return Err(PassportError::Expired(id.to_string()));
        }
        if req.remaining_depth > MAX_DEPTH {
            return Err(PassportError::DepthExhausted);
        }
        if self.passports.contains_key(id) {
            return Err(PassportError::DuplicatePassport(id.to_string()));
        }
        if self.passports.len() >= self.max_passports {
            self.prune_expired(now);
            if self.passports.len() >= self.max_passports {
                return Err(PassportError::CapacityExceeded("passports"));
            }
        }

        let digest = compute_digest(
            id,
            None,
            issuer_id,
            subject_id,
            &scopes,
            req.max_tokens,
            req.max_budget_nano_usd,
            now,
            req.expires_at,
            req.remaining_depth,
        );

        let passport = Passport {
            id: id.to_string(),
            parent_id: None,
            issuer_id: issuer_id.to_string(),
            subject_id: subject_id.to_string(),
            scopes,
            max_tokens: req.max_tokens,
            spent_tokens: 0,
            max_budget_nano_usd: req.max_budget_nano_usd,
            spent_nano_usd: 0,
            issued_at: now,
            expires_at: req.expires_at,
            remaining_depth: req.remaining_depth,
            revoked: false,
            digest,
        };

        self.passports.insert(passport.id.clone(), passport.clone());
        Ok(passport)
    }

    /// Attenuates an existing valid passport into a strictly narrower child passport.
    pub fn attenuate(
        &mut self,
        parent_id: &str,
        req: PassportRequest,
        now: i64,
    ) -> Result<Passport, PassportError> {
        let parent_id = validate_ident(parent_id, "parent_id")?;
        let id = validate_ident(&req.id, "id")?;
        let (issuer_id, canon_issuer) = validate_identity(&req.issuer_id, "issuer_id")?;
        let (subject_id, canon_subject) = validate_identity(&req.subject_id, "subject_id")?;
        check_not_self_approval(&canon_issuer, &canon_subject)?;
        let scopes = validate_scopes(&req.scopes)?;

        if !self.passports.contains_key(parent_id) {
            return Err(PassportError::ParentNotFound(parent_id.to_string()));
        }

        let chain = self.verify_chain_active(parent_id, now)?;

        // Compute remaining budget across the full ancestor chain and block
        // transitive delegated self-approval rings (e.g. owner -> A -> B -> A).
        let mut min_remaining_tokens = u64::MAX;
        let mut min_remaining_nano_usd = u128::MAX;
        for anc_id in &chain {
            let anc = self
                .passports
                .get(anc_id)
                .ok_or_else(|| PassportError::ParentNotFound(anc_id.clone()))?;
            if canon_subject == canonical_identity(&anc.issuer_id)
                || canon_subject == canonical_identity(&anc.subject_id)
            {
                return Err(PassportError::SelfApprovalRejected);
            }
            min_remaining_tokens =
                min_remaining_tokens.min(anc.max_tokens.saturating_sub(anc.spent_tokens));
            min_remaining_nano_usd = min_remaining_nano_usd
                .min(anc.max_budget_nano_usd.saturating_sub(anc.spent_nano_usd));
        }

        let parent = self
            .passports
            .get(parent_id)
            .ok_or_else(|| PassportError::ParentNotFound(parent_id.to_string()))?;

        if canon_issuer != canonical_identity(&parent.subject_id) {
            return Err(PassportError::UnauthorizedIssuer);
        }
        if parent.remaining_depth == 0 {
            return Err(PassportError::DepthExhausted);
        }
        for scope in &scopes {
            if !parent.scopes.contains(scope) {
                return Err(PassportError::ScopeWidening(scope.clone()));
            }
        }
        if req.max_tokens > min_remaining_tokens {
            return Err(PassportError::BudgetWidening("tokens"));
        }
        if req.max_budget_nano_usd > min_remaining_nano_usd {
            return Err(PassportError::BudgetWidening("budget_nano_usd"));
        }
        if req.expires_at <= now || req.expires_at > parent.expires_at {
            return Err(PassportError::ExpiryWidening);
        }
        if req.remaining_depth >= parent.remaining_depth {
            return Err(PassportError::DepthExhausted);
        }
        if self.passports.contains_key(id) {
            return Err(PassportError::DuplicatePassport(id.to_string()));
        }
        if self.passports.len() >= self.max_passports {
            self.prune_expired(now);
            if self.passports.len() >= self.max_passports {
                return Err(PassportError::CapacityExceeded("passports"));
            }
        }

        let digest = compute_digest(
            id,
            Some(parent_id),
            issuer_id,
            subject_id,
            &scopes,
            req.max_tokens,
            req.max_budget_nano_usd,
            now,
            req.expires_at,
            req.remaining_depth,
        );

        let passport = Passport {
            id: id.to_string(),
            parent_id: Some(parent_id.to_string()),
            issuer_id: issuer_id.to_string(),
            subject_id: subject_id.to_string(),
            scopes,
            max_tokens: req.max_tokens,
            spent_tokens: 0,
            max_budget_nano_usd: req.max_budget_nano_usd,
            spent_nano_usd: 0,
            issued_at: now,
            expires_at: req.expires_at,
            remaining_depth: req.remaining_depth,
            revoked: false,
            digest,
        };

        self.passports.insert(passport.id.clone(), passport.clone());
        Ok(passport)
    }

    /// Atomically redeems a single-use `redemption_id` (scoped to the root passport tree)
    /// against `passport_id` and every ancestor up to the root. On any error, no
    /// budget is consumed and `redemption_id` is not burned.
    pub fn redeem_once(
        &mut self,
        passport_id: &str,
        redemption_id: &str,
        tokens: u64,
        cost_nano_usd: u128,
        now: i64,
    ) -> Result<(), PassportError> {
        let passport_id = validate_ident(passport_id, "passport_id")?;
        let redemption_id = validate_ident(redemption_id, "redemption_id")?;

        let chain = self.verify_chain_active(passport_id, now)?;
        let root_id = chain
            .last()
            .ok_or_else(|| PassportError::Internal("empty passport chain".to_string()))?
            .clone();
        let root_expires_at = self
            .passports
            .get(&root_id)
            .ok_or_else(|| PassportError::Internal(format!("missing root passport: {root_id}")))?
            .expires_at;

        let redemption_key = (root_id, redemption_id.to_string());
        if self.spent_redemptions.contains_key(&redemption_key) {
            return Err(PassportError::ReplayRejected(redemption_id.to_string()));
        }
        if self.spent_redemptions.len() >= self.max_spent_redemptions {
            self.prune_expired(now);
            if self.spent_redemptions.len() >= self.max_spent_redemptions {
                return Err(PassportError::CapacityExceeded("spent_redemptions"));
            }
        }

        // Pre-flight check on every ancestor before mutating any state.
        for id in &chain {
            let p = self
                .passports
                .get(id)
                .ok_or_else(|| PassportError::Internal(format!("missing passport in chain: {id}")))?;
            let new_tokens = p
                .spent_tokens
                .checked_add(tokens)
                .ok_or(PassportError::BudgetExceeded("tokens"))?;
            if new_tokens > p.max_tokens {
                return Err(PassportError::BudgetExceeded("tokens"));
            }
            let new_nano = p
                .spent_nano_usd
                .checked_add(cost_nano_usd)
                .ok_or(PassportError::BudgetExceeded("budget_nano_usd"))?;
            if new_nano > p.max_budget_nano_usd {
                return Err(PassportError::BudgetExceeded("budget_nano_usd"));
            }
        }

        // Commit redemption_id and budget charges atomically.
        self.spent_redemptions.insert(redemption_key, root_expires_at);
        for id in &chain {
            if let Some(p) = self.passports.get_mut(id) {
                p.spent_tokens = p.spent_tokens.saturating_add(tokens);
                p.spent_nano_usd = p.spent_nano_usd.saturating_add(cost_nano_usd);
            }
        }

        Ok(())
    }

    /// Revokes `passport_id` and all of its transitive descendants. Returns the
    /// sorted list of revoked passport IDs (including `passport_id`).
    pub fn revoke_cascade(&mut self, passport_id: &str) -> Result<Vec<String>, PassportError> {
        let passport_id = validate_ident(passport_id, "passport_id")?;
        if !self.passports.contains_key(passport_id) {
            return Err(PassportError::PassportNotFound(passport_id.to_string()));
        }

        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for p in self.passports.values() {
            if let Some(pid) = &p.parent_id {
                children.entry(pid.clone()).or_default().push(p.id.clone());
            }
        }

        let mut revoked_ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back(passport_id.to_string());
        seen.insert(passport_id.to_string());

        while let Some(current) = queue.pop_front() {
            if let Some(p) = self.passports.get_mut(&current) {
                p.revoked = true;
                revoked_ids.push(current.clone());
            }
            if let Some(kids) = children.get(&current) {
                for kid in kids {
                    if seen.insert(kid.clone()) {
                        queue.push_back(kid.clone());
                    }
                }
            }
        }

        revoked_ids.sort_unstable();
        Ok(revoked_ids)
    }

    /// Walks from `start_id` to the root, verifying existence, acyclicity,
    /// non-revocation, and non-expiration at every node.
    fn verify_chain_active(&self, start_id: &str, now: i64) -> Result<Vec<String>, PassportError> {
        let mut chain: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut current = Some(start_id.to_string());

        while let Some(id) = current {
            if !seen.insert(id.clone()) {
                return Err(PassportError::Internal(format!(
                    "cycle detected in passport chain at {id}"
                )));
            }
            let p = self.passports.get(&id).ok_or_else(|| {
                if chain.is_empty() {
                    PassportError::PassportNotFound(id.clone())
                } else {
                    PassportError::ParentNotFound(id.clone())
                }
            })?;
            if p.revoked {
                return Err(PassportError::Revoked(id));
            }
            if now < p.issued_at {
                return Err(PassportError::InvalidField("clock"));
            }
            if p.expires_at <= now {
                return Err(PassportError::Expired(id));
            }
            chain.push(id);
            current = p.parent_id.clone();
        }

        Ok(chain)
    }
}


// ---------------------------------------------------------------------------
// Owner-only live HTTP routes (#27)
// ---------------------------------------------------------------------------

/// Shared in-memory passport registry attached to the router via `Extension`.
pub type SharedPassportRegistry = Arc<Mutex<PassportRegistry>>;

const MAX_BODY_BYTES: usize = 16 * 1024;
const AUDIT_SESSION: &str = "system";
const AUDIT_TOOL: &str = "agent_passport";

/// Builds the owner-only passport router backed by a fresh in-memory registry
/// scoped to this gateway instance.
///
/// Restarting clears all issued passports (fail closed).
pub fn routes() -> Router<AppState> {
    routes_with(Arc::new(Mutex::new(PassportRegistry::new())))
}

/// Builds the owner-only passport router using the provided shared registry.
pub(crate) fn routes_with(registry: SharedPassportRegistry) -> Router<AppState> {
    Router::new()
        .route("/passports", get(list_passports_handler))
        .route(
            "/passports/issue",
            post(issue_passport_handler).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/passports/{id}/attenuate",
            post(attenuate_passport_handler).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route("/passports/{id}/revoke", post(revoke_passport_handler))
        .route(
            "/passports/{id}/redeem",
            post(redeem_passport_handler).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .layer(Extension(registry))
}

#[derive(Debug, Serialize)]
struct PassportDto {
    id: String,
    parent_id: Option<String>,
    issuer_id: String,
    subject_id: String,
    scopes: Vec<String>,
    max_tokens: u64,
    spent_tokens: u64,
    max_budget_nano_usd: String,
    spent_nano_usd: String,
    issued_at: i64,
    expires_at: i64,
    remaining_depth: u8,
    revoked: bool,
    digest: String,
}

impl From<Passport> for PassportDto {
    fn from(p: Passport) -> Self {
        Self {
            id: p.id,
            parent_id: p.parent_id,
            issuer_id: p.issuer_id,
            subject_id: p.subject_id,
            scopes: p.scopes.into_iter().collect(),
            max_tokens: p.max_tokens,
            spent_tokens: p.spent_tokens,
            max_budget_nano_usd: p.max_budget_nano_usd.to_string(),
            spent_nano_usd: p.spent_nano_usd.to_string(),
            issued_at: p.issued_at,
            expires_at: p.expires_at,
            remaining_depth: p.remaining_depth,
            revoked: p.revoked,
            digest: p.digest,
        }
    }
}

/// Request body for `POST /passports/issue`.
///
/// `issuer_id` is intentionally omitted — it is derived server-side from the
/// authenticated owner principal. `max_budget_nano_usd` is a strict decimal
/// integer string so full `u128` precision survives JSON serialization.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssuePassportReq {
    id: String,
    subject_id: String,
    scopes: Vec<String>,
    max_tokens: u64,
    max_budget_nano_usd: String,
    expires_at: i64,
    remaining_depth: u8,
}

/// Request body for `POST /passports/{id}/attenuate`.
///
/// `max_budget_nano_usd` is a strict decimal integer string for lossless `u128`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttenuatePassportReq {
    child_id: String,
    issuer_id: String,
    subject_id: String,
    scopes: Vec<String>,
    max_tokens: u64,
    max_budget_nano_usd: String,
    expires_at: i64,
    remaining_depth: u8,
}

/// Request body for `POST /passports/{id}/redeem`.
///
/// `budget_nano_usd` is a strict decimal integer string for lossless `u128`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RedeemPassportReq {
    redemption_id: String,
    scope: String,
    tokens: u64,
    budget_nano_usd: String,
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_nano_usd(raw: &str, field: &'static str) -> Result<u128, Response> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            match field {
                "budget_nano_usd" => "Invalid budget_nano_usd value.",
                _ => "Invalid max_budget_nano_usd value.",
            },
        ));
    }
    raw.parse::<u128>().map_err(|_| {
        json_error(
            StatusCode::BAD_REQUEST,
            match field {
                "budget_nano_usd" => "Invalid budget_nano_usd value.",
                _ => "Invalid max_budget_nano_usd value.",
            },
        )
    })
}

fn map_passport_error(err: &PassportError) -> (StatusCode, &'static str) {
    match err {
        PassportError::InvalidField(_) => (StatusCode::BAD_REQUEST, "Invalid passport field."),
        PassportError::SelfApprovalRejected => {
            (StatusCode::FORBIDDEN, "Self-approval is rejected.")
        }
        PassportError::UnauthorizedIssuer => (
            StatusCode::FORBIDDEN,
            "Issuer is not authorized to attenuate this passport.",
        ),
        PassportError::ParentNotFound(_) => (StatusCode::NOT_FOUND, "Parent passport not found."),
        PassportError::PassportNotFound(_) => (StatusCode::NOT_FOUND, "Passport not found."),
        PassportError::Expired(_) => (StatusCode::FORBIDDEN, "Passport has expired."),
        PassportError::Revoked(_) => (StatusCode::FORBIDDEN, "Passport has been revoked."),
        PassportError::DepthExhausted => (
            StatusCode::BAD_REQUEST,
            "Delegation depth exhausted or exceeds maximum.",
        ),
        PassportError::ScopeWidening(_) => (
            StatusCode::FORBIDDEN,
            "Requested scope is not granted by this passport.",
        ),
        PassportError::BudgetWidening(_) => (
            StatusCode::BAD_REQUEST,
            "Requested budget exceeds parent remaining budget.",
        ),
        PassportError::ExpiryWidening => (
            StatusCode::BAD_REQUEST,
            "Requested expiry exceeds parent expiry or is in the past.",
        ),
        PassportError::DuplicatePassport(_) => {
            (StatusCode::CONFLICT, "Passport id already exists.")
        }
        PassportError::ReplayRejected(_) => {
            (StatusCode::CONFLICT, "Redemption id has already been used.")
        }
        PassportError::BudgetExceeded(_) => {
            (StatusCode::TOO_MANY_REQUESTS, "Passport budget exceeded.")
        }
        PassportError::CapacityExceeded(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            "Passport registry capacity exceeded.",
        ),
        PassportError::Internal(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Passport operation failed.",
        ),
    }
}

fn audit_passport(state: &AppState, actor: &str, target: &str, outcome: &str, reason: &str) {
    let _ = state.db.record_audit(
        AUDIT_SESSION,
        actor,
        AUDIT_TOOL,
        target,
        "none",
        None,
        None,
        outcome,
        reason,
    );
}

async fn list_passports_handler(
    OwnerOnly(_owner): OwnerOnly,
    Extension(registry): Extension<SharedPassportRegistry>,
) -> Response {
    let Ok(guard) = registry.lock() else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Passport registry unavailable.",
        );
    };
    let mut passports: Vec<PassportDto> = Vec::new();
    for p in guard.list() {
        passports.push(PassportDto::from(p));
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "passports": passports,
            "persistence": "in_memory",
            "note": "Issued passports are held in memory for this gateway instance. Restarting clears them (fail closed).",
        })),
    )
        .into_response()
}

async fn issue_passport_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(registry): Extension<SharedPassportRegistry>,
    payload: Result<Json<IssuePassportReq>, JsonRejection>,
) -> Response {
    let actor = owner.label();
    let Json(req) = match payload {
        Ok(body) => body,
        Err(rejection) => {
            audit_passport(&state, &actor, "issue", "denied", "invalid_json");
            return json_error(rejection.status(), "Invalid passport request.");
        }
    };
    let max_budget_nano_usd = match parse_nano_usd(&req.max_budget_nano_usd, "max_budget_nano_usd") {
        Ok(v) => v,
        Err(resp) => {
            audit_passport(&state, &actor, "issue", "denied", "invalid_budget");
            return resp;
        }
    };

    let p_req = PassportRequest {
        id: req.id.clone(),
        issuer_id: actor.clone(),
        subject_id: req.subject_id,
        scopes: req.scopes,
        max_tokens: req.max_tokens,
        max_budget_nano_usd,
        expires_at: req.expires_at,
        remaining_depth: req.remaining_depth,
    };

    let result = {
        let Ok(mut guard) = registry.lock() else {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Passport registry unavailable.",
            );
        };
        guard.issue_root(p_req, now_unix_secs())
    };

    match result {
        Ok(passport) => {
            audit_passport(&state, &actor, &passport.id, "allowed", "issued");
            (StatusCode::CREATED, Json(PassportDto::from(passport))).into_response()
        }
        Err(err) => {
            let (status, msg) = map_passport_error(&err);
            audit_passport(&state, &actor, "issue", "denied", msg);
            json_error(status, msg)
        }
    }
}

async fn attenuate_passport_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(registry): Extension<SharedPassportRegistry>,
    Path(parent_id): Path<String>,
    payload: Result<Json<AttenuatePassportReq>, JsonRejection>,
) -> Response {
    let actor = owner.label();
    let Json(req) = match payload {
        Ok(body) => body,
        Err(rejection) => {
            audit_passport(&state, &actor, "attenuate", "denied", "invalid_json");
            return json_error(rejection.status(), "Invalid passport request.");
        }
    };
    let max_budget_nano_usd = match parse_nano_usd(&req.max_budget_nano_usd, "max_budget_nano_usd") {
        Ok(v) => v,
        Err(resp) => {
            audit_passport(&state, &actor, "attenuate", "denied", "invalid_budget");
            return resp;
        }
    };

    let p_req = PassportRequest {
        id: req.child_id,
        issuer_id: req.issuer_id,
        subject_id: req.subject_id,
        scopes: req.scopes,
        max_tokens: req.max_tokens,
        max_budget_nano_usd,
        expires_at: req.expires_at,
        remaining_depth: req.remaining_depth,
    };

    let result = {
        let Ok(mut guard) = registry.lock() else {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Passport registry unavailable.",
            );
        };
        guard.attenuate(&parent_id, p_req, now_unix_secs())
    };

    match result {
        Ok(child) => {
            audit_passport(&state, &actor, &child.id, "allowed", "attenuated");
            (StatusCode::CREATED, Json(PassportDto::from(child))).into_response()
        }
        Err(err) => {
            let (status, msg) = map_passport_error(&err);
            audit_passport(&state, &actor, "attenuate", "denied", msg);
            json_error(status, msg)
        }
    }
}

async fn revoke_passport_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(registry): Extension<SharedPassportRegistry>,
    Path(passport_id): Path<String>,
) -> Response {
    let actor = owner.label();
    let result = {
        let Ok(mut guard) = registry.lock() else {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Passport registry unavailable.",
            );
        };
        guard.revoke_cascade(&passport_id)
    };

    match result {
        Ok(revoked_ids) => {
            let revoked_count = revoked_ids.len();
            audit_passport(&state, &actor, &passport_id, "allowed", "revoked_cascade");
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "revoked_id": passport_id,
                    "revoked_count": revoked_count,
                    "revoked_ids": revoked_ids,
                })),
            )
                .into_response()
        }
        Err(err) => {
            let (status, msg) = map_passport_error(&err);
            audit_passport(&state, &actor, "revoke", "denied", msg);
            json_error(status, msg)
        }
    }
}

async fn redeem_passport_handler(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Extension(registry): Extension<SharedPassportRegistry>,
    Path(passport_id): Path<String>,
    payload: Result<Json<RedeemPassportReq>, JsonRejection>,
) -> Response {
    let actor = owner.label();
    let Json(req) = match payload {
        Ok(body) => body,
        Err(rejection) => {
            audit_passport(&state, &actor, "redeem", "denied", "invalid_json");
            return json_error(rejection.status(), "Invalid passport request.");
        }
    };
    let cost_nano_usd = match parse_nano_usd(&req.budget_nano_usd, "budget_nano_usd") {
        Ok(v) => v,
        Err(resp) => {
            audit_passport(&state, &actor, "redeem", "denied", "invalid_budget");
            return resp;
        }
    };

    let now = now_unix_secs();
    let result = {
        let Ok(mut guard) = registry.lock() else {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Passport registry unavailable.",
            );
        };
        guard
            .verify_scope(&passport_id, &req.scope, now)
            .and_then(|()| {
                guard.redeem_once(&passport_id, &req.redemption_id, req.tokens, cost_nano_usd, now)
            })
    };

    match result {
        Ok(()) => {
            audit_passport(&state, &actor, &passport_id, "allowed", "redeemed");
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "redeemed": true,
                    "passport_id": passport_id,
                    "redemption_id": req.redemption_id,
                    "scope": req.scope,
                    "tokens": req.tokens,
                    "budget_nano_usd": cost_nano_usd.to_string(),
                })),
            )
                .into_response()
        }
        Err(err) => {
            let (status, msg) = map_passport_error(&err);
            audit_passport(&state, &actor, "redeem", "denied", msg);
            json_error(status, msg)
        }
    }
}
