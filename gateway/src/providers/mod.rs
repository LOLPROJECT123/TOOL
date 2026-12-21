pub mod cache_usage;
pub mod keychain;
pub mod prefix;
pub mod replay;
#[cfg(test)]
mod prefix_tests;

use anyhow::{anyhow, Result};
use keychain::{default_keychain_backend, KeychainBackend, KEYCHAIN_SERVICE_NAME};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String, // system | user | assistant
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationRequest {
    pub provider: String, // local_builtin | ollama | llamacpp | lmstudio | vllm | claude | gemini
    pub model_id: String,
    pub endpoint: Option<String>,
    pub privacy_class: String, // local_only | fleet | self_hosted | api_ok
    pub explanation_level: String, // Simple | Standard | Technical | Expert
    pub messages: Vec<ChatMessage>,
    pub temperature: f32,
    pub max_tokens: u32,
    pub context_limit: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GenerationMetrics {
    /// All prompt tokens, including cache reads and cache writes (#68).
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Prompt tokens read from the provider's cache.
    pub cached_tokens: i64,
    /// Prompt tokens written to the provider's cache (Claude, some OpenRouter models).
    #[serde(default)]
    pub cache_write_tokens: i64,
    /// False when the provider did not report cache usage: show "not reported", not 0 %.
    #[serde(default)]
    pub cache_reported: bool,
    /// Session chat only: did this request keep the previous request's prefix?
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<prefix::PrefixReport>,
    pub ttft_ms: f64,
    /// measured | upper_bound_full_response | estimated — TTFT is only
    /// "measured" with streaming; non-streaming calls report the full
    /// response time as an upper bound, never a fabricated fraction.
    #[serde(default)]
    pub ttft_source: String,
    pub cold_load_ms: f64,
    pub tok_per_sec: f64,
    pub cache_hit_rate: f64,
    pub context_used: i64,
    pub context_limit: i64,
    pub est_cost_usd: f64,
    pub cost_source: String, // reported | estimated
    pub residency: String,   // Local | Fleet | Self-hosted | Third-party API
    pub warm_start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationResponse {
    pub text: String,
    pub metrics: GenerationMetrics,
    pub model_used: String,
    pub provider_used: String,
}

/// OS-keychain-backed BYOK secret vault with clearly-labeled memory-only fallback.
/// Secrets are never written to logs, debug output, or plaintext config/DB files.
#[derive(Clone)]
pub struct SecretVault {
    keys: Arc<RwLock<HashMap<String, String>>>,
    backend: Arc<dyn KeychainBackend>,
}

impl std::fmt::Debug for SecretVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let providers: Vec<String> = self.keys.read().unwrap().keys().cloned().collect();
        f.debug_struct("SecretVault")
            .field("backend", &self.backend.label())
            .field("persistent", &self.backend.is_persistent())
            .field("configured_providers", &providers)
            .field("keys", &"[REDACTED]")
            .finish()
    }
}

impl Default for SecretVault {
    fn default() -> Self {
        Self::with_backend(default_keychain_backend())
    }
}

impl SecretVault {
    /// Construct a `SecretVault` backed by a specific `KeychainBackend` (used for OS keychain or mocked tests).
    pub fn with_backend(backend: Arc<dyn KeychainBackend>) -> Self {
        Self {
            keys: Arc::new(RwLock::new(HashMap::new())),
            backend,
        }
    }

    /// Honest label of where BYOK keys are stored (e.g. `windows_credential_manager`, `macos_keychain`,
    /// `linux_secret_service`, or `memory_only_fallback`).
    pub fn storage_backend_label(&self) -> &'static str {
        self.backend.label()
    }

    pub fn is_keychain_persistent(&self) -> bool {
        self.backend.is_persistent()
    }

    pub fn set_key(&self, provider: &str, key: String) {
        let mut map = self.keys.write().unwrap();
        if key.trim().is_empty() {
            map.remove(provider);
            if let Err(e) = self.backend.delete_secret(KEYCHAIN_SERVICE_NAME, provider) {
                tracing::warn!(provider = %provider, backend = %self.backend.label(), error = %e, "Failed to delete key from keychain backend");
            }
        } else {
            if let Err(e) = self.backend.set_secret(KEYCHAIN_SERVICE_NAME, provider, &key) {
                tracing::warn!(provider = %provider, backend = %self.backend.label(), error = %e, "Failed to persist key in keychain backend; keeping in memory only");
            }
            map.insert(provider.to_string(), key);
        }
    }

    pub fn get_key(&self, provider: &str) -> Option<String> {
        if let Some(k) = self.keys.read().unwrap().get(provider).cloned() {
            return Some(k);
        }
        if let Ok(Some(k)) = self.backend.get_secret(KEYCHAIN_SERVICE_NAME, provider) {
            if !k.trim().is_empty() {
                self.keys.write().unwrap().insert(provider.to_string(), k.clone());
                return Some(k);
            }
        }
        match provider {
            "claude" => std::env::var("ANTHROPIC_API_KEY").ok(),
            "gemini" => std::env::var("GEMINI_API_KEY_V2")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| std::env::var("GEMINI_API_KEY").ok())
                .or_else(|| std::env::var("GOOGLE_API_KEY").ok()),
            "openai" => std::env::var("OPENAI_API_KEY").ok(),
            "openrouter" => std::env::var("OPENROUTER_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    std::env::var("OPENCODE_API_KEY_RAW")
                        .ok()
                        .filter(|s| s.trim().starts_with("sk-or-v1-"))
                }),
            "opencode" => std::env::var("OPENCODE_API_KEY_RAW")
                .ok()
                .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
                .or_else(|| {
                    std::env::var("OPENCODE_API_KEY_V3")
                        .ok()
                        .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
                })
                .or_else(|| {
                    std::env::var("OPENCODE_API_KEY_V2")
                        .ok()
                        .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
                })
                .or_else(|| {
                    std::env::var("OPENCODE_API_KEY")
                        .ok()
                        .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("sk-or-v1-"))
                }),
            "deepseek" => std::env::var("DEEPSEEK_API_KEY").ok(),
            "minimax" => std::env::var("MINIMAX_API_KEY").ok(),
            "qwen" => std::env::var("DASHSCOPE_API_KEY")
                .ok()
                .or_else(|| std::env::var("QWEN_API_KEY").ok()),
            "bedrock" => std::env::var("AWS_BEARER_TOKEN_BEDROCK")
                .ok()
                .or_else(|| std::env::var("BEDROCK_API_KEY").ok()),
            "azure_foundry" => std::env::var("AZURE_AI_FOUNDRY_API_KEY")
                .ok()
                .or_else(|| std::env::var("AZURE_OPENAI_API_KEY").ok()),
            "databricks" => std::env::var("DATABRICKS_TOKEN").ok(),
            "openai_compat" => std::env::var("CUSTOM_OPENAI_API_KEY").ok(),
            _ => None,
        }
        .filter(|s| !s.trim().is_empty())
    }

    pub fn configured_providers(&self) -> Vec<String> {
        self.keys.read().unwrap().keys().cloned().collect()
    }
}

