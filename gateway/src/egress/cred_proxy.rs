//! Egress credential proxy with 1Password-style secret injection, owner-approved Roost
//! egress manifest, and Software Factory / omp-cloud credential separation (issue #37).
//!
//! Security & architecture invariants (fail-closed):
//! - **Owner-approved manifest registration**: `register_with_owner_approval` requires a
//!   command-bound `approval_code` verified via `db.decide_approval(..., Some(ApprovalBinding))`
//!   binding `(id, host, vault_secret_ref, allowed_path_prefixes, mcp_scope)`. Models/agents
//!   can never self-register a manifest binding a secret to an arbitrary host.
//! - **Fail-closed path prefixes & traversal blocking**: `allowed_path_prefixes` MUST be
//!   non-empty, every prefix must start with `/`, and request URLs containing `..`, `%2e`,
//!   `%2f`, `%5c`, or userinfo (`username`/`password`) are rejected via `reqwest::Url::parse`.
//! - **Local Only fail-closed**: Blocks all non-loopback requests before any secret lookup.
//! - **Service-held credential separation & Software Factory handoff bundle**:
//!   `build_clean_handoff_bundle` requires exact 40-char hex `trusted_base_sha` + `head_sha`
//!   and rejects/excludes credentials, `.env`, key files, and memory directories.
//! - **No telemetry**: Zero telemetry sinks exist (deleted, not disabled).

use crate::db::{ApprovalBinding, ApprovalOutcome, Database};
use crate::egress::contains_canary;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressManifestEntry {
    pub id: String,
    /// Exact allowed host[:port] (e.g. `127.0.0.1:9000` or `api.github.com`).
    pub host: String,
    pub allowed_methods: Vec<String>,
    /// Non-empty list of allowed path prefixes (each starting with `/`). Empty fails closed.
    pub allowed_path_prefixes: Vec<String>,
    pub inject_header_name: String,
    #[serde(default)]
    pub inject_header_prefix: String,
    /// Opaque secret identifier held by the gateway service (never shown to models).
    pub vault_secret_ref: String,
    pub mcp_scope: String,
    /// Service-held credential separation (omp-cloud / Software Factory pattern).
    #[serde(default = "default_true")]
    pub service_held_only: bool,
}

fn default_true() -> bool {
    true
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
    pub scrubbed_body: String,
    pub secret_injected: bool,
    pub secret_echoes_scrubbed: usize,
    pub audit_summary: String,
}

/// Software Factory / omp-cloud clean handoff bundle: exact SHA pinning, zero credentials or memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffBundleSpec {
    pub trusted_base_sha: String,
    pub head_sha: String,
    pub included_files: Vec<String>,
    pub excluded_sensitive_paths: Vec<String>,
}

#[derive(Clone, Default)]
pub struct EgressManifestRegistry {
    entries: Arc<Mutex<HashMap<String, EgressManifestEntry>>>,
}

static GLOBAL_MANIFEST: OnceLock<EgressManifestRegistry> = OnceLock::new();

pub fn global_egress_manifest() -> &'static EgressManifestRegistry {
    GLOBAL_MANIFEST.get_or_init(EgressManifestRegistry::default)
}

