//! Egress credential proxy (#37): an agent asks the gateway to call an
//! outside API; the gateway adds the API key at the last moment, so the
//! agent never sees it.
//!
//! How it is controlled:
//! - The owner stores the key with the existing keys route as provider
//!   `egress:<name>` (OS keychain, or memory when there is none; never the
//!   database). Only `egress:` names can be used here, so a manifest cannot
//!   send the gateway's own model-provider keys anywhere.
//! - A manifest entry says exactly where that key may go: one host
//!   (`host[:port]`), which methods, which path prefixes, which header, and
//!   which agents. The owner asks for an approval of the entry
//!   (`POST /api/egress/manifest/request`); the approval is bound to the
//!   SHA-256 of every field. The owner approves it in the approvals list
//!   with its code, then registers the same entry with the approval id.
//!   Any changed field gives another hash and registration fails.
//! - Entries live in the database settings table (no route writes that
//!   key) and survive restarts.
//! - Each request: agent must hold `egress.proxy` and be listed in the
//!   entry; the session must exist; a privacy level that does not allow the
//!   internet (gateway lock or the session's) refuses every non-loopback host
//!   before any lookup or key read; secrets, the canary and e-mail addresses in the URL path,
//!   the query (raw and every percent-decoded layer, at most 4; more is
//!   refused) or the body are refused before anything is logged, and the
//!   refusal never quotes them; the egress check logs the attempt (host
//!   only); the host name is
//!   looked up once, every address must be public, and the answer is pinned;
//!   no proxy, no redirects, https unless a literal loopback address.
//!   The response is capped at 1 MiB, every form of the key is removed and
//!   no response headers are returned. Successes and refusals are audited
//!   without body or key.
//! - A model provider's API cannot be named (`model_hosts`), so the
//!   spending limits count the calls; checked when an entry is requested or
//!   registered and again on every use.
//! - A model behind a loopback address must run on this computer
//!   (`loopback`).
//!
//! Limits: a key the upstream echoes in some other encoding (e.g. split,
//! hex, inside a larger base64 blob) is not caught. The same holds for
//! outbound text: a secret the agent base64- or hex-encodes into the URL
//! or body is not recognized. The e-mail check is a simple pattern.

pub mod handoff;
mod loopback;
mod model_hosts;
pub mod net;

use crate::db::{Database, GrantOutcome};
use crate::principal::{json_error, Cap, OwnerOnly, Principal};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Settings key holding the registered entries. No settings route writes it.
pub const SETTINGS_KEY: &str = "egress.credential_manifest";
/// Approvals for manifest entries are filed under this session id.
pub const APPROVAL_SESSION: &str = "egress-manifest";
pub const APPROVAL_RISK: &str = "high";
pub const APPROVAL_TTL_MINUTES: i64 = 10;
pub const SECRET_PREFIX: &str = "egress:";
pub const AUDIT_TOOL: &str = "egress.proxy";
const ALLOWED_METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
const MAX_BODY_BYTES: usize = 256 * 1024;
const MIN_SECRET_LEN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressManifestEntry {
    /// Name of the entry: 1-64 of a-z 0-9 - _ .
    pub id: String,
    /// Exact `host` or `host:port`, lowercase.
    pub host: String,
    pub allowed_methods: Vec<String>,
    /// Each starts with '/'; a request path must equal one or continue it at a '/'.
    pub allowed_path_prefixes: Vec<String>,
    pub inject_header_name: String,
    #[serde(default)]
    pub inject_header_prefix: String,
    /// `egress:<name>`, the provider name used with the keys route.
    pub vault_secret_ref: String,
    /// Agent ids (from their tokens) that may use this entry.
    pub allowed_agents: Vec<String>,
}

type R<T> = std::result::Result<T, (StatusCode, String)>;