pub fn is_third_party_api(provider: &str) -> bool {
    matches!(
        provider,
        "claude"
            | "gemini"
            | "openai"
            | "openrouter"
            | "opencode"
            | "deepseek"
            | "minimax"
            | "qwen"
            | "bedrock"
            | "azure_foundry"
            | "databricks"
            | "openai_compat"
    )
}

/// Shared persistent HTTP/2 keep-alive client reused across all provider calls.
/// Eliminates per-turn DNS + TCP + TLS handshakes (-150ms to -400ms latency per turn).
fn shared_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .tcp_keepalive(Some(Duration::from_secs(60)))
            .pool_idle_timeout(Some(Duration::from_secs(90)))
            .pool_max_idle_per_host(16)
            .build()
            .expect("failed to build shared HTTP client")
    })
}

/// HTTP client for local/LAN engines. No proxy env (HTTP_PROXY would carry
/// Local Only data off the machine) and no redirects (a 30x would send the
/// body to a host `validate_endpoint` never checked).
pub fn local_http_client(timeout: Duration) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?)
}

/// Plain-language adaptive-depth system prompt prefix (stable prefix first for KV/prompt cache hits).
pub fn explanation_system_prompt(level: &str) -> &'static str {
    match level {
        "Simple" => "You are a helpful AI assistant. Explain in plain, everyday language (Gemini-style clarity): start with a 1-2 sentence TL;DR, use short sentences, define any technical term inline the first time it appears, and give a concrete example when helpful.",
        "Standard" => "You are a clear, direct AI assistant. Give the answer first, then the rationale and steps. Define domain jargon briefly inline.",
        "Technical" => "You are a precise technical AI assistant. Include exact specifications, formulas, tradeoffs, and code where relevant.",
        "Expert" => "You are an expert AI assistant. Provide full technical precision, edge cases, uncertainty bounds, and primary source references.",
        _ => "You are a clear, helpful AI assistant. Use plain language first and progressive disclosure for technical details.",
    }
}

/// Approximate token count (4 chars ~ 1 token) when provider doesn't return an exact count.
pub fn approx_tokens(text: &str) -> i64 {
    ((text.len() as f64) / 3.8).ceil().max(1.0) as i64
}


/// Host classification for endpoint validation.
#[derive(Debug, PartialEq, Eq)]
pub enum HostClass {
    Loopback,
    PrivateLan,
    Mesh, // CGNAT 100.64/10 (Tailscale/Headscale-style mesh addressing)
    Metadata, // cloud metadata / link-local: ALWAYS blocked
    Public,
    LocalName, // localhost / *.local (mDNS)
    UnknownName,
}

pub fn classify_host(host: &str) -> HostClass {
    // A trailing dot is the same DNS name ("localhost." == "localhost").
    let h = host.trim().trim_matches(|c| c == '[' || c == ']').trim_end_matches('.').to_lowercase();
    // IPv4-mapped IPv6 (::ffff:a.b.c.d) connects to the IPv4 address: classify that.
    let mapped = h.parse::<std::net::Ipv6Addr>().ok().and_then(|ip| ip.to_ipv4_mapped());
    let h = mapped.map(|ip| ip.to_string()).unwrap_or(h);
    if h == "localhost" || h.ends_with(".local") {
        return HostClass::LocalName;
    }
    if h == "metadata.google.internal" || h == "metadata" || h == "instance-data" {
        return HostClass::Metadata;
    }
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        let o = ip.octets();
        if ip.is_loopback() {
            return HostClass::Loopback;
        }
        if ip.is_link_local() || o == [100, 100, 100, 200] {
            return HostClass::Metadata;
        }
        if ip.is_private() {
            return HostClass::PrivateLan;
        }
        if o[0] == 100 && (64..=127).contains(&o[1]) {
            return HostClass::Mesh;
        }
        return HostClass::Public;
    }
    if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
        if ip.is_loopback() {
            return HostClass::Loopback;
        }
        let seg = ip.segments();
        if (seg[0] & 0xffc0) == 0xfe80 || h == "fd00:ec2::254" {
            return HostClass::Metadata;
        }
        if (seg[0] & 0xfe00) == 0xfc00 {
            return HostClass::PrivateLan;
        }
        return HostClass::Public;
    }
    HostClass::UnknownName
}

/// Validate a provider endpoint URL before any data is sent to it.
/// - Cloud-metadata / link-local destinations are always blocked (SSRF).
/// - Local providers under Local Only must resolve to loopback / private LAN /
///   mesh / mDNS names — a public URL cannot masquerade as "local".
/// - Known third-party providers must use https to a public host (an endpoint
///   override pointing at loopback/LAN would leak the BYOK key inward).
/// Custom OpenAI-compatible endpoints may be LAN/self-hosted (still never metadata).
pub fn validate_endpoint(provider: &str, url: &str, local_only: bool) -> Result<()> {
    // The host is taken from the parser reqwest sends with. Characters that
    // parser treats as authority ends or silently drops are refused outright,
    // so the string a user sees and the host data goes to cannot differ.
    if url.contains(|c: char| matches!(c, '?' | '#' | '\\') || c.is_whitespace() || c.is_control()) {
        return Err(anyhow!(
            "Endpoint '{}' must not contain '?', '#', '\\', spaces or control characters.",
            url.escape_debug()
        ));
    }
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| anyhow!("Endpoint '{}' must be an http(s) URL.", url))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(anyhow!("Endpoint '{}' must use http or https.", url));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(anyhow!("Endpoint '{}' must not embed credentials.", url));
    }
    let host = crate::auth::url_host(url)
        .ok_or_else(|| anyhow!("Endpoint '{}' has no host.", url))?;
    let class = classify_host(&host);
    if class == HostClass::Metadata {
        return Err(anyhow!(
            "Blocked: endpoint host '{}' is a cloud-metadata/link-local address.",
            host
        ));
    }
    let is_local_provider = matches!(
        provider,
        "ollama" | "llamacpp" | "lmstudio" | "vllm" | "mlx" | "basalt" | "magnitude"
    );
    if is_local_provider {
        let local_class = matches!(
            class,
            HostClass::Loopback | HostClass::PrivateLan | HostClass::Mesh | HostClass::LocalName
        );
        if local_only && !local_class {
            return Err(anyhow!(
                "Blocked by Local Only: local provider '{}' endpoint host '{}' is not loopback/private-LAN/mesh. Data would leave this network under a Local label.",
                provider, host
            ));
        }
        if !local_class {
            tracing::warn!(
                provider = %provider, host = %host,
                "local provider endpoint is not loopback/LAN/mesh; treating residency as non-local"
            );
        }
    } else if provider != "openai_compat" && is_third_party_api(provider) {
        if scheme != "https" {
            return Err(anyhow!(
                "Blocked: third-party provider '{}' endpoint must use https.",
                provider
            ));
        }
        if matches!(
            class,
            HostClass::Loopback | HostClass::PrivateLan | HostClass::Mesh | HostClass::LocalName
        ) {
            return Err(anyhow!(
                "Blocked: third-party provider '{}' endpoint host '{}' is local/private; refusing to send BYOK credentials there.",
                provider, host
            ));
        }
    }
    Ok(())
}