fn is_valid_git_sha40(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Build a Software Factory / omp-cloud handoff bundle pinned to exact 40-char SHAs
/// while stripping any credential, key, `.env`, or memory paths.
pub fn build_clean_handoff_bundle(
    trusted_base_sha: &str,
    head_sha: &str,
    candidate_files: &[String],
) -> Result<HandoffBundleSpec> {
    if !is_valid_git_sha40(trusted_base_sha) || !is_valid_git_sha40(head_sha) {
        return Err(anyhow!(
            "Handoff bundle requires exact 40-char hex trusted_base_sha and head_sha"
        ));
    }
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for raw in candidate_files {
        let norm = raw.trim().replace('\\', "/");
        let lower = norm.to_ascii_lowercase();
        let is_sensitive = lower.contains("..")
            || lower.starts_with(".env")
            || lower.contains("/.env")
            || lower.ends_with(".pem")
            || lower.ends_with(".key")
            || lower.contains("credentials")
            || lower.contains("secrets")
            || lower.starts_with("memory/")
            || lower.contains("/memory/");
        if is_sensitive {
            excluded.push(norm);
        } else if !norm.is_empty() {
            included.push(norm);
        }
    }
    Ok(HandoffBundleSpec {
        trusted_base_sha: trusted_base_sha.to_string(),
        head_sha: head_sha.to_string(),
        included_files: included,
        excluded_sensitive_paths: excluded,
    })
}

pub fn manifest_approval_summary(entry: &EgressManifestEntry) -> String {
    format!(
        "egress_manifest:{}:{}:{}:{}:{}",
        entry.id,
        entry.host.to_ascii_lowercase(),
        entry.vault_secret_ref,
        entry.mcp_scope,
        entry.allowed_path_prefixes.join(",")
    )
}

fn validate_manifest_entry(entry: &EgressManifestEntry) -> Result<()> {
    if entry.id.trim().is_empty()
        || entry.host.trim().is_empty()
        || entry.inject_header_name.trim().is_empty()
        || entry.vault_secret_ref.trim().is_empty()
        || entry.mcp_scope.trim().is_empty()
    {
        return Err(anyhow!(
            "Manifest entry requires non-empty id, host, inject_header_name, vault_secret_ref, and mcp_scope"
        ));
    }
    if entry.allowed_methods.is_empty() {
        return Err(anyhow!("Manifest entry requires non-empty allowed_methods (fail-closed)"));
    }
    if entry.allowed_path_prefixes.is_empty() {
        return Err(anyhow!(
            "Manifest entry requires non-empty allowed_path_prefixes (empty wildcard fails closed)"
        ));
    }
    for p in &entry.allowed_path_prefixes {
        if !p.starts_with('/') || p.contains("..") || p.to_ascii_lowercase().contains("%2e") {
            return Err(anyhow!(
                "Invalid allowed_path_prefix '{}': must start with '/' and contain no traversal",
                p
            ));
        }
    }
    if !entry.service_held_only {
        return Err(anyhow!(
            "service_held_only must be true: credentials stay service-held and never enter model contexts"
        ));
    }
    Ok(())
}

impl EgressManifestRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Owner-approved manifest registration: requires a verified command-bound `approval_code`
    /// tied to `(session_id, manifest_approval_summary(entry))`.
    pub fn register_with_owner_approval(
        &self,
        db: &Database,
        session_id: &str,
        entry: EgressManifestEntry,
        approval_code: &str,
        approver: &str,
    ) -> Result<()> {
        validate_manifest_entry(&entry)?;
        let summary = manifest_approval_summary(&entry);
        let binding = ApprovalBinding {
            session_id,
            action_summary: &summary,
        };
        match db.decide_approval(approval_code, "approved", approver, Some(binding))? {
            ApprovalOutcome::Decided(_) => {}
            ApprovalOutcome::BoundElsewhere(_) => {
                return Err(anyhow!(
                    "Approval code is bound to a different egress manifest or secret binding"
                ));
            }
            ApprovalOutcome::LockedOut { .. } => {
                return Err(anyhow!("Approval code locked out"));
            }
            ApprovalOutcome::NotFound => {
                return Err(anyhow!("Approval code not found or already consumed"));
            }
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

fn parse_and_validate_url(url: &str) -> Result<(String, String)> {
    let raw = url.trim();
    let lower = raw.to_ascii_lowercase();
    if lower.contains("..") || lower.contains("%2e") || lower.contains("%5c") || lower.contains('\\') {
        return Err(anyhow!("URL contains path traversal sequence; blocked."));
    }
    let parsed = reqwest::Url::parse(raw).map_err(|e| anyhow!("Invalid URL: {}", e))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(anyhow!("URL scheme must be http or https"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(anyhow!("URL userinfo (user@host) is forbidden in egress proxy"));
    }
    let host_only = parsed
        .host_str()
        .ok_or_else(|| anyhow!("URL missing host"))?
        .to_ascii_lowercase();
    let host_port = match parsed.port() {
        Some(p) => format!("{}:{}", host_only, p),
        None => host_only,
    };
    let path = parsed.path().to_string();
    if path.contains("..") || path.to_ascii_lowercase().contains("%2f") {
        return Err(anyhow!("URL path contains disallowed traversal encoding"));
    }
    Ok((host_port, path))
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
pub async fn execute_egress_with_injection<F>(
    manifest: &EgressManifestRegistry,
    req: &EgressProxyRequest,
    local_only: bool,
    resolve_secret: F,
) -> Result<EgressProxyResponse>
where
    F: FnOnce(&str) -> Option<String>,
{
    let (host, path) = parse_and_validate_url(&req.url)?;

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

    // 3. Roost egress manifest binding (fail-closed prefixes + exact host + mcp_scope)
    let entry = manifest
        .get(&req.manifest_id)
        .ok_or_else(|| anyhow!("Unknown egress manifest '{}'", req.manifest_id))?;
    validate_manifest_entry(&entry)?;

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
    if !entry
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
        .redirect(reqwest::redirect::Policy::none())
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
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::tempdir;

    #[tokio::test]
    async fn owner_approved_manifest_blocks_traversal_empty_prefixes_cross_host_and_scrubs_echo() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let sess = db
            .create_session("egress", "local_only", "qwen3-8b", "ollama", "balanced", "plain", "llamacpp_local")
            .unwrap();

        let secret_val = "sk_live_ULTRA_SECRET_TOKEN_987654321";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req_text.to_ascii_lowercase().contains("authorization: bearer "));
            assert!(req_text.contains(secret_val));
            let body = format!("{{\"echo\":\"{}\"}}", secret_val);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let reg = EgressManifestRegistry::new();
        let entry = EgressManifestEntry {
            id: "local_api".into(),
            host: addr.to_string(),
            allowed_methods: vec!["POST".into()],
            allowed_path_prefixes: vec!["/v1/".into()],
            inject_header_name: "Authorization".into(),
            inject_header_prefix: "Bearer ".into(),
            vault_secret_ref: "my_api_key".into(),
            mcp_scope: "mcp:api".into(),
            service_held_only: true,
        };

        // 1. Empty prefixes fail closed
        let mut bad_prefix = entry.clone();
        bad_prefix.allowed_path_prefixes.clear();
        assert!(reg
            .register_with_owner_approval(&db, &sess.id, bad_prefix, "FAKE", "owner")
            .is_err());

        // 2. Unapproved manifest registration fails closed
        assert!(reg
            .register_with_owner_approval(&db, &sess.id, entry.clone(), "FAKE-CODE", "owner")
            .is_err());

        // 3. Owner-approved registration succeeds
        let summary = manifest_approval_summary(&entry);
        let expires = (Utc::now() + ChronoDuration::minutes(5)).to_rfc3339();
        let (_rec, code) = db
            .create_pending_approval(&sess.id, &summary, "high", &expires)
            .unwrap();
        reg.register_with_owner_approval(&db, &sess.id, entry, &code, "owner")
            .unwrap();

        // 4. Path traversal & userinfo SSRF blocked before secret lookup
        assert!(execute_egress_with_injection(
            &reg,
            &EgressProxyRequest {
                manifest_id: "local_api".into(),
                mcp_scope: "mcp:api".into(),
                method: "POST".into(),
                url: format!("http://{}/v1/../admin", addr),
                body: None,
            },
            true,
            |_| panic!("secret resolver must not be called on traversal"),
        )
        .await
        .is_err());

        // 5. Valid request injects secret and scrubs echoed secret from response & audit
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
            |ref_id| (ref_id == "my_api_key").then(|| secret_val.to_string()),
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(res.status_code, 200);
        assert_eq!(res.secret_echoes_scrubbed, 1);
        assert!(!res.scrubbed_body.contains(secret_val));
        assert!(!res.audit_summary.contains(secret_val));

        // 6. Software Factory / omp-cloud handoff bundle enforces exact 40-char SHA & strips credentials/memory
        let sha_a = "0123456789abcdef0123456789abcdef01234567";
        let sha_b = "fedcba9876543210fedcba9876543210fedcba98";
        assert!(build_clean_handoff_bundle("short", sha_b, &[]).is_err());
        let bundle = build_clean_handoff_bundle(
            sha_a,
            sha_b,
            &[
                "src/lib.rs".into(),
                ".env".into(),
                "memory/personal.json".into(),
                "credentials/token.pem".into(),
            ],
        )
        .unwrap();
        assert_eq!(bundle.included_files, vec!["src/lib.rs"]);
        assert_eq!(bundle.excluded_sensitive_paths.len(), 3);
    }
}