fn bad(msg: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, msg.into())
}
fn forbid(msg: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::FORBIDDEN, msg.into())
}
fn internal(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn name_ok(s: &str, max: usize, extra: &[char]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.') || extra.contains(&c))
}

/// The shape of the `<name>` in a rule's `egress:<name>` key. The key stores
/// go by it too.
pub(crate) fn secret_name_ok(name: &str) -> bool {
    name_ok(name, 64, &[])
}

fn header_ok(name: &str) -> bool {
    let Ok(h) = axum::http::HeaderName::from_bytes(name.as_bytes()) else { return false };
    let lower = h.as_str();
    !(matches!(lower, "host" | "content-length" | "transfer-encoding" | "connection" | "te" | "upgrade" | "keep-alive" | "trailer")
        || lower.starts_with("proxy-"))
}

/// Does the entry let a request reach a model provider's API: a known
/// provider's, or an internet address saved for a small-job model?
fn reaches_a_provider(db: &Database, e: &EgressManifestEntry) -> anyhow::Result<bool> {
    let own: Vec<reqwest::Url> = crate::spend::slots::list(db)?
        .into_iter()
        .filter_map(|s| {
            let ep = s.endpoint?;
            (crate::providers::destination(&s.provider, Some(&ep)) == crate::providers::Destination::Internet).then_some(ep)
        })
        .filter_map(|ep| crate::providers::parse_endpoint(&ep).ok())
        .collect();
    Ok(e.allowed_path_prefixes.iter().any(|p| {
        model_hosts::reaches_model_api(&e.host, p) || own.iter().any(|url| model_hosts::reaches_address(&e.host, p, url))
    }))
}

fn not_a_provider(db: &Database, e: &EgressManifestEntry) -> R<()> {
    match reaches_a_provider(db, e).map_err(internal)? {
        true => Err(bad(model_hosts::REFUSAL)),
        false => Ok(()),
    }
}

/// Check an entry. `gateway_port` is refused for loopback hosts.
pub fn validate_entry(e: &EgressManifestEntry, gateway_port: u16) -> R<()> {
    if !name_ok(&e.id, 64, &[]) {
        return Err(bad("id must be 1-64 characters: lowercase letters, digits, '-', '_', '.'."));
    }
    // host[:port] exactly, lowercase, nothing else.
    let parsed = reqwest::Url::parse(&format!("http://{}/", e.host)).map_err(|_| bad("host must be a host name or address, optionally with :port."))?;
    let rebuilt = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{}:{}", h, p),
        (Some(h), None) => h.to_string(),
        _ => String::new(),
    };
    if e.host.is_empty() || rebuilt != e.host || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad("host must be exactly host or host:port, in lowercase, with nothing else."));
    }
    let checked = net::check_url(&format!("http://{}/", e.host)).map_err(|err| bad(err.to_string()))?;
    if net::literal_loopback(&checked.host) && checked.port == gateway_port {
        return Err(bad("A manifest cannot point at the gateway itself."));
    }
    if e.allowed_methods.is_empty() {
        return Err(bad("allowed_methods must list at least one method."));
    }
    for (i, m) in e.allowed_methods.iter().enumerate() {
        if !ALLOWED_METHODS.contains(&m.as_str()) {
            return Err(bad(format!("allowed_methods may contain only {}, in capitals.", ALLOWED_METHODS.join(", "))));
        }
        if e.allowed_methods[..i].contains(m) {
            return Err(bad("allowed_methods lists a method twice."));
        }
    }
    if e.allowed_path_prefixes.is_empty() {
        return Err(bad("allowed_path_prefixes must list at least one path prefix."));
    }
    for p in &e.allowed_path_prefixes {
        let bad_char = p.contains(['%', '\\', '?', '#']) || p.chars().any(|c| c.is_control() || c.is_whitespace());
        if !p.starts_with('/') || bad_char || p.split('/').any(|s| s == "." || s == "..") || p.len() > 512 {
            return Err(bad(format!(
                "Path prefix '{}' must start with '/' and must not contain %, \\, ?, #, spaces or '.'/'..' segments.",
                p
            )));
        }
    }
    if !header_ok(&e.inject_header_name) {
        return Err(bad("inject_header_name must be a valid header name, not Host, Content-Length, Transfer-Encoding, Connection, TE, Upgrade or Proxy-*."));
    }
    if axum::http::HeaderValue::from_str(&e.inject_header_prefix).is_err() || e.inject_header_prefix.len() > 64 {
        return Err(bad("inject_header_prefix must be short plain text (for example \"Bearer \")."));
    }
    match e.vault_secret_ref.strip_prefix(SECRET_PREFIX) {
        Some(n) if secret_name_ok(n) => {}
        _ => {
            return Err(bad(format!(
                "vault_secret_ref must be '{}<name>' (lowercase letters, digits, '-', '_', '.'). Store the key first as that provider name.",
                SECRET_PREFIX
            )))
        }
    }
    if e.allowed_agents.is_empty() {
        return Err(bad("allowed_agents must list at least one agent id."));
    }
    for a in &e.allowed_agents {
        let ok = !a.is_empty() && a.len() <= 64 && a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
        if !ok {
            return Err(bad("Each allowed agent id must be 1-64 characters: letters, digits, '-', '_', '.', ':'."));
        }
    }
    Ok(())
}