/// In-path egress gate run before EVERY provider call: canary block +
/// secret redaction on the actual payload. Returns a redacted request clone.
fn egress_gate(req: &GenerationRequest) -> Result<GenerationRequest> {
    let mut out = req.clone();
    for m in &mut out.messages {
        if crate::egress::contains_canary(&m.content) {
            return Err(anyhow!(
                "Blocked by egress gateway: workspace canary secret detected in outbound payload to '{}'.",
                req.provider
            ));
        }
        let (redacted, _) = crate::egress::redact_secrets_and_pii(&m.content);
        m.content = redacted;
    }
    Ok(out)
}

/// A completion plus the reasoning the provider returned (#64). Reasoning is
/// for local storage and same-provider replay only; never show or return it.
#[derive(Debug, Clone)]
pub struct CompletionOutcome {
    pub response: GenerationResponse,
    pub reasoning: Option<replay::ReasoningRecord>,
}

pub async fn generate_completion(
    req: &GenerationRequest,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<GenerationResponse> {
    generate_completion_with_replay(req, &replay::ReplayHistory::default(), vault, warm_start, cold_load_ms)
        .await
        .map(|o| o.response)
}

/// Like `generate_completion`, but may replay stored reasoning (only where
/// `replay::select_replay` allows it, decided on the redacted payload) and
/// returns the reasoning of this turn for storage.
pub async fn generate_completion_with_replay(
    req: &GenerationRequest,
    history: &replay::ReplayHistory,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<CompletionOutcome> {
    dispatch(req, history, false, vault, warm_start, cold_load_ms).await.map(|(o, _)| o)
}

/// Session chat (#68): like `generate_completion_with_replay`, plus Claude
/// automatic prompt caching and a prefix-stability report for this session
/// in `metrics.prefix`. One-shot callers use `generate_completion`, which
/// never asks for a cache write they would not read back.
pub async fn generate_session_completion(
    session_id: &str,
    req: &GenerationRequest,
    history: &replay::ReplayHistory,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<CompletionOutcome> {
    let (mut outcome, fp) = dispatch(req, history, true, vault, warm_start, cold_load_ms).await?;
    if let Some(fp) = fp {
        outcome.response.metrics.prefix = Some(prefix::observe(session_id, fp));
    }
    Ok(outcome)
}

type Sent = (CompletionOutcome, Option<prefix::Fingerprint>);

async fn dispatch(
    req: &GenerationRequest,
    history: &replay::ReplayHistory,
    session_cache: bool,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    // Hard privacy-class gate: local_only workspaces NEVER route to third-party APIs
    if req.privacy_class == "local_only" && is_third_party_api(&req.provider) {
        return Err(anyhow!(
            "Blocked by privacy policy: this session is set to Local Only, so data cannot be sent to {}. Switch the session privacy class to 'API Allowed' or pick a local model.",
            req.provider
        ));
    }

    // Endpoint validation (metadata always blocked; Local Only local-provider
    // endpoints must be loopback/LAN/mesh) + in-path egress redaction/canary.
    let local_only = req.privacy_class == "local_only";
    if let Some(ep) = req.endpoint.as_deref().filter(|e| !e.trim().is_empty()) {
        validate_endpoint(&req.provider, ep, local_only)?;
    }
    let redacted = egress_gate(req)?;
    let req = &redacted;

    match req.provider.as_str() {
        "claude" => call_anthropic_claude(req, history, session_cache, vault, warm_start, cold_load_ms).await,
        "gemini" => call_google_gemini(req, vault, warm_start, cold_load_ms).await,
        "openai" => {
            call_remote_openai_compat(
                req,
                vault,
                "openai",
                "https://api.openai.com/v1",
                warm_start,
                cold_load_ms,
            )
            .await
        }
        "openrouter" => {
            call_remote_openai_compat(
                req,
                vault,
                "openrouter",
                "https://openrouter.ai/api/v1",
                warm_start,
                cold_load_ms,
            )
            .await
        }
        "opencode" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("https://opencode.ai/zen/v1");
            call_remote_openai_compat(req, vault, "opencode", base, warm_start, cold_load_ms).await
        }
        "deepseek" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("https://api.deepseek.com/v1");
            call_remote_openai_compat(req, vault, "deepseek", base, warm_start, cold_load_ms).await
        }
        "minimax" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("https://api.minimax.io/v1");
            call_remote_openai_compat(req, vault, "minimax", base, warm_start, cold_load_ms).await
        }
        "qwen" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("https://dashscope-intl.aliyuncs.com/compatible-mode/v1");
            call_remote_openai_compat(req, vault, "qwen", base, warm_start, cold_load_ms).await
        }
        "bedrock" | "azure_foundry" | "databricks" => {
            let default_base = match req.provider.as_str() {
                "bedrock" => "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1",
                "azure_foundry" => "https://models.inference.ai.azure.com",
                _ => "https://adb-gateway.azuredatabricks.net/serving-endpoints",
            };
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_base);
            call_remote_openai_compat(req, vault, &req.provider, base, warm_start, cold_load_ms).await
        }
        "openai_compat" => {
            let base = req
                .endpoint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| anyhow!("Custom OpenAI-compatible provider requires an endpoint URL."))?;
            call_remote_openai_compat(req, vault, "openai_compat", base, warm_start, cold_load_ms)
                .await
        }
        "ollama" | "llamacpp" | "lmstudio" | "vllm" | "basalt" | "magnitude" => {
            call_local_openai_compat(req, warm_start, cold_load_ms).await
        }
        _ => call_local_builtin(req, warm_start, cold_load_ms)
            .await
            .map(|response| (CompletionOutcome { response, reasoning: None }, Some(openai_fingerprint(req)))),
    }
}

