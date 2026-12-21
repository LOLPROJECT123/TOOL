//! Per-install bearer-token authentication + CSRF/origin defense.
//!
//! Threat model: the gateway binds loopback, but any website in the user's
//! browser can still POST to 127.0.0.1. Loopback is not authentication.
//! Every /api and /v1 route therefore requires the per-install token, and
//! state-changing requests carrying a foreign Origin/Referer are rejected
//! outright (CSRF defense in depth, even if a token ever leaks to a page).
//!
//! Root (owner) token, for the CLI and scripts, in order:
//!   1. `HARNESS_TOKEN` environment variable (operator-managed).
//!   2. `<data_dir>/auth-token` file, created on first run with 0600 perms.
//! The root token is never printed or handed out over HTTP. The web UI
//! pairs once with a one-time code (`POST /api/auth/pair`, loopback peers
//! only; code printed on first start, while no browser is paired, or by
//! `harnessd pair`) and gets a revocable owner session.
//! Agents get their own scoped tokens from the owner; see `crate::principal`
//! for how a token maps to a principal and what agents may reach.

use crate::principal::{BodyRule, Principal};
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use std::path::Path;

/// Load the per-install token, generating and persisting one on first run.
/// Returns (token, source) where source is "env" | "file" | "generated".
pub fn load_or_create_token(data_dir: &Path) -> (String, &'static str) {
    if let Ok(t) = std::env::var("HARNESS_TOKEN") {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return (t, "env");
        }
    }
    let path = data_dir.join("auth-token");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim().to_string();
        if existing.len() >= 32 {
            return (existing, "file");
        }
    }
    // 256 bits from two UUIDv4s (OS CSPRNG-backed). Never hardcoded.
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let _ = std::fs::create_dir_all(data_dir);
    if std::fs::write(&path, format!("{}\n", token)).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        (token, "generated")
    } else {
        // Could not persist (read-only data dir): still require auth with an
        // ephemeral token rather than running unauthenticated.
        tracing::warn!("could not persist auth token to {}; using ephemeral token for this run", path.display());
        (token, "generated")
    }
}

/// Constant-time comparison to avoid token-guessing via timing.
pub fn token_matches(presented: &str, expected: &str) -> bool {
    let a = presented.as_bytes();
    let b = expected.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn presented_token(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(t) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
            return Some(t.trim().to_string());
        }
    }
    headers
        .get("x-harness-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
}

/// Host part of a URL, lowercased, without port/brackets. Parsed with the
/// same WHATWG parser reqwest uses (`reqwest::Url`), so the host checked is
/// the host a request would be sent to: `\`, `?` and `#` end the authority
/// exactly as they do for reqwest (`https://paid.example\v1#.local` is
/// `paid.example`, not `….local`).
pub fn url_host(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    let host = u.host_str()?.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Host of a model endpoint, or why it is not acceptable. Stricter than
/// `url_host`: only http(s), and no `?`, `#`, `\` or user:password@ part
/// anywhere, so what is checked, what is shown and what reqwest connects
/// to cannot disagree.
pub fn endpoint_host(url: &str) -> Result<String, String> {
    let raw = url.trim();
    if raw.contains(['?', '#', '\\']) {
        return Err(format!("Endpoint '{}' must not contain '?', '#' or '\\'.", raw));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("Endpoint '{}' must not contain spaces or control characters.", raw));
    }
    let u = reqwest::Url::parse(raw).map_err(|e| format!("Endpoint '{}' is not a valid URL ({}).", raw, e))?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err(format!("Endpoint '{}' must use http or https.", raw));
    }
    if !u.username().is_empty() || u.password().is_some() || raw.split("://").nth(1).map_or(false, |r| r.split('/').next().unwrap_or("").contains('@')) {
        return Err(format!("Endpoint '{}' must not embed credentials.", raw));
    }
    url_host(raw).ok_or_else(|| format!("Endpoint '{}' has no host.", raw))
}