/// SHA-256 of the canonical JSON of every field, with a domain tag.
pub fn manifest_hash(e: &EgressManifestEntry) -> String {
    let canonical = json!({
        "allowed_agents": e.allowed_agents,
        "allowed_methods": e.allowed_methods,
        "allowed_path_prefixes": e.allowed_path_prefixes,
        "host": e.host,
        "id": e.id,
        "inject_header_name": e.inject_header_name,
        "inject_header_prefix": e.inject_header_prefix,
        "vault_secret_ref": e.vault_secret_ref,
    });
    let text = format!("harness.egress_manifest.v1\n{}", canonical);
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

/// What the owner reads in the approvals list: every field.
pub fn approval_summary(e: &EgressManifestEntry, hash: &str) -> String {
    let loopback = net::check_url(&format!("http://{}/", e.host)).map(|c| net::literal_loopback(&c.host)).unwrap_or(false);
    let scheme = if loopback { "http or https" } else { "https" };
    format!(
        "Egress key use '{}': add the key stored as '{}' in header '{}' with prefix {:?} to {} requests ({}) to host '{}' under paths [{}], for agents [{}]. Manifest SHA-256 {}.",
        e.id,
        e.vault_secret_ref,
        e.inject_header_name,
        e.inject_header_prefix,
        e.allowed_methods.join(", "),
        scheme,
        e.host,
        e.allowed_path_prefixes.join(", "),
        e.allowed_agents.join(", "),
        hash
    )
}

/// Registered entries (empty when none). A damaged value reads as empty.
pub fn load(db: &Database) -> anyhow::Result<Vec<EgressManifestEntry>> {
    Ok(match db.get_setting(SETTINGS_KEY)? {
        Some((v, _)) => serde_json::from_value(v.get("entries").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
        None => Vec::new(),
    })
}

/// Read-modify-write under the database lock.
fn update(db: &Database, f: impl FnOnce(&mut Vec<EgressManifestEntry>) -> bool) -> anyhow::Result<bool> {
    db.with_conn(|c| {
        let cur: Option<String> = c
            .query_row("SELECT value_json FROM settings WHERE key = ?1", params![SETTINGS_KEY], |r| r.get(0))
            .optional()?;
        let mut entries: Vec<EgressManifestEntry> = cur
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| serde_json::from_value(v.get("entries").cloned().unwrap_or(Value::Null)).ok())
            .unwrap_or_default();
        let changed = f(&mut entries);
        if changed {
            let v = json!({ "entries": entries });
            c.execute(
                "INSERT INTO settings (key, value_json, pinned, updated_at) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, pinned = 1, updated_at = excluded.updated_at",
                params![SETTINGS_KEY, v.to_string(), chrono::Utc::now().to_rfc3339()],
            )?;
        }
        Ok(changed)
    })
}

/// Open an approval for `e`. Returns the public record (never the code).
pub fn request_approval(db: &Database, e: &EgressManifestEntry, gateway_port: u16, requested_by: &str) -> R<(Value, String)> {
    not_a_provider(db, e)?;
    validate_entry(e, gateway_port)?;
    let hash = manifest_hash(e);
    let expires = (chrono::Utc::now() + chrono::Duration::minutes(APPROVAL_TTL_MINUTES)).to_rfc3339();
    // The code is dropped here: the owner reads it from the approvals list.
    let (public, _code) = db
        .create_pending_requested_approval(APPROVAL_SESSION, &approval_summary(e, &hash), Some(&hash), APPROVAL_RISK, &expires, requested_by)
        .map_err(internal)?;
    Ok((public, hash))
}

/// Register `e` by using up an owner-approved approval for exactly `e`.
pub fn register(db: &Database, e: &EgressManifestEntry, approval_id: &str, gateway_port: u16) -> R<String> {
    not_a_provider(db, e)?;
    validate_entry(e, gateway_port)?;
    let hash = manifest_hash(e);
    match db.consume_granted_approval(approval_id, APPROVAL_SESSION, &hash).map_err(internal)? {
        GrantOutcome::Consumed { .. } => {}
        GrantOutcome::Pending => return Err(forbid("The approval has not been approved yet. Approve it in the approvals list first.")),
        GrantOutcome::Denied => return Err(forbid("The approval was denied.")),
        GrantOutcome::Expired => return Err(forbid("The approval has expired. Request a new one.")),
        GrantOutcome::AlreadyUsed => return Err(forbid("The approval was already used. Each approval registers one entry once.")),
        GrantOutcome::Mismatch => return Err(forbid("The approval was given for a different entry. Every field must match what was approved.")),
        GrantOutcome::NotFound => return Err(forbid("No approval has this id.")),
    }
    let entry = e.clone();
    update(db, move |entries| {
        entries.retain(|x| x.id != entry.id);
        entries.push(entry);
        true
    })
    .map_err(internal)?;
    Ok(hash)
}

pub fn remove(db: &Database, id: &str) -> anyhow::Result<bool> {
    update(db, |entries| {
        let n = entries.len();
        entries.retain(|x| x.id != id);
        entries.len() != n
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressProxyRequest {
    pub session_id: String,
    pub manifest_id: String,
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub body: Option<String>,
    /// One of application/json, text/plain, application/x-www-form-urlencoded.
    #[serde(default)]
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EgressProxyResponse {
    pub status: u16,
    pub body: String,
    pub body_truncated: bool,
    pub key_copies_removed: usize,
}

/// Everything the proxy needs from the gateway, so tests can supply it.
pub struct ProxyEnv<'a> {
    pub db: &'a Database,
    pub gateway_port: u16,
    pub resolver: &'a dyn net::Resolve,
    pub secret: &'a (dyn Fn(&str) -> Option<String> + Send + Sync),
}

/// What a level that keeps a call on this computer says: of another host, and
/// of a route on this computer that could leave it. `class` is the session's
/// own level, so Airplane Mode is named only where that level would allow it.
fn refusals(db: &Database, session_class: &str, who: &Principal) -> (crate::privacy::Cause, String, String) {
    let class = crate::privacy::chosen(&[session_class]);
    let cause = crate::privacy::cause(db, crate::privacy::Of::Chat, &class, class != crate::privacy::API_OK);
    // Only the owner can change a switch, or be told where one is set.
    let owner = matches!(who, Principal::Owner(_));
    (cause, loopback::host_refusal(cause, owner), loopback::route_refusal_for(cause, owner))
}

fn audit(db: &Database, session: &str, actor: &str, what: &str, outcome: &str, reason: &str) {
    let _ = db.record_audit(session, actor, AUDIT_TOOL, what, "none", None, None, outcome, reason);
}

/// Run one proxied request. Every refusal after the session is known is
/// written to the audit log.
pub async fn proxy(env: &ProxyEnv<'_>, who: &Principal, req: &EgressProxyRequest) -> R<EgressProxyResponse> {
    let actor = who.label();
    let session = env
        .db
        .get_session(&req.session_id)
        .map_err(internal)?
        .ok_or_else(|| forbid("session_id is not a known chat session."))?;
    let entries = load(env.db).map_err(internal)?;
    let found = entries.into_iter().find(|x| x.id == req.manifest_id);
    // Only fixed or owner-registered values are written to the audit log;
    // the request's own text could carry a secret.
    let method_label = if ALLOWED_METHODS.contains(&req.method.as_str()) { req.method.as_str() } else { "(other method)" };
    let manifest_label = if found.is_some() { req.manifest_id.as_str() } else { "(unknown id)" };
    let what = format!("{} manifest={}", method_label, manifest_label);
    let deny = |status: StatusCode, msg: String| {
        audit(env.db, &session.id, &actor, &what, "denied", &msg);
        (status, msg)
    };

    // The extractor already refuses phones; `proxy` is also callable directly.
    if matches!(who, Principal::Device(_)) {
        return Err(deny(StatusCode::FORBIDDEN, "Phone tokens cannot use the egress proxy.".into()));
    }
    if let Principal::Agent(a) = who {
        if !a.caps.contains(&Cap::EgressProxy) {
            return Err(deny(StatusCode::FORBIDDEN, "This agent token lacks the egress.proxy permission.".into()));
        }
    }
    let Some(entry) = found else {
        return Err(deny(StatusCode::FORBIDDEN, "No registered manifest entry has this id.".into()));
    };
    if let Principal::Agent(a) = who {
        if !entry.allowed_agents.iter().any(|x| *x == a.agent_id) {
            return Err(deny(StatusCode::FORBIDDEN, "This agent is not listed in the manifest entry.".into()));
        }
    }
    // Entries registered earlier are judged on every use.
    match reaches_a_provider(env.db, &entry) {
        Ok(false) => {}
        Ok(true) => return Err(deny(StatusCode::FORBIDDEN, model_hosts::REFUSAL.into())),
        Err(_) => return Err(deny(StatusCode::INTERNAL_SERVER_ERROR, "Your saved model addresses could not be read, so nothing was sent.".into())),
    }
    if validate_entry(&entry, env.gateway_port).is_err() {
        return Err(deny(StatusCode::FORBIDDEN, "The stored manifest entry is not valid; register it again.".into()));
    }
    let c = net::check_url(&req.url).map_err(|e| deny(StatusCode::FORBIDDEN, e.to_string()))?;
    if c.host_port != entry.host {
        return Err(deny(StatusCode::FORBIDDEN, format!("The manifest entry allows host '{}' only.", entry.host)));
    }
    if !entry.allowed_methods.iter().any(|m| *m == req.method) {
        return Err(deny(StatusCode::FORBIDDEN, format!("The manifest entry allows only {}.", entry.allowed_methods.join(", "))));
    }
    if !entry.allowed_path_prefixes.iter().any(|p| net::prefix_allows(p, &c.path)) {
        return Err(deny(StatusCode::FORBIDDEN, "The manifest entry does not allow this path.".into()));
    }
    let loopback = net::literal_loopback(&c.host);
    if !loopback && c.url.scheme() != "https" {
        return Err(deny(StatusCode::FORBIDDEN, "Only https is allowed, except to a literal loopback address.".into()));
    }
    let body = req.body.clone().unwrap_or_default();
    if body.len() > MAX_BODY_BYTES {
        return Err(deny(StatusCode::PAYLOAD_TOO_LARGE, "The request body is larger than 256 KB.".into()));
    }
    let content_type = match req.content_type.as_deref() {
        None => None,
        Some(t @ ("application/json" | "text/plain" | "application/x-www-form-urlencoded")) => Some(t),
        Some(_) => return Err(deny(StatusCode::BAD_REQUEST, "content_type must be application/json, text/plain or application/x-www-form-urlencoded.".into())),
    };

    // Outbound content check, before anything about this request is logged
    // or sent: the path and query (raw and every percent-decoded layer)
    // and the body must hold no secret, canary or e-mail address. The
    // refusal messages and audit rows never quote the request's text.
    let url_text = net::url_scan_text(&c.path, c.query.as_deref()).map_err(|e| deny(StatusCode::FORBIDDEN, e.to_string()))?;
    let outbound = format!("{}\n{}\n{}", url_text, body, body.replace(['&', '=', '?'], " "));
    if crate::egress::contains_canary(&outbound) {
        return Err(deny(StatusCode::FORBIDDEN, "The request contains the workspace canary secret. Nothing was sent.".into()));
    }
    if crate::egress::redact_secrets_and_pii(&outbound).1 > 0 || crate::sandbox::redact_persisted(&outbound) != outbound {
        return Err(deny(StatusCode::FORBIDDEN, "The URL, query or body contains something that looks like a secret. Nothing was sent.".into()));
    }
    if net::has_email(&outbound) {
        return Err(deny(StatusCode::FORBIDDEN, "The URL, query or body contains an e-mail address. Nothing was sent.".into()));
    }

    // The privacy level (the gateway lock or this session's), before any
    // lookup or key read. Loopback stays allowed (it is this computer).
    let class = crate::privacy::effective(env.db, &[&session.privacy_class]);
    let internet = crate::privacy::may_send(&class, crate::providers::Destination::Internet, false);
    let (cause, host_refusal, route_refusal) = refusals(env.db, &session.privacy_class, who);
    let blocked = !internet && !loopback;

    // The egress check logs every attempt (egress_log: host, size and
    // reason only) and re-checks the canary and the host.
    let check = crate::egress::check_egress_because(
        env.db,
        &crate::egress::EgressCheckRequest {
            session_id: session.id.clone(),
            agent_or_model: actor.clone(),
            destination: format!("{}://{}{}", c.url.scheme(), c.host_port, c.path),
            payload_preview: outbound.clone(),
            allowlist: vec![c.host_port.split(':').next().unwrap_or("").to_string()],
            airplane_mode: blocked,
        },
        // The log names the cause the answer names.
        Some(cause),
    )
    .map_err(internal)?;
    if blocked {
        return Err(deny(StatusCode::FORBIDDEN, host_refusal));
    }
    if check.canary_hit {
        return Err(deny(StatusCode::FORBIDDEN, "The request contains the workspace canary secret. Nothing was sent.".into()));
    }
    if !check.allowed {
        return Err(deny(StatusCode::FORBIDDEN, check.reason));
    }
    if check.redactions_applied > 0 {
        return Err(deny(StatusCode::FORBIDDEN, "The URL, query or body contains something that looks like a secret. Nothing was sent.".into()));
    }

    let addrs = net::allowed_addrs(&c, env.resolver, env.gateway_port).map_err(|e| deny(StatusCode::FORBIDDEN, e.to_string()))?;

    if !entry.vault_secret_ref.starts_with(SECRET_PREFIX) {
        return Err(deny(StatusCode::FORBIDDEN, "The manifest key name is not an egress key.".into()));
    }
    // Keep this directly before the send.
    if loopback {
        let origin = format!("{}://{}", c.url.scheme(), c.host_port);
        loopback::check(&loopback::Request {
            origin: &origin,
            path: &c.path,
            method: &req.method,
            body: req.body.as_deref(),
            content_type,
            keep_here: (!internet).then_some(route_refusal.as_str()),
        })
        .await
        .map_err(|msg| deny(StatusCode::FORBIDDEN, msg))?;
    }
    let secret = match (env.secret)(&entry.vault_secret_ref) {
        Some(s) if s.len() >= MIN_SECRET_LEN => s,
        Some(_) => return Err(deny(StatusCode::FORBIDDEN, "The stored key is shorter than 8 characters; it cannot be removed from responses reliably.".into())),
        None => return Err(deny(StatusCode::FORBIDDEN, format!("No key is stored as '{}'. Store it with the keys route first.", entry.vault_secret_ref))),
    };
    let header_value = format!("{}{}", entry.inject_header_prefix, secret);
    let forms = net::secret_forms(&secret, &header_value);

    let client = net::pinned_client(&c.host, &addrs).map_err(|e| deny(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|_| deny(StatusCode::BAD_REQUEST, "Unknown method.".into()))?;
    let mut hv = reqwest::header::HeaderValue::from_str(&header_value)
        .map_err(|_| deny(StatusCode::FORBIDDEN, "The stored key cannot be sent in a header.".into()))?;
    hv.set_sensitive(true);
    let mut builder = client.request(method, c.url.clone()).header(entry.inject_header_name.as_str(), hv);
    if let Some(t) = content_type {
        builder = builder.header(reqwest::header::CONTENT_TYPE, t);
    }
    if req.body.is_some() {
        builder = builder.body(body);
    }
    // The second look: the lock may have been turned on while the name was
    // looked up, the engine asked and the key read.
    let now = crate::privacy::effective(env.db, &[&session.privacy_class]);
    if internet && !crate::privacy::may_send(&now, crate::providers::Destination::Internet, false) {
        let (_, host_refusal, route_refusal) = refusals(env.db, &session.privacy_class, who);
        if !loopback {
            return Err(deny(StatusCode::FORBIDDEN, host_refusal));
        }
        loopback::check(&loopback::Request {
            origin: &format!("{}://{}", c.url.scheme(), c.host_port),
            path: &c.path,
            method: &req.method,
            body: req.body.as_deref(),
            content_type,
            keep_here: Some(route_refusal.as_str()),
        })
        .await
        .map_err(|msg| deny(StatusCode::FORBIDDEN, msg))?;
    }
    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => {
            // reqwest errors may quote the URL, never headers; scrub anyway.
            let (msg, _) = net::scrub(&format!("The request failed: {}", e.without_url()), &forms);
            return Err(deny(StatusCode::BAD_GATEWAY, msg));
        }
    };
    let status = resp.status().as_u16();
    let (bytes, truncated) = net::read_capped(resp).await;
    let (body, removed) = net::scrub_response(&bytes, truncated, &forms);
    audit(
        env.db,
        &session.id,
        &actor,
        &format!("{} {}{}", req.method, c.host_port, c.path),
        "allowed",
        &format!("manifest={} status={} bytes={} key_copies_removed={}", entry.id, status, body.len(), removed),
    );
    Ok(EgressProxyResponse { status, body, body_truncated: truncated, key_copies_removed: removed })
}

// ---------------------------------------------------------------------------
// Routes (nested under /api)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<crate::api::AppState> {
    Router::new()
        .route("/egress/manifest", get(list_handler).post(register_handler))
        .route("/egress/manifest/request", post(request_handler))
        .route("/egress/manifest/{id}", delete(remove_handler))
        .route("/egress/proxy", post(proxy_handler))
        .route("/egress/handoff", post(handoff_handler))
}

fn err(e: (StatusCode, String)) -> Response {
    json_error(e.0, &e.1)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestReq {
    entry: EgressManifestEntry,
}

async fn request_handler(OwnerOnly(owner): OwnerOnly, State(state): State<crate::api::AppState>, Json(req): Json<RequestReq>) -> Response {
    // Server-derived requester (always `owner` here: the route is owner-only).
    match request_approval(&state.db, &req.entry, state.config.port, &owner.binding_actor()) {
        Ok((approval, hash)) => (
            StatusCode::CREATED,
            Json(json!({
                "approval": approval,
                "manifest_sha256": hash,
                "next": "Approve it in the approvals list (owner), then send the same entry to POST /api/egress/manifest with this approval id.",
            })),
        )
            .into_response(),
        Err(e) => err(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterReq {
    entry: EgressManifestEntry,
    approval_id: String,
}

async fn register_handler(OwnerOnly(owner): OwnerOnly, State(state): State<crate::api::AppState>, Json(req): Json<RegisterReq>) -> Response {
    match register(&state.db, &req.entry, &req.approval_id, state.config.port) {
        Ok(hash) => {
            audit(&state.db, APPROVAL_SESSION, &owner.label(), &format!("register manifest={}", req.entry.id), "allowed", &format!("approval={} sha256={}", req.approval_id, hash));
            Json(json!({ "ok": true, "entry": req.entry, "manifest_sha256": hash })).into_response()
        }
        Err(e) => err(e),
    }
}

async fn list_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>) -> Response {
    match load(&state.db) {
        Ok(entries) => {
            let rows: Vec<Value> = entries
                .iter()
                .map(|e| {
                    let mut row = json!({ "entry": e, "manifest_sha256": manifest_hash(e), "key_stored": state.vault.get_key(&e.vault_secret_ref).is_some() });
                    if matches!(reaches_a_provider(&state.db, e), Ok(true)) {
                        row["note"] = json!("This address belongs to an AI model provider, so this entry isn't used any more. Add it under providers instead.");
                    }
                    row
                })
                .collect();
            Json(json!({ "entries": rows })).into_response()
        }
        Err(e) => err(internal(e)),
    }
}

async fn remove_handler(OwnerOnly(owner): OwnerOnly, State(state): State<crate::api::AppState>, Path(id): Path<String>) -> Response {
    match remove(&state.db, &id) {
        Ok(true) => {
            audit(&state.db, APPROVAL_SESSION, &owner.label(), &format!("remove manifest={}", id), "allowed", "removed");
            Json(json!({ "ok": true, "removed": id })).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "No manifest entry has this id."),
        Err(e) => err(internal(e)),
    }
}

async fn proxy_handler(who: Principal, State(state): State<crate::api::AppState>, Json(req): Json<EgressProxyRequest>) -> Response {
    let resolver = net::resolver();
    let vault = state.vault.clone();
    let secret = move |name: &str| if name.starts_with(SECRET_PREFIX) { vault.get_key(name) } else { None };
    let env = ProxyEnv { db: &state.db, gateway_port: state.config.port, resolver: resolver.as_ref(), secret: &secret };
    match proxy(&env, &who, &req).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => err(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffReq {
    repo_path: String,
    trusted_base_sha: String,
    head_sha: String,
}

async fn handoff_handler(_o: OwnerOnly, State(state): State<crate::api::AppState>, Json(req): Json<HandoffReq>) -> Response {
    let ws = state.config.data_dir.join("workspace");
    let res = tokio::task::spawn_blocking(move || {
        let repo = handoff::confine_repo(&ws, &req.repo_path)?;
        handoff::file_list(&repo, &req.trusted_base_sha, &req.head_sha)
    })
    .await;
    match res {
        Ok(Ok(list)) => Json(list).into_response(),
        Ok(Err(e)) => json_error(StatusCode::BAD_REQUEST, &e.to_string()),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests;