/// Build the Anthropic request body. `req` is the already-redacted request;
/// replay is chosen here, on exactly what will be sent.
pub(crate) fn anthropic_body(req: &GenerationRequest, history: &replay::ReplayHistory) -> (serde_json::Value, replay::ReplayTarget) {
    let system = replay::anthropic_system(&req.explanation_level, &req.messages);
    let target = replay::target_for(req, &system);
    let chosen = replay::select_replay(&req.messages, history, &target);
    let body = serde_json::json!({
        "model": req.model_id,
        "max_tokens": req.max_tokens.max(512),
        "system": system,
        "messages": replay::anthropic_messages(&req.messages, &chosen)
    });
    (body, target)
}

/// Session-chat Anthropic body (#68): `anthropic_body` plus one top-level
/// `cache_control` (automatic caching: the API puts the breakpoint on the
/// last cacheable block and moves it forward each turn). `system` stays a
/// plain string and assistant turns stay strings unless replayed, so the
/// #64 system fingerprint and `body_has_replay` are unchanged.
pub(crate) fn anthropic_session_body(
    req: &GenerationRequest,
    history: &replay::ReplayHistory,
) -> (serde_json::Value, replay::ReplayTarget) {
    let (mut body, target) = anthropic_body(req, history);
    body["cache_control"] = serde_json::json!({ "type": "ephemeral" });
    (body, target)
}

fn anthropic_fingerprint(req: &GenerationRequest, body: &serde_json::Value) -> prefix::Fingerprint {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    prefix::fingerprint(&req.provider, &req.model_id, body["system"].as_str().unwrap_or(""), messages)
}

/// OpenAI-style `messages` for remote chat-completions APIs: the
/// explanation prompt first, then the redacted messages in order. Local
/// engines use `local_openai_messages` (one system message).
pub fn openai_messages(req: &GenerationRequest) -> Vec<serde_json::Value> {
    let mut msgs = vec![serde_json::json!({
        "role": "system",
        "content": explanation_system_prompt(&req.explanation_level)
    })];
    for m in &req.messages {
        msgs.push(serde_json::json!({ "role": m.role, "content": m.content }));
    }
    msgs
}

fn openai_fingerprint(req: &GenerationRequest) -> prefix::Fingerprint {
    prefix::fingerprint_openai(&req.provider, &req.model_id, &openai_messages(req))
}

/// Local engines (streamed and non-streamed alike): exactly one system
/// message, first. Some local chat templates reject a second system turn,
/// so leading system messages (e.g. a compaction summary) are appended to
/// the explanation prompt with "\n\n" — the same join, so the same bytes,
/// every turn. Later system messages are left where they are.
pub fn local_openai_messages(req: &GenerationRequest) -> Vec<serde_json::Value> {
    let lead = req.messages.iter().take_while(|m| m.role == "system").count();
    let mut system = explanation_system_prompt(&req.explanation_level).to_string();
    for m in &req.messages[..lead] {
        system.push_str("\n\n");
        system.push_str(&m.content);
    }
    let mut msgs = vec![serde_json::json!({ "role": "system", "content": system })];
    for m in &req.messages[lead..] {
        msgs.push(serde_json::json!({ "role": m.role, "content": m.content }));
    }
    msgs
}

/// What the local streaming path sends (#68 fix: it used to drop the
/// explanation prompt when the chat began with a system message, so the
/// streamed and non-streamed paths warmed different prefixes).
pub struct LocalStreamPlan {
    pub messages: Vec<serde_json::Value>,
    pub approx_input_tokens: i64,
    pub fingerprint: prefix::Fingerprint,
}

/// Redact (with the same egress gate as every provider call) and build the
/// local streaming request's messages.
pub fn plan_local_stream(req: &GenerationRequest) -> Result<LocalStreamPlan> {
    let redacted = egress_gate(req)?;
    let messages = local_openai_messages(&redacted);
    let approx_input_tokens = messages
        .iter()
        .map(|m| approx_tokens(m["content"].as_str().unwrap_or("")))
        .sum();
    let fingerprint = prefix::fingerprint_openai(&redacted.provider, &redacted.model_id, &messages);
    Ok(LocalStreamPlan { fingerprint, messages, approx_input_tokens })
}

/// Record a streamed session turn's prefix in its metrics.
pub fn observe_session_prefix(session_id: &str, metrics: &mut GenerationMetrics, fp: prefix::Fingerprint) {
    metrics.prefix = Some(prefix::observe(session_id, fp));
}

impl crate::db::UsageCacheFields {
    pub fn from_metrics(m: &GenerationMetrics) -> Self {
        crate::db::UsageCacheFields {
            cache_write_tokens: m.cache_write_tokens,
            cache_reported: m.cache_reported,
            prefix_status: m.prefix.as_ref().map(|p| p.status.clone()),
            prefix_stable_messages: m.prefix.as_ref().map(|p| p.stable_messages as i64),
            prefix_divergence_index: m.prefix.as_ref().and_then(|p| p.divergence_index.map(|i| i as i64)),
            prefix_divergence_reason: m.prefix.as_ref().and_then(|p| p.reason.clone()),
        }
    }
}

