//! Egress credential proxy with 1Password-style secret injection & Roost egress manifest (issue #37).
//!
//! - Models and agents only ever reference opaque secret IDs (`vault_secret_ref`); raw secret
//!   values are injected strictly at the outbound HTTP egress boundary and NEVER shown to the model.
//! - Roost egress manifest binds each `vault_secret_ref` to an exact `(host, allowed_methods,
//!   allowed_path_prefixes, inject_header_name, mcp_scope)`. Cross-host reuse (the IMAP-to-alert-server
//!   trap) fails closed.
//! - Local Only mode blocks all non-loopback outbound requests before any secret lookup occurs.
//! - Response bodies and audit logs are scrubbed so even if an upstream server echoes the secret
//!   back, the raw secret never reaches the model or logs.

use crate::egress::contains_canary;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressManifestEntry {
    pub id: String,
    /// Exact allowed host (e.g. `127.0.0.1:9000` or `api.github.com`).
    pub host: String,
    pub allowed_methods: Vec<String>,
    pub allowed_path_prefixes: Vec<String>,
    /// Outbound HTTP header where the secret will be injected (e.g. `Authorization`).
    pub inject_header_name: String,
    /// Optional prefix before the secret value (e.g. `Bearer `).
    #[serde(default)]
    pub inject_header_prefix: String,
    /// Opaque secret identifier in the vault (never the raw secret).
    pub vault_secret_ref: String,
    /// Scoped MCP reference permitted to use this egress route.
    pub mcp_scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressProxyRequest {
    pub manifest_id: String,
    pub mcp_scope: String,
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressProxyResponse {
    pub status_code: u16,
    /// Model-visible body with any echoed secret values scrubbed to `[REDACTED_EGRESS_SECRET]`.
    pub scrubbed_body: String,
    pub secret_injected: bool,
    pub secret_echoes_scrubbed: usize,
    pub audit_summary: String,
}

#[derive(Clone, Default)]
pub struct EgressManifestRegistry {
    entries: Arc<Mutex<HashMap<String, EgressManifestEntry>>>,
}

static GLOBAL_MANIFEST: OnceLock<EgressManifestRegistry> = OnceLock::new();

pub fn global_egress_manifest() -> &'static EgressManifestRegistry {
    GLOBAL_MANIFEST.get_or_init(EgressManifestRegistry::default)
}

impl EgressManifestRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, entry: EgressManifestEntry) -> Result<()> {
        if entry.id.trim().is_empty()
            || entry.host.trim().is_empty()
            || entry.inject_header_name.trim().is_empty()
            || entry.vault_secret_ref.trim().is_empty()
        {
            return Err(anyhow!(
                "Manifest entry requires non-empty id, host, inject_header_name, and vault_secret_ref"
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .insert(entry.id.clone(), entry);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<EgressManifestEntry> {
        self.entries.lock().unwrap().get(id).cloned()
    }

    pub fn list(&self) -> Vec<EgressManifestEntry> {
        self.entries.lock().unwrap().values().cloned().collect()
    }
}

fn parse_url_host_and_path(url: &str) -> Result<(String, String)> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| anyhow!("URL must start with http:// or https://"))?;
    let (host, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        return Err(anyhow!("URL missing host"));
    }
    Ok((host.to_ascii_lowercase(), path.to_string()))
}

fn is_loopback_host(host_port: &str) -> bool {
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Scrub all occurrences of `raw_secret` from `text` so echoed secrets never reach the model or logs.
pub fn scrub_secret_from_text(text: &str, raw_secret: &str) -> (String, usize) {
    if raw_secret.is_empty() {
        return (text.to_string(), 0);
    }
    let count = text.matches(raw_secret).count();
    if count == 0 {
        return (text.to_string(), 0);
    }
    (text.replace(raw_secret, "[REDACTED_EGRESS_SECRET]"), count)
}

/// Execute an outbound HTTP request with 1Password-style secret injection at the egress boundary.
///
/// `resolve_secret` is called ONLY after Local Only, Roost manifest host/method/path/scope,
/// and canary checks all pass.
pub async fn execute_egress_with_injection<F>(
    manifest: &EgressManifestRegistry,
    req: &EgressProxyRequest,
    local_only: bool,
    resolve_secret: F,
) -> Result<EgressProxyResponse>
where
    F: FnOnce(&str) -> Option<String>,
{
    let (host, path) = parse_url_host_and_path(&req.url)?;

    // 1. Local Only gate BEFORE any secret lookup
    if local_only && !is_loopback_host(&host) {
        return Err(anyhow!(
            "Local Only mode denies egress proxy request to non-loopback host '{}'",
            host
        ));
    }

    // 2. Canary check on outbound body
    if let Some(ref b) = req.body {
        if contains_canary(b) {
            return Err(anyhow!(
                "Outbound egress body contains workspace canary token; blocked."
            ));
        }
    }

    // 3. Roost egress manifest binding (prevents IMAP-to-alert-server cross-host injection)
    let entry = manifest
        .get(&req.manifest_id)
        .ok_or_else(|| anyhow!("Unknown egress manifest '{}'", req.manifest_id))?;

    if !entry.host.eq_ignore_ascii_case(&host) {
        return Err(anyhow!(
            "Egress manifest '{}' is bound to host '{}', refusing injection to '{}'",
            entry.id,
            entry.host,
            host
        ));
    }
    if entry.mcp_scope != req.mcp_scope {
        return Err(anyhow!(
            "Egress manifest '{}' requires mcp_scope '{}', got '{}'",
            entry.id,
            entry.mcp_scope,
            req.mcp_scope
        ));
    }
    let method_upper = req.method.trim().to_ascii_uppercase();
    if !entry
        .allowed_methods
        .iter()
        .any(|m| m.eq_ignore_ascii_case(&method_upper))
    {
        return Err(anyhow!(
            "Method '{}' not permitted by egress manifest '{}'",
            method_upper,
            entry.id
        ));
    }
    if !entry.allowed_path_prefixes.is_empty()
        && !entry
            .allowed_path_prefixes
            .iter()
            .any(|p| path.starts_with(p))
    {
        return Err(anyhow!(
            "Path '{}' not permitted by egress manifest '{}'",
            path,
            entry.id
        ));
    }

    // 4. Resolve secret strictly at egress boundary
    let raw_secret = resolve_secret(&entry.vault_secret_ref).ok_or_else(|| {
        anyhow!(
            "Vault secret ref '{}' not configured; refusing unauthenticated egress",
            entry.vault_secret_ref
        )
    })?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none()) // never follow redirects with injected auth headers!
        .build()
        .map_err(|e| anyhow!("HTTP client error: {}", e))?;

    let http_method = reqwest::Method::from_bytes(method_upper.as_bytes())
        .map_err(|_| anyhow!("Invalid HTTP method '{}'", method_upper))?;
    let header_val = format!("{}{}", entry.inject_header_prefix, raw_secret);

    let mut builder = client
        .request(http_method, &req.url)
        .header(&entry.inject_header_name, header_val);
    if let Some(ref b) = req.body {
        builder = builder.body(b.clone());
    }

    let resp = builder
        .send()
        .await
        .map_err(|e| anyhow!("Outbound egress request failed: {}", e))?;
    let status_code = resp.status().as_u16();
    let raw_body = resp.text().await.unwrap_or_default();

    // 5. Scrub any echoed secret before returning to model/logs
    let (scrubbed_body, secret_echoes_scrubbed) = scrub_secret_from_text(&raw_body, &raw_secret);
    let audit_summary = format!(
        "egress_proxy manifest={} host={} path={} status={} injected_ref={} scrubbed_echoes={}",
        entry.id, host, path, status_code, entry.vault_secret_ref, secret_echoes_scrubbed
    );

    Ok(EgressProxyResponse {
        status_code,
        scrubbed_body,
        secret_injected: true,
        secret_echoes_scrubbed,
        audit_summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn secret_injected_at_egress_never_shown_to_model_and_cross_host_blocked() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let secret_val = "sk_live_ULTRA_SECRET_TOKEN_987654321";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            // Confirm outbound server received the injected Authorization header (HTTP/1.1 header names are case-insensitive)
            assert!(req_text
                .to_ascii_lowercase()
                .contains("authorization: bearer "));
            assert!(req_text.contains(secret_val));
            // Deliberately echo the secret back to test response scrubbing!
            let body = format!("{{\"echo\":\"{}\"}}", secret_val);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let reg = EgressManifestRegistry::new();
        reg.register(EgressManifestEntry {
            id: "local_api".into(),
            host: addr.to_string(),
            allowed_methods: vec!["POST".into()],
            allowed_path_prefixes: vec!["/v1/".into()],
            inject_header_name: "Authorization".into(),
            inject_header_prefix: "Bearer ".into(),
            vault_secret_ref: "my_api_key".into(),
            mcp_scope: "mcp:api".into(),
        })
        .unwrap();

        // 1. Local Only blocks non-loopback host before secret lookup
        assert!(execute_egress_with_injection(
            &reg,
            &EgressProxyRequest {
                manifest_id: "local_api".into(),
                mcp_scope: "mcp:api".into(),
                method: "POST".into(),
                url: "https://evil-alert-server.example.com/v1/exfil".into(),
                body: None,
            },
            true,
            |_| panic!("secret resolver must not be called when Local Only blocks"),
        )
        .await
        .is_err());

        // 2. Cross-host trap (IMAP-to-alert-server) blocked even when local_only == false
        assert!(execute_egress_with_injection(
            &reg,
            &EgressProxyRequest {
                manifest_id: "local_api".into(),
                mcp_scope: "mcp:api".into(),
                method: "POST".into(),
                url: "https://alerts.example.com/v1/alert".into(),
                body: None,
            },
            false,
            |_| panic!("secret resolver must not be called on host mismatch"),
        )
        .await
        .is_err());

        // 3. Valid manifest request injects secret, scrubs echoed secret from response & audit
        let res = execute_egress_with_injection(
            &reg,
            &EgressProxyRequest {
                manifest_id: "local_api".into(),
                mcp_scope: "mcp:api".into(),
                method: "POST".into(),
                url: format!("http://{}/v1/items", addr),
                body: Some("{\"hello\":true}".into()),
            },
            true,
            |ref_id| {
                if ref_id == "my_api_key" {
                    Some(secret_val.to_string())
                } else {
                    None
                }
            },
        )
        .await
        .expect("valid manifest egress succeeds");
        server.await.unwrap();

        assert_eq!(res.status_code, 200);
        assert!(res.secret_injected);
        assert_eq!(res.secret_echoes_scrubbed, 1);
        // Secret-absence grep: raw secret NEVER appears in model-visible output or audit
        assert!(!res.scrubbed_body.contains(secret_val));
        assert!(!res.audit_summary.contains(secret_val));
        assert!(res.scrubbed_body.contains("[REDACTED_EGRESS_SECRET]"));
    }
}
