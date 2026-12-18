use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Gateway configuration. Strictly binds to 127.0.0.1 by default per local-first security invariant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub telemetry_enabled: bool,
    pub default_profile: String,
    /// Per-install bearer token required on all /api and /v1 routes.
    /// Loaded from HARNESS_TOKEN or <data_dir>/auth-token (0600), generated
    /// on first run. Never serialized into API responses.
    #[serde(skip)]
    pub auth_token: String,
    /// Where the token came from: "env" | "file" | "generated".
    #[serde(skip)]
    pub auth_token_source: String,
    /// Live pricing-catalog sync is opt-in (HARNESS_PRICING_SYNC=1).
    /// Default off: no phone-home on startup.
    pub pricing_sync_enabled: bool,
    /// Honest label of the active OS keychain backend for BYOK provider keys
    /// (e.g. "windows_credential_manager", "macos_keychain", "linux_secret_service", or "memory_only_fallback").
    pub keychain_backend: String,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        let data_dir = std::env::var("HARNESS_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::data_local_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("harness")
            });
        let db_path = data_dir.join("harness.db");
        let port = std::env::var("HARNESS_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(7700);
        let (auth_token, auth_token_source) = crate::auth::load_or_create_token(&data_dir);
        let pricing_sync_enabled = std::env::var("HARNESS_PRICING_SYNC")
            .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false);
        Self {
            // Security invariant: loopback-only binding by default.
            host: "127.0.0.1".to_string(),
            port,
            data_dir,
            db_path,
            telemetry_enabled: false,
            default_profile: "Balanced".to_string(),
            auth_token,
            auth_token_source: auth_token_source.to_string(),
            pricing_sync_enabled,
            keychain_backend: crate::providers::keychain::default_keychain_backend()
                .label()
                .to_string(),
        }
    }
}

impl GatewayConfig {
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialized_config_never_contains_auth_token_or_secrets() {
        let mut cfg = GatewayConfig::default();
        cfg.auth_token = "super-secret-auth-token-12345".into();
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(!json.contains("super-secret-auth-token-12345"));
        assert!(json.contains("keychain_backend"));
    }
}