pub fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// DNS-rebinding defense: true if a `Host` header value names this machine
/// by a loopback name or IP literal (`localhost`, `127.0.0.0/8`, `[::1]`),
/// with an optional numeric port. A rebinding attack needs the browser to
/// send the attacker's own domain as Host (e.g. `evil.example:7700`), which
/// this rejects. Any port is accepted: the port is not attacker-controlled
/// in a rebinding attack, and pinning it would break SSH tunnels and local
/// proxies that forward to the gateway from another port.
pub fn is_allowed_host_header(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v.contains(|c: char| matches!(c, '/' | '\\' | '@' | '?' | '#') || c.is_whitespace()) {
        return false;
    }
    let port_ok = |p: Option<&str>| match p {
        None => true,
        Some(p) => !p.is_empty() && p.parse::<u16>().is_ok(),
    };
    let host = if let Some(rest) = v.strip_prefix('[') {
        let Some(end) = rest.find(']') else { return false };
        let after = &rest[end + 1..];
        if !after.is_empty() && !port_ok(after.strip_prefix(':').or(Some(""))) {
            return false;
        }
        rest[..end].to_ascii_lowercase()
    } else {
        let mut it = v.splitn(2, ':');
        let h = it.next().unwrap_or("");
        if !port_ok(it.next()) {
            return false;
        }
        h.to_ascii_lowercase()
    };
    is_loopback_host(&host)
}

fn misdirected_host() -> Response {
    forbidden(
        "Rejected: this request was addressed to a host name that is not this machine (DNS-rebinding defense). Open the UI at 127.0.0.1 or localhost (for example http://127.0.0.1:7700).",
    )
}

/// True if an Origin/Referer value points at this machine (any port, so the
/// Vite dev server on :5173 and the gateway UI on :7700 both qualify).
pub fn is_local_origin(value: &str) -> bool {
    url_host(value).map(|h| is_loopback_host(&h)).unwrap_or(false)
}

fn forbidden(msg: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({
            "error": "Missing, expired or revoked sign-in. Web UI: run `harnessd pair` in a terminal and open the link it prints. Scripts: Authorization: Bearer $HARNESS_TOKEN (see README)."
        })),
    )
        .into_response()
}