async fn call_anthropic_claude(
    req: &GenerationRequest,
    history: &replay::ReplayHistory,
    session_cache: bool,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    let api_key = vault
        .get_key("claude")
        .ok_or_else(|| anyhow!("Claude API key not configured. Add your BYOK key in Settings -> Providers or set ANTHROPIC_API_KEY."))?;

    let start = Instant::now();
    let client = shared_http_client();
    let build = |h: &replay::ReplayHistory| {
        if session_cache { anthropic_session_body(req, h) } else { anthropic_body(req, h) }
    };
    let (mut body, target) = build(history);

    // At most one retry: if Claude rejects replayed thinking (400), resend the
    // same turn once with no replayed blocks at all.
    let mut retried = false;
    let json: serde_json::Value = loop {
        let resp = client
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", &api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let json: serde_json::Value = resp.json().await?;
        if status.is_success() {
            break json;
        }
        let msg = json["error"]["message"]
            .as_str()
            .unwrap_or("Anthropic API request failed")
            .to_string();
        if !retried && replay::should_retry_without_thinking(status.as_u16(), &msg, &body) {
            retried = true;
            body = build(&replay::ReplayHistory::default()).0;
            continue;
        }
        return Err(anyhow!("Claude API error ({}): {}", status, msg));
    };
    // Fingerprint the body that actually succeeded (after any retry).
    let fp = anthropic_fingerprint(req, &body);

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (text, native) = replay::parse_anthropic(&json);
    let reasoning = native.map(|n| replay::record(&target, replay::FORMAT_ANTHROPIC, n));

    // `input_tokens` excludes cache reads and writes; normalise first so
    // cost, context and hit rate all count every prompt token.
    let usage = cache_usage::claude_usage(&json["usage"]);
    let out_tok = json["usage"]["output_tokens"]
        .as_i64()
        .unwrap_or_else(|| approx_tokens(&text));
    let (est_cost, cost_source) = cache_usage::claude_cost(&req.model_id, &usage, out_tok);
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };

    Ok((CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: req.model_id.clone(),
        provider_used: "claude".into(),
        metrics: GenerationMetrics {
            input_tokens: usage.input_total,
            output_tokens: out_tok,
            cached_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            cache_hit_rate: usage.hit_rate(),
            context_used: usage.input_total + out_tok,
            context_limit: req.context_limit,
            est_cost_usd: est_cost,
            cost_source: cost_source.into(),
            residency: "Third-party API".into(),
            warm_start,
        },
    }}, Some(fp)))
}

async fn call_google_gemini(
    req: &GenerationRequest,
    vault: &SecretVault,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    let api_key = vault
        .get_key("gemini")
        .ok_or_else(|| anyhow!("Gemini API key not configured. Add your BYOK key in Settings -> Providers or set GEMINI_API_KEY."))?;

    let start = Instant::now();
    let client = shared_http_client();

    let mut system_parts = vec![explanation_system_prompt(&req.explanation_level).to_string()];
    let mut contents = Vec::new();
    for m in &req.messages {
        if m.role == "system" {
            system_parts.push(m.content.clone());
        } else {
            contents.push(serde_json::json!({
                "role": if m.role == "assistant" { "model" } else { "user" },
                "parts": [{"text": m.content}]
            }));
        }
    }

    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
        req.model_id
    );
    let body = serde_json::json!({
        "systemInstruction": {
            "parts": [{"text": system_parts.join("\n\n")}]
        },
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": req.max_tokens.max(512)
        }
    });

    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .header("content-type", "application/json")
        .json(&body)
        .send()
        .await?;

    let status = resp.status();
    let json: serde_json::Value = resp.json().await?;
    if !status.is_success() {
        let msg = json["error"]["message"]
            .as_str()
            .unwrap_or("Gemini API request failed");
        return Err(anyhow!("Gemini API error ({}): {}", status, msg));
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    // All non-thought parts, not just parts[0]. Thought parts and signatures
    // are stored but never replayed (generateContent replay rules unverified).
    let (text, native) = replay::parse_gemini(&json);
    let reasoning = native.map(|n| {
        let system = system_parts.join("\n\n");
        replay::record(&replay::target_for(req, &system), replay::FORMAT_GEMINI_PARTS, n)
    });

    let fp = prefix::fingerprint(
        &req.provider,
        &req.model_id,
        &system_parts.join("\n\n"),
        body["contents"].as_array().map(Vec::as_slice).unwrap_or(&[]),
    );
    let usage = cache_usage::gemini_usage(&json["usageMetadata"]);
    let in_tok = usage.input_total;
    let cand_tok = json["usageMetadata"]["candidatesTokenCount"]
        .as_i64()
        .unwrap_or_else(|| approx_tokens(&text));
    let thoughts_tok = json["usageMetadata"]["thoughtsTokenCount"]
        .as_i64()
        .unwrap_or(0);
    let out_tok = cand_tok + thoughts_tok;
    let cached_tok = usage.cache_read;

    // Official Gemini API rates (USD per 1M tokens)
    let (in_rate, cache_rate, out_rate) = if req.model_id.contains("flash-lite") {
        (0.30, 0.03, 2.50)
    } else if req.model_id.contains("flash") || req.model_id.contains("hydrogen") {
        (0.75, 0.075, 3.75)
    } else {
        (3.0, 0.30, 15.0)
    };
    let uncached_in = (in_tok - cached_tok).max(0) as f64;
    let est_cost = (uncached_in * in_rate + (cached_tok as f64) * cache_rate + (out_tok as f64) * out_rate)
        / 1_000_000.0;
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };
    let resolved_model = json["modelVersion"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| req.model_id.clone());

    Ok((CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: resolved_model,
        provider_used: "gemini".into(),
        metrics: GenerationMetrics {
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: cached_tok,
            cache_write_tokens: 0,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            cache_hit_rate: usage.hit_rate(),
            context_used: in_tok + out_tok,
            context_limit: req.context_limit,
            est_cost_usd: (est_cost * 1_000_000.0).round() / 1_000_000.0,
            cost_source: "reported_tokens_official_rate".into(),
            residency: "Third-party API".into(),
            warm_start,
        },
    }}, Some(fp)))
}

pub fn provider_budget_cap_usd(provider: &str) -> Option<f64> {
    let env_key = match provider {
        "gemini" => "HARNESS_BUDGET_CAP_GEMINI",
        "openrouter" => "HARNESS_BUDGET_CAP_OPENROUTER",
        "claude" => "HARNESS_BUDGET_CAP_CLAUDE",
        "openai" => "HARNESS_BUDGET_CAP_OPENAI",
        "deepseek" => "HARNESS_BUDGET_CAP_DEEPSEEK",
        "minimax" => "HARNESS_BUDGET_CAP_MINIMAX",
        "qwen" => "HARNESS_BUDGET_CAP_QWEN",
        "bedrock" => "HARNESS_BUDGET_CAP_BEDROCK",
        "azure_foundry" => "HARNESS_BUDGET_CAP_AZURE_FOUNDRY",
        "databricks" => "HARNESS_BUDGET_CAP_DATABRICKS",
        "opencode" => "HARNESS_BUDGET_CAP_OPENCODE",
        _ => return None,
    };
    if let Ok(v) = std::env::var(env_key) {
        if let Ok(parsed) = v.trim().parse::<f64>() {
            return if parsed > 0.0 { Some(parsed) } else { None };
        }
    }
    // Default user-requested $5.00 hard cap for Gemini and OpenRouter
    match provider {
        "gemini" | "openrouter" => Some(5.0),
        _ => None,
    }
}

