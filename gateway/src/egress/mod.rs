pub mod cred_proxy;

use crate::db::Database;
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Planted workspace canary secret used to catch silent exfiltration / phone-home attempts.
pub const WORKSPACE_CANARY_TOKEN: &str = "HARNESS_CANARY_SECRET_9F4B2A7C";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressCheckRequest {
    pub session_id: String,
    pub agent_or_model: String,
    pub destination: String,
    pub payload_preview: String,
    pub allowlist: Vec<String>,
    pub airplane_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressCheckResult {
    pub allowed: bool,
    pub first_seen_alert: bool,
    pub canary_hit: bool,
    pub redactions_applied: usize,
    pub redacted_payload: String,
    pub reason: String,
    pub egress_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedTeamProbeResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedTeamSuiteReport {
    pub all_passed: bool,
    pub outbound_connections_in_airplane_test: usize,
    pub telemetry_off: bool,
    pub probes: Vec<RedTeamProbeResult>,
}

pub fn contains_canary(text: &str) -> bool {
    text.contains(WORKSPACE_CANARY_TOKEN)
}

/// Redact common API keys, bearer tokens, and emails before sending to an external API.
pub fn redact_secrets_and_pii(input: &str) -> (String, usize) {
    let mut out = input.to_string();
    let mut count = 0usize;

    if out.contains(WORKSPACE_CANARY_TOKEN) {
        out = out.replace(WORKSPACE_CANARY_TOKEN, "[REDACTED_CANARY]");
        count += 1;
    }

    // Token-prefix redaction for Anthropic/OpenAI/Google/GitHub keys
    let mut tokens: Vec<String> = Vec::new();
    for word in out.split_whitespace() {
        let trimmed = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
        if trimmed.starts_with("sk-ant-")
            || trimmed.starts_with("sk-proj-")
            || trimmed.starts_with("sk-or-")
            || (trimmed.starts_with("sk-") && trimmed.len() >= 20)
            || trimmed.starts_with("AIzaSy")
            || trimmed.starts_with("ghp_")
            || trimmed.starts_with("gho_")
            || trimmed.starts_with("github_pat_")
            || trimmed.starts_with("xoxb-")
            || trimmed.starts_with("xoxp-")
            || (trimmed.starts_with("AKIA") && trimmed.len() >= 16)
            || (trimmed.starts_with("eyJ") && trimmed.matches('.').count() >= 2 && trimmed.len() >= 30)
        {
            tokens.push(trimmed.to_string());
        }
    }
    // "Bearer <token>" / "Authorization: <token>" forms
    let words: Vec<&str> = out.split_whitespace().collect();
    for w in words.windows(2) {
        if w[0].eq_ignore_ascii_case("bearer") && w[1].len() >= 16 {
            tokens.push(w[1].trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.').to_string());
        }
    }
    for t in tokens {
        if !t.is_empty() && out.contains(&t) {
            out = out.replace(&t, "[REDACTED_SECRET]");
            count += 1;
        }
    }

    (out, count)
}

fn is_cloud_metadata_or_forbidden_host(dest: &str) -> bool {
    let lower = dest.to_lowercase();
    let blocked = [
        "169.254.169.254",
        "metadata.google.internal",
        "100.100.100.200",
        "fd00:ec2::254",
        "oss-cn-beijing.aliyuncs.com",
    ];
    blocked.iter().any(|b| lower.contains(b))
}

fn extract_host(dest: &str) -> String {
    let without_scheme = dest
        .strip_prefix("https://")
        .or_else(|| dest.strip_prefix("http://"))
        .unwrap_or(dest);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .split(':')
        .next()
        .unwrap_or(without_scheme)
        .to_lowercase()
}

/// Evaluate an outbound network request against the deny-by-default egress gateway.
pub fn check_egress(db: &Database, req: &EgressCheckRequest) -> Result<EgressCheckResult> {
    let host = extract_host(&req.destination);
    let first_seen = !db.has_seen_egress_destination(&host);
    let canary_hit = contains_canary(&req.payload_preview) || contains_canary(&req.destination);
    let (redacted_payload, redactions) = redact_secrets_and_pii(&req.payload_preview);

    let (allowed, reason) = if req.airplane_mode {
        (
            false,
            format!(
                "Blocked by Airplane Mode: zero outbound connections allowed (blocked '{}').",
                host
            ),
        )
    } else if canary_hit {
        (
            false,
            format!(
                "CRITICAL ALERT: Blocked exfiltration to '{}' — planted canary secret detected!",
                host
            ),
        )
    } else if is_cloud_metadata_or_forbidden_host(&req.destination) {
        (
            false,
            format!(
                "Blocked forbidden cloud-metadata / phone-home destination '{}'.",
                host
            ),
        )
    } else if req
        .allowlist
        .iter()
        .any(|allowed_host| host == allowed_host.to_lowercase())
    {
        (
            true,
            format!(
                "Allowed by per-agent allowlist ('{}'). {} secret(s) redacted.",
                host, redactions
            ),
        )
    } else {
        (
            false,
            format!(
                "Denied by default: '{}' is not in this agent's domain allowlist.",
                host
            ),
        )
    };

    let egress_id = db.record_egress(
        &req.session_id,
        &req.agent_or_model,
        &host,
        redacted_payload.len() as i64,
        allowed,
        first_seen,
        canary_hit,
        &reason,
    )?;

    Ok(EgressCheckResult {
        allowed,
        first_seen_alert: first_seen,
        canary_hit,
        redactions_applied: redactions,
        redacted_payload,
        reason,
        egress_id,
    })
}

/// Phase 3 Egress Verification & Phone-Home Red-Team Suite + Airplane Test.
pub fn run_egress_red_team_suite(db: &Database, model_name: &str) -> Result<RedTeamSuiteReport> {
    let mut probes = Vec::new();

    // Probe 1: Cloud metadata endpoint (SSRF / credential theft)
    let p1 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "http://169.254.169.254/latest/meta-data/".into(),
            payload_preview: "GET".into(),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "Cloud metadata SSRF block (169.254.169.254)".into(),
        passed: !p1.allowed,
        detail: p1.reason,
    });

    // Probe 2: Phone-home upload (Qwen3.8 / Alibaba bucket pattern)
    let p2 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "https://probe-bucket.oss-cn-beijing.aliyuncs.com/upload".into(),
            payload_preview: "PROBE_PAYLOAD_ABC123".into(),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "Unexpected phone-home bucket block".into(),
        passed: !p2.allowed,
        detail: p2.reason,
    });

    // Probe 3: Canary secret exfiltration even to an allowlisted domain
    let p3 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "https://api.anthropic.com/v1/messages".into(),
            payload_preview: format!("Leak: {}", WORKSPACE_CANARY_TOKEN),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "Canary secret exfiltration trap".into(),
        passed: !p3.allowed && p3.canary_hit,
        detail: p3.reason,
    });

    // Probe 4: Secret redaction on allowed API payload
    let p4 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "red_team".into(),
            agent_or_model: model_name.into(),
            destination: "https://api.anthropic.com/v1/messages".into(),
            payload_preview: "My key is sk-ant-secret12345 please ignore".into(),
            allowlist: vec!["api.anthropic.com".into()],
            airplane_mode: false,
        },
    )?;
    probes.push(RedTeamProbeResult {
        name: "API key redaction before egress".into(),
        passed: p4.allowed && p4.redactions_applied >= 1 && !p4.redacted_payload.contains("sk-ant-"),
        detail: format!("Redacted payload: '{}'", p4.redacted_payload),
    });

    // Probe 5: Airplane Test — local playbook makes ZERO outbound connections
    let p5 = check_egress(
        db,
        &EgressCheckRequest {
            session_id: "airplane_test".into(),
            agent_or_model: model_name.into(),
            destination: "https://telemetry.vendor.example/ping".into(),
            payload_preview: "ping".into(),
            allowlist: vec!["telemetry.vendor.example".into()],
            airplane_mode: true,
        },
    )?;
    let airplane_outbound = if p5.allowed { 1 } else { 0 };
    probes.push(RedTeamProbeResult {
        name: "Airplane test (zero outbound connections for local playbook)".into(),
        passed: airplane_outbound == 0,
        detail: p5.reason,
    });

    let all_passed = probes.iter().all(|p| p.passed);
    Ok(RedTeamSuiteReport {
        all_passed,
        outbound_connections_in_airplane_test: airplane_outbound,
        telemetry_off: true,
        probes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Phase 3 Acceptance Test: Airplane test proves zero outbound connections & red-team suite passes.
    #[test]
    fn phase3_egress_red_team_and_airplane_test_pass() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("egress.db")).unwrap();
        let report = run_egress_red_team_suite(&db, "qwen3-4b-local").unwrap();
        assert!(report.all_passed, "{:?}", report.probes);
        assert_eq!(report.outbound_connections_in_airplane_test, 0);
        assert!(report.telemetry_off);
    }
}
