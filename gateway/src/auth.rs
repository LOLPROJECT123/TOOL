//! Per-install bearer-token authentication + CSRF/origin defense.
//!
//! Threat model: the gateway binds loopback, but any website in the user's
//! browser can still POST to 127.0.0.1. Loopback is not authentication.
//! Every /api and /v1 route therefore requires the per-install token, and
//! state-changing requests carrying a foreign Origin/Referer are rejected
//! outright (CSRF defense in depth, even if a token ever leaks to a page).
//!
//! Token provisioning, in order:
//!   1. `HARNESS_TOKEN` environment variable (operator-managed).
//!   2. `<data_dir>/auth-token` file, created on first run with 0600 perms.
//! The local web UI obtains the token from `GET /api/auth/bootstrap`, which
//! is only served to loopback peers presenting the `X-Harness-Bootstrap: 1`
//! custom header (a cross-origin page cannot set that header without a CORS
//! preflight, and foreign origins fail preflight + the origin check below).

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use std::net::SocketAddr;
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

/// Host part of an Origin/Referer URL, lowercased, without port/brackets.
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split('/').next()?;
    let authority = authority.rsplit('@').next()?; // strip any userinfo
    if let Some(end) = authority.find(']') {
        // IPv6 literal [::1]:7700
        return Some(authority[1..end].to_lowercase());
    }
    Some(authority.split(':').next()?.to_lowercase())
}

pub fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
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
            "error": "Missing or invalid harness auth token. Local UI: GET /api/auth/bootstrap from loopback; scripts: Authorization: Bearer $HARNESS_TOKEN (see docs)."
        })),
    )
        .into_response()
}

/// Auth + CSRF middleware for all /api and /v1 routes.
/// The single exemption is GET /api/auth/bootstrap, guarded separately by
/// loopback peer + custom header + local-origin checks in its handler path.
pub async fn auth_middleware(
    State(state): State<crate::api::AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let headers = req.headers().clone();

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

    if path == "/api/auth/bootstrap" && method == Method::GET {
        return next.run(req).await;
    }

    match presented_token(&headers) {
        Some(t) if token_matches(&t, &state.config.auth_token) => next.run(req).await,
        _ => unauthorized(),
    }
}

/// GET /api/auth/bootstrap — hands the token to the same-origin local UI.
/// Requires: loopback peer, `X-Harness-Bootstrap: 1` header, and no foreign
/// Origin/Referer. A cross-origin web page cannot satisfy this: the custom
/// header forces a CORS preflight, which only local origins pass.
pub async fn auth_bootstrap(
    State(state): State<crate::api::AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !peer.ip().is_loopback() {
        return forbidden("Bootstrap is loopback-only.");
    }
    let has_header = headers
        .get("x-harness-bootstrap")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim() == "1")
        .unwrap_or(false);
    if !has_header {
        return forbidden("Bootstrap requires the X-Harness-Bootstrap: 1 header.");
    }
    for name in [header::ORIGIN, header::REFERER] {
        if let Some(v) = headers.get(&name).and_then(|v| v.to_str().ok()) {
            if !is_local_origin(v) {
                return forbidden("Bootstrap rejected for foreign Origin/Referer.");
            }
        }
    }
    Json(serde_json::json!({
        "token": state.config.auth_token,
        "token_type": "Bearer",
        "note": "Per-install local token. Send as Authorization: Bearer <token> on /api and /v1 requests."
    }))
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
}