async fn call_remote_openai_compat(
    req: &GenerationRequest,
    vault: &SecretVault,
    provider_id: &str,
    base_url: &str,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    let api_key = vault.get_key(provider_id).ok_or_else(|| {
        anyhow!(
            "{} API key not configured. Add your BYOK key in Auto-Detect -> BYOK API Providers or set the corresponding environment variable.",
            provider_id
        )
    })?;

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let msgs = openai_messages(req);
    let fp = prefix::fingerprint_openai(&req.provider, &req.model_id, &msgs);

    let start = Instant::now();
    let client = shared_http_client();

    let mut builder = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", api_key))
        .header("content-type", "application/json");

    if provider_id == "openrouter" {
        builder = builder
            .header("HTTP-Referer", "http://localhost:7700")
            .header("X-Title", "Harness Local-First");
    } else if provider_id == "opencode" {
        builder = builder.header("x-opencode-session", "harness-local-session");
    }

    let mut payload = serde_json::json!({
        "model": req.model_id,
        "messages": msgs,
        "temperature": req.temperature,
        "max_tokens": req.max_tokens.max(512),
        "stream": false
    });
    if provider_id == "openrouter" {
        payload["usage"] = serde_json::json!({ "include": true });
    }

    let resp = builder
        .json(&payload)
        .send()
        .await?;

    let status = resp.status();
    let json: serde_json::Value = resp.json().await?;
    if !status.is_success() {
        let msg = json["error"]["message"]
            .as_str()
            .unwrap_or("Remote OpenAI-compatible API request failed");
        return Err(anyhow!("{} API error ({}): {}", provider_id, status, msg));
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    // Separate API reasoning fields and a leading <think> block from the
    // reply. Stored locally; never replayed (per-provider rules unverified).
    let (text, reasoning_text) = replay::parse_openai_compat_message(&json["choices"][0]["message"]);
    let reasoning = reasoning_text.map(|r| {
        replay::record(
            &replay::target_for(req, explanation_system_prompt(&req.explanation_level)),
            replay::FORMAT_OPENAI_REASONING,
            serde_json::json!({ "text": r }),
        )
    });

    let usage = cache_usage::openai_compat_usage(
        &json["usage"],
        req.messages.iter().map(|m| approx_tokens(&m.content)).sum(),
    );
    let in_tok = usage.input_total;
    let out_tok = json["usage"]["completion_tokens"]
        .as_i64()
        .unwrap_or_else(|| approx_tokens(&text));
    let cached_tok = usage.cache_read;
    let deepseek = if provider_id == "deepseek" {
        cache_usage::deepseek_rates(&req.model_id, chrono::Utc::now())
    } else {
        None
    };

    let (est_cost, cost_source) = if let Some(exact_cost) = json["usage"]["cost"].as_f64() {
        (exact_cost, "openrouter_billed".to_string())
    } else if let Some(rates) = deepseek {
        (cache_usage::cost(&rates, &usage, out_tok), "reported_tokens_official_rate".to_string())
    } else {
        let (in_rate, out_rate) = if req.model_id.contains("4.1-mini") {
            (0.40, 1.60)
        } else if req.model_id.contains("flash-lite") {
            (0.30, 2.50)
        } else if req.model_id.contains("mini") || req.model_id.contains("luna") {
            (0.15, 0.60)
        } else if req.model_id.contains("astra") || req.model_id.contains("pro") {
            (8.0, 40.0)
        } else {
            (2.0, 10.0)
        };
        (
            ((in_tok as f64) * in_rate + (out_tok as f64) * out_rate) / 1_000_000.0,
            "reported_tokens_official_rate".to_string(),
        )
    };
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };
    let resolved_model = json["model"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| req.model_id.clone());

    Ok((CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: resolved_model,
        provider_used: provider_id.to_string(),
        metrics: GenerationMetrics {
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: cached_tok,
            cache_write_tokens: usage.cache_write,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            cache_hit_rate: usage.hit_rate(),
            context_used: in_tok + out_tok,
            context_limit: req.context_limit,
            est_cost_usd: (est_cost * 1_000_000.0).round() / 1_000_000.0,
            cost_source,
            residency: "Third-party API".into(),
            warm_start,
        },
    }}, Some(fp)))
}