/// Auth + CSRF middleware for all /api and /v1 routes.
/// Token-free exemptions: GET /api/auth/bootstrap (retired, answers 410 and
/// hands out nothing) and POST /api/auth/pair (the one-time code is the
/// credential). Both still pass the Host and CSRF checks first. Every other
/// request is mapped to a `Principal`; agents are confined (see below).
pub async fn auth_middleware(
    State(state): State<crate::api::AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let headers = req.headers().clone();

    // DNS-rebinding defense, checked first and also for the bootstrap route:
    // a page on evil.example whose DNS is re-pointed to 127.0.0.1 is
    // "same-origin" to the browser, so Origin/CORS checks do not fire. Its
    // requests still carry `Host: evil.example[:port]`, which is rejected.
    // HTTP/2 carries the host in the URI authority instead of a Host header.
    // A request with neither (in-process callers, raw HTTP/1.0 clients) is not
    // a browser and cannot be a rebinding attack, so it falls through to the
    // token check as before.
    match headers.get(header::HOST) {
        Some(v) => match v.to_str() {
            Ok(h) if is_allowed_host_header(h) => {}
            _ => return misdirected_host(),
        },
        None => {
            if let Some(a) = req.uri().authority() {
                if !is_allowed_host_header(a.as_str()) {
                    return misdirected_host();
                }
            }
        }
    }

    // CSRF defense: state-changing requests must not carry a foreign
    // Origin or Referer. Browsers always send Origin on cross-origin POSTs,
    // so a malicious page is rejected before auth is even considered.
    let state_changing = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    if state_changing {
        for name in [header::ORIGIN, header::REFERER] {
            if let Some(v) = headers.get(&name).and_then(|v| v.to_str().ok()) {
                if !is_local_origin(v) {
                    return forbidden(
                        "Rejected: state-changing request with foreign Origin/Referer (CSRF defense).",
                    );
                }
            }
        }
    }

    // Token-free routes: the retired bootstrap (answers 410, hands out
    // nothing) and pairing (the one-time code is the credential).
    if (path == "/api/auth/bootstrap" && method == Method::GET)
        || (path == "/api/auth/pair" && method == Method::POST)
    {
        return next.run(req).await;
    }

    // Server-derived identity: the token decides who is calling.
    let Some(token) = presented_token(&headers) else {
        return unauthorized();
    };
    let Some(principal) = crate::principal::resolve(&state.db, &state.config.auth_token, &token) else {
        return unauthorized();
    };

    let mut req = req;
    match &principal {
        Principal::Agent(agent) => {
            // Deny by default: agents reach only the allowlisted routes.
            let Some(route) = crate::principal::agent_route(&method, &path) else {
                return forbidden("Agent tokens cannot use this. Ask the owner.");
            };
            if let Some(cap) = route.cap {
                if !agent.caps.contains(&cap) {
                    return forbidden("This agent token does not have permission for this.");
                }
            }
            // Without an OS sandbox, commands run as you and only argument
            // checks stand between them and your files: agents get nothing.
            if matches!(route.body, BodyRule::Exec | BodyRule::ToolCall)
                && !crate::sandbox::active_sandbox_tier().filesystem_confined
            {
                return forbidden(
                    "This computer has no OS sandbox for tools, so agent tokens cannot run tools here. The owner can still run them.",
                );
            }
            if route.body != BodyRule::None {
                let agent = agent.clone();
                let rule = route.body;
                req = match rewrite_body(req, move |b| crate::principal::confine_agent_body(&agent, rule, b)).await {
                    Ok(r) => r,
                    Err(resp) => return resp,
                };
            }
            // #27: charge the token and every ancestor, in one transaction,
            // before anything runs. Out of calls or a database error: 429.
            if route.metered {
                if let Err(e) = crate::principal::delegation::charge_call(&state.db, agent) {
                    return crate::principal::delegation::charge_refusal(agent, &e);
                }
            }
        }
        Principal::Device(device) => {
            // Deny by default: phones reach only DEVICE_ROUTES, each with its scope.
            let Some(route) = crate::principal::device_route(&method, &path) else {
                return forbidden("Phone tokens can only see and decide approvals.");
            };
            if let Some(scope) = route.scope {
                if !device.scopes.contains(&scope) {
                    return forbidden("This phone does not have permission for this. Issue it a new token with that permission.");
                }
            }
        }
        Principal::Owner(_) => {
            if crate::principal::is_exec_route(&method, &path) {
                let owner = principal.clone();
                req = match rewrite_body(req, move |b| {
                    Ok(crate::principal::stamp_owner_body(&owner, b).unwrap_or_else(|| b.to_vec()))
                })
                .await
                {
                    Ok(r) => r,
                    Err(resp) => return resp,
                };
            }
        }
    }
    req.extensions_mut().insert(principal);
    next.run(req).await
}

/// Largest body the identity layer buffers to rewrite (tool calls).
const MAX_REWRITE_BODY: usize = 8 * 1024 * 1024;

async fn rewrite_body(
    req: Request,
    f: impl FnOnce(&[u8]) -> Result<Vec<u8>, Response>,
) -> Result<Request, Response> {
    let (mut parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_REWRITE_BODY).await.map_err(|_| {
        crate::principal::json_error(StatusCode::PAYLOAD_TOO_LARGE, "The request body is too large. Nothing was run.")
    })?;
    let new = f(&bytes)?;
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(header::CONTENT_LENGTH, header::HeaderValue::from(new.len()));
    Ok(Request::from_parts(parts, axum::body::Body::from(new)))
}