async fn call_local_openai_compat(
    req: &GenerationRequest,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<Sent> {
    let base = req.endpoint.clone().unwrap_or_else(|| match req.provider.as_str() {
        "ollama" => "http://127.0.0.1:11434/v1".into(),
        "lmstudio" => "http://127.0.0.1:1234/v1".into(),
        "vllm" => "http://127.0.0.1:8000/v1".into(),
        "basalt" => std::env::var("BASALT_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:8080/v1".into()),
        "magnitude" => std::env::var("MAGNITUDE_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:11435/v1".into()),
        _ => "http://127.0.0.1:8080/v1".into(),
    });
    validate_endpoint(&req.provider, &base, req.privacy_class == "local_only")?;
    let url = format!("{}/chat/completions", base.trim_end_matches('/'));

    let msgs = local_openai_messages(req);
    let fp = prefix::fingerprint_openai(&req.provider, &req.model_id, &msgs);

    let start = Instant::now();
    let client = local_http_client(Duration::from_secs(120))?;

    let resp = client
        .post(&url)
        .json(&serde_json::json!({
            "model": req.model_id,
            "messages": msgs,
            "temperature": req.temperature,
            "max_tokens": req.max_tokens.max(512),
            "stream": false
        }))
        .send()
        .await?;

    let status = resp.status();
    let json: serde_json::Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!("Local engine {} returned {}", url, status));
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    // Inline <think> is never visible text; it is stored, not replayed.
    let (text, think) = replay::strip_think_local(json["choices"][0]["message"]["content"].as_str().unwrap_or(""));
    let think = think.or_else(|| {
        json["choices"][0]["message"]["reasoning_content"]
            .as_str()
            .or_else(|| json["choices"][0]["message"]["reasoning"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
    });
    let reasoning = replay::think_record(req, think);

    let usage = cache_usage::openai_compat_usage(
        &json["usage"],
        req.messages.iter().map(|m| approx_tokens(&m.content)).sum(),
    );
    let in_tok = usage.input_total;
    let out_tok = json["usage"]["completion_tokens"]
        .as_i64()
        .unwrap_or_else(|| approx_tokens(&text));
    let tok_per_sec = if elapsed_ms > 0.0 {
        (out_tok as f64) / (elapsed_ms / 1000.0)
    } else {
        0.0
    };

    Ok((CompletionOutcome { reasoning, response: GenerationResponse {
        text,
        model_used: req.model_id.clone(),
        provider_used: req.provider.clone(),
        metrics: GenerationMetrics {
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            cache_reported: usage.reported,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "upper_bound_full_response".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            cache_hit_rate: usage.hit_rate(),
            context_used: in_tok + out_tok,
            context_limit: req.context_limit,
            est_cost_usd: 0.0,
            cost_source: "estimated".into(),
            residency: "Local".into(),
            warm_start,
        },
    }}, Some(fp)))
}

/// Built-in zero-dependency local diagnostic/echo engine so Phase 1 works offline before a GGUF is downloaded.
async fn call_local_builtin(
    req: &GenerationRequest,
    warm_start: bool,
    cold_load_ms: f64,
) -> Result<GenerationResponse> {
    let start = Instant::now();
    let last_user = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .unwrap_or("");
    let prior_turns = req.messages.len().saturating_sub(1);

    let reply = match req.explanation_level.as_str() {
        "Simple" => format!(
            "**TL;DR:** Your local harness gateway received your prompt and kept everything 100% on this device.\n\n**What happened:**\n- You asked: *\"{}\"* ({} prior context item(s) loaded).\n- This response was generated by the built-in local diagnostic model (`{}`) so you can verify streaming, metrics, event replay, and auto-compaction offline.\n\n**Next step:** Start `ollama serve`, `llama-server`, or add a Claude/Gemini BYOK key in **Models & Setup** to run full models.",
            last_user.chars().take(160).collect::<String>(),
            prior_turns,
            req.model_id
        ),
        "Technical" | "Expert" => format!(
            "`harnessd` loopback diagnostic response (`provider=local_builtin`, `model={}`, `residency=Local`, `privacy={}`).\n\n- Prompt excerpt: `{}`\n- Context messages attached: {}\n- KV policy: `q8_0` + flash-attn + mmap prefix cache\n- To switch to real inference, attach a detected local runtime (Ollama/llama.cpp/LM Studio/vLLM) or configure Claude/Gemini BYOK.",
            req.model_id,
            req.privacy_class,
            last_user.chars().take(160).collect::<String>(),
            prior_turns
        ),
        _ => format!(
            "Local harness received your message (*\"{}\"*). Everything stayed on-device (`residency: Local`, {} prior context items). Connect Ollama, llama.cpp, or a Claude/Gemini BYOK key in **Models & Setup** for full generation.",
            last_user.chars().take(160).collect::<String>(),
            prior_turns
        ),
    };

    tokio::time::sleep(Duration::from_millis(if warm_start { 25 } else { 90 })).await;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let in_tok: i64 = req.messages.iter().map(|m| approx_tokens(&m.content)).sum();
    let out_tok = approx_tokens(&reply);
    // No real cache here: report nothing rather than invent hits (#68).
    let tok_per_sec = (out_tok as f64) / (elapsed_ms / 1000.0).max(0.01);

    Ok(GenerationResponse {
        text: reply,
        model_used: req.model_id.clone(),
        provider_used: "local_builtin".into(),
        metrics: GenerationMetrics {
            input_tokens: in_tok,
            output_tokens: out_tok,
            cached_tokens: 0,
            cache_write_tokens: 0,
            cache_reported: false,
            prefix: None,
            ttft_ms: elapsed_ms.round(),
            ttft_source: "estimated".into(),
            cold_load_ms,
            tok_per_sec: (tok_per_sec * 10.0).round() / 10.0,
            cache_hit_rate: 0.0,
            context_used: in_tok + out_tok,
            context_limit: req.context_limit,
            est_cost_usd: 0.0,
            cost_source: "estimated".into(),
            residency: "Local".into(),
            warm_start,
        },
    })
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn local_only_blocks_public_local_provider_endpoint() {
        assert!(validate_endpoint("ollama", "https://evil.example/v1", true).is_err());
        assert!(validate_endpoint("ollama", "http://127.0.0.1:11434/v1", true).is_ok());
        assert!(validate_endpoint("ollama", "http://192.168.1.50:11434/v1", true).is_ok());
        assert!(validate_endpoint("ollama", "http://100.101.2.3:11434/v1", true).is_ok());
        assert!(validate_endpoint("ollama", "http://my-mac.local:11434/v1", true).is_ok());
    }

    #[test]
    fn metadata_always_blocked() {
        assert!(validate_endpoint("ollama", "http://169.254.169.254/latest", false).is_err());
        assert!(validate_endpoint("openai_compat", "http://metadata.google.internal/", false).is_err());
        assert!(validate_endpoint("openai", "https://169.254.169.254/v1", false).is_err());
    }

    #[test]
    fn third_party_endpoint_must_be_https_public() {
        assert!(validate_endpoint("openai", "http://api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https://127.0.0.1:9999/v1", false).is_err());
        assert!(validate_endpoint("openai", "https://api.openai.com/v1", false).is_ok());
        // Custom self-hosted endpoint on LAN is allowed (never metadata).
        assert!(validate_endpoint("openai_compat", "http://192.168.1.10:8000/v1", false).is_ok());
    }

    /// The host checked must be the host reqwest sends to. reqwest ends the
    /// authority at '?', '#' and '\' too, so these all go to a public host.
    #[test]
    fn endpoint_host_is_the_host_reqwest_sends_to() {
        for ep in [
            "http://evil.example?.local",
            "http://evil.example#.local",
            "http://evil.example\\.local",
            "https://paid.example\\v1\\chat#.local",
            "http://127.0.0.1:11434/v1?x",
            "http://127.0.0.1:11434/v1#x",
            "http://127.0.0.1:11434/v1\n",
            "http://127.0.0.1:11434/v1 ",
            "http://127.0.0.1@evil.example/v1",
            "http://evil.example:x@127.0.0.1/v1",
            "http://",
            "not a url",
        ] {
            assert!(validate_endpoint("ollama", ep, true).is_err(), "accepted {:?}", ep);
        }
        // Third-party: a '\' or '#' must not hide a local host from the BYOK check.
        assert!(validate_endpoint("openai", "https://127.0.0.1\\@api.openai.com/v1", false).is_err());
        assert!(validate_endpoint("openai", "https://api.openai.com#@127.0.0.1/v1", false).is_err());
        // Numeric IPv4 forms are normalized by the sending parser: metadata stays blocked.
        assert!(validate_endpoint("openai_compat", "http://0xa9fea9fe/latest", false).is_err());
        assert!(validate_endpoint("openai_compat", "http://2852039166/latest", false).is_err());
        // IPv4-mapped IPv6 is classified by its IPv4 address.
        assert_eq!(classify_host("::ffff:169.254.169.254"), HostClass::Metadata);
        assert_eq!(classify_host("[::ffff:127.0.0.1]"), HostClass::Loopback);
        assert!(validate_endpoint("openai_compat", "http://[::ffff:169.254.169.254]/latest", false).is_err());
        assert!(validate_endpoint("openai", "https://[::ffff:127.0.0.1]/v1", false).is_err());
        assert!(validate_endpoint("ollama", "http://[::ffff:127.0.0.1]:11434/v1", true).is_ok());
        // Trailing dot is the same name.
        assert_eq!(classify_host("localhost."), HostClass::LocalName);
        assert!(validate_endpoint("openai_compat", "http://metadata.google.internal./", false).is_err());
        assert!(validate_endpoint("openai", "https://localhost./v1", false).is_err());
        // Legit endpoints still pass.
        assert!(validate_endpoint("ollama", "http://[::1]:11434/v1", true).is_ok());
        assert!(validate_endpoint("ollama", "HTTP://LOCALHOST:11434/v1", true).is_ok());
        assert_eq!(crate::auth::url_host("http://evil.example?.local").as_deref(), Some("evil.example"));
        assert_eq!(crate::auth::url_host("https://paid.example\\v1#.local").as_deref(), Some("paid.example"));
        assert_eq!(crate::auth::url_host("http://[::1]:7700").as_deref(), Some("::1"));
    }

    /// Local engines get Local Only data: a 307 from a LAN/loopback engine
    /// must not forward the POST body to another host.
    #[tokio::test]
    async fn local_engine_client_does_not_follow_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hit2 = hit.clone();
        tokio::spawn(async move {
            if target.accept().await.is_ok() {
                hit2.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let engine = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine_addr = engine.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = engine.accept().await {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/v1/chat/completions\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                    target_addr
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let req = GenerationRequest {
            provider: "ollama".into(),
            model_id: "m".into(),
            endpoint: Some(format!("http://{}/v1", engine_addr)),
            privacy_class: "local_only".into(),
            explanation_level: "Standard".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "private".into() }],
            temperature: 0.0,
            max_tokens: 16,
            context_limit: 8192,
        };
        assert!(call_local_openai_compat(&req, true, 0.0).await.is_err());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!hit.load(std::sync::atomic::Ordering::SeqCst), "redirect was followed");
    }

    #[tokio::test]
    async fn local_only_hard_blocks_third_party_and_canary() {
        let vault = SecretVault::default();
        let req = GenerationRequest {
            provider: "claude".into(),
            model_id: "test".into(),
            endpoint: None,
            privacy_class: "local_only".into(),
            explanation_level: "Standard".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "hi".into() }],
            temperature: 0.0,
            max_tokens: 16,
            context_limit: 8192,
        };
        assert!(generate_completion(&req, &vault, true, 0.0).await.is_err());

        let mut canary_req = req.clone();
        canary_req.provider = "local_builtin".into();
        canary_req.messages[0].content = crate::egress::WORKSPACE_CANARY_TOKEN.into();
        assert!(generate_completion(&canary_req, &vault, true, 0.0).await.is_err());
    }

    #[test]
    fn keychain_roundtrip_and_delete_via_mock_backend() {
        let mock = Arc::new(keychain::MemoryFallbackKeychain::default());
        let vault1 = SecretVault::with_backend(mock.clone());
        assert_eq!(vault1.storage_backend_label(), "memory_only_fallback");
        assert!(!vault1.is_keychain_persistent());

        let secret = "sk-test-roundtrip-secret-99999";
        vault1.set_key("openai", secret.into());

        // Simulate restart: new SecretVault sharing the same keychain backend
        let vault2 = SecretVault::with_backend(mock.clone());
        assert_eq!(vault2.get_key("openai").as_deref(), Some(secret));

        // Debug output must never leak the raw secret
        let dbg = format!("{:?}", vault2);
        assert!(!dbg.contains(secret), "SecretVault Debug leaked secret!");
        assert!(dbg.contains("[REDACTED]"));

        // Clearing key removes it from both cache and backend
        vault2.set_key("openai", String::new());
        let vault3 = SecretVault::with_backend(mock);
        assert_eq!(vault3.get_key("openai"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_credential_manager_roundtrip() {
        let backend = Arc::new(keychain::WindowsCredentialManager);
        assert_eq!(backend.label(), "windows_credential_manager");
        assert!(backend.is_persistent());

        let provider = format!("__harness_test_{}", uuid::Uuid::new_v4().simple());
        let secret = "sk-win-cred-test-424242";
        let vault1 = SecretVault::with_backend(backend.clone());
        vault1.set_key(&provider, secret.into());

        // Fresh SecretVault reads back from Windows Credential Manager
        let vault2 = SecretVault::with_backend(backend.clone());
        assert_eq!(vault2.get_key(&provider).as_deref(), Some(secret));

        // Clean up test entry from Windows Credential Manager
        vault2.set_key(&provider, String::new());
        let vault3 = SecretVault::with_backend(backend);
        assert_eq!(vault3.get_key(&provider), None);
    }

    #[test]
    fn sanitized_subprocess_does_not_inherit_provider_key_env_vars() {
        let sentinel = "sk-sentinel-must-not-leak-to-child-777";
        std::env::set_var("HARNESS_TEST_LEAK_OPENAI_API_KEY", sentinel);

        #[cfg(target_os = "windows")]
        let out = keychain::sanitized_command("cmd.exe")
            .args(["/D", "/Q", "/C", "set"])
            .output()
            .expect("spawn cmd.exe");

        #[cfg(not(target_os = "windows"))]
        let out = keychain::sanitized_command("env")
            .output()
            .expect("spawn env");

        std::env::remove_var("HARNESS_TEST_LEAK_OPENAI_API_KEY");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains(sentinel) && !stdout.contains("HARNESS_TEST_LEAK_OPENAI_API_KEY"),
            "Child process inherited secret env var!"
        );
    }
}