/// GET /api/auth/bootstrap — retired. It used to hand the root token to any
/// local process that asked. Browsers now pair once with a one-time code.
pub async fn auth_bootstrap() -> Response {
    (
        StatusCode::GONE,
        Json(serde_json::json!({
            "error": "This window is not paired yet. In a terminal, run `harnessd pair` and open the link it prints (it works once, for 10 minutes)."
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_compare_is_exact() {
        assert!(token_matches("abc123", "abc123"));
        assert!(!token_matches("abc124", "abc123"));
        assert!(!token_matches("abc1234", "abc123"));
        assert!(!token_matches("", "abc123"));
    }

    #[test]
    fn local_origin_detection() {
        assert!(is_local_origin("http://127.0.0.1:7700"));
        assert!(is_local_origin("http://localhost:5173"));
        assert!(is_local_origin("http://[::1]:7700/chat"));
        assert!(!is_local_origin("https://evil.example"));
        assert!(!is_local_origin("http://127.0.0.1.evil.example"));
        assert!(!is_local_origin("http://evil.example@127.0.0.1.evil.example"));
        assert!(!is_local_origin("null"));
    }

    #[test]
    fn host_header_allowlist() {
        for ok in [
            "127.0.0.1:7700",
            "127.0.0.1",
            "localhost:7700",
            "LOCALHOST:5173",
            "127.0.0.1:5173",
            "127.5.6.7:7700",
            "[::1]:7700",
            "[::1]",
            "localhost:9000", // SSH tunnel / local proxy on another port
        ] {
            assert!(is_allowed_host_header(ok), "should allow {ok}");
        }
        for bad in [
            "evil.example",
            "evil.example:7700",
            "127.0.0.1.evil.example:7700",
            "localhost.evil.example",
            "attacker.localhost:7700",
            "192.168.1.10:7700",
            "0.0.0.0:7700",
            "[::ffff:127.0.0.1]:7700",
            "127.0.0.1:7700:1",
            "127.0.0.1:notaport",
            "127.0.0.1:",
            "[::1]x",
            "user@127.0.0.1:7700",
            "127.0.0.1/evil",
            "",
            " ",
        ] {
            assert!(!is_allowed_host_header(bad), "should reject {bad:?}");
        }
    }

    const TOKEN: &str = "test-token-0123456789abcdef0123456789";

    fn test_app(dir: &std::path::Path) -> axum::Router {
        use std::sync::{Arc, RwLock};
        let mut cfg = crate::config::GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = TOKEN.into();
        let state = crate::api::AppState {
            db: crate::db::Database::open(&cfg.db_path).unwrap(),
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            config: cfg,
            vault: crate::providers::SecretVault::default(),
            warm_pool: crate::runtime::WarmPool::new(1),
            discovery: Arc::new(RwLock::new(None)),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: crate::fleet::FleetState::default(),
            agents: crate::agents::AgentState::default(),
            messaging: crate::messaging::MessagingState::default(),
            blackboard: crate::blackboard::BlackboardState::default(),
            offline: crate::offline::OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            inbox: crate::inbox::InboxState::open(&dir.join("a.db"), TOKEN).unwrap(),
        };
        crate::api::build_router(state)
    }

    async fn status_for(app: &axum::Router, uri: &str, host: Option<&str>, extra: &[(&str, &str)]) -> StatusCode {
        use tower::ServiceExt;
        let mut b = axum::http::Request::get(uri).header("authorization", format!("Bearer {}", TOKEN));
        if let Some(h) = host {
            b = b.header("host", h);
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        app.clone()
            .oneshot(b.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    /// DNS rebinding: evil.example re-pointed at 127.0.0.1 is same-origin to
    /// the browser, so only the Host header gives it away.
    #[tokio::test]
    async fn rebinding_host_rejected_on_api_v1_and_bootstrap() {
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path());

        for uri in ["/api/health", "/api/sessions", "/v1/models"] {
            assert_eq!(status_for(&app, uri, Some("evil.example:7700"), &[]).await, StatusCode::FORBIDDEN, "{uri}");
        }
        // Bootstrap (the token handout) is rejected before the handler runs.
        assert_eq!(
            status_for(&app, "/api/auth/bootstrap", Some("evil.example:7700"), &[("x-harness-bootstrap", "1")]).await,
            StatusCode::FORBIDDEN
        );
        // HTTP/2-style absolute URI authority is checked too.
        assert_eq!(
            status_for(&app, "http://evil.example:7700/api/health", None, &[]).await,
            StatusCode::FORBIDDEN
        );
    }

    /// Gateway-served UI, Vite dev proxy (changeOrigin rewrites Host to the
    /// target), direct Vite host, IPv6 loopback, CLI/curl, and in-process
    /// callers without a Host header all keep working.
    #[tokio::test]
    async fn loopback_hosts_still_work() {
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path());
        for host in [Some("127.0.0.1:7700"), Some("localhost:7700"), Some("localhost:5173"), Some("[::1]:7700"), None] {
            assert_eq!(status_for(&app, "/api/health", host, &[]).await, StatusCode::OK, "{host:?}");
        }
        assert_eq!(
            status_for(&app, "http://127.0.0.1:7700/api/health", None, &[]).await,
            StatusCode::OK
        );
    }
}
