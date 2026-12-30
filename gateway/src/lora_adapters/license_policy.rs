#![cfg_attr(not(test), allow(dead_code))]
//! Provider/model license-compatibility policy gate (#41).
//!
//! Pure evaluation helpers that check whether a license (or a full manifest
//! license chain) is compatible with a target inference provider and model.

use crate::lora_adapters::manifest::Manifest;
use crate::skill_packs::scan::is_hidden_char;
use serde::{Deserialize, Serialize};

/// Major hosted model/provider vendor families for license-exclusion rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VendorFamily {
    Anthropic,
    OpenAi,
    Google,
    Meta,
    Other,
}

/// Severity of a license-policy finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicySeverity {
    Block,
    Warn,
}

/// A single policy finding produced during license evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyFinding {
    pub code: &'static str,
    pub severity: PolicySeverity,
    pub message: String,
    pub revenue_ceiling_usd: Option<u64>,
    pub requires_security_review: bool,
}

/// Aggregated result of evaluating a license or manifest against a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyVerdict {
    pub allowed: bool,
    pub findings: Vec<PolicyFinding>,
}

impl PolicyVerdict {
    fn from_findings(findings: Vec<PolicyFinding>) -> Self {
        let allowed = !findings.iter().any(|f| f.severity == PolicySeverity::Block);
        Self { allowed, findings }
    }
}

fn matches_model_token(model: &str, prefix: &str) -> bool {
    match model.strip_prefix(prefix) {
        None => false,
        Some("") => true,
        Some(rest) => matches!(rest.as_bytes()[0], b'-' | b'_' | b'.' | b':' | b'/'),
    }
}

fn is_gpt_numeric(model: &str) -> bool {
    match model.strip_prefix("gpt") {
        Some(rest) => rest.as_bytes().first().is_some_and(u8::is_ascii_digit),
        None => false,
    }
}

/// Infer the vendor family from the target provider and model identifiers.
///
/// Inspects both the full normalized model string (handling router/org/Bedrock
/// prefixes like `anthropic/claude-...`, `us.anthropic.claude-...`,
/// `meta-llama/...`) and its last `/` segment. Keeps local runtimes such as
/// `"ollama"` and `"llamacpp"` mapped to `VendorFamily::Other` unless the
/// model identifier itself names a hosted vendor.
pub fn infer_vendor(target_provider: &str, target_model: &str) -> VendorFamily {
    let provider = target_provider.trim().to_ascii_lowercase();
    let model = target_model.trim().to_ascii_lowercase();
    let leaf = model.rsplit('/').next().unwrap_or(&model);

    if provider == "anthropic"
        || provider == "claude"
        || model.starts_with("anthropic/")
        || model.starts_with("anthropic.")
        || model.contains(".anthropic.")
        || leaf.starts_with("claude")
    {
        return VendorFamily::Anthropic;
    }
    if provider == "openai"
        || model.starts_with("openai/")
        || model.starts_with("openai.")
        || model.contains(".openai.")
        || leaf.starts_with("gpt-")
        || is_gpt_numeric(leaf)
        || leaf.starts_with("chatgpt-")
        || matches_model_token(leaf, "o1")
        || matches_model_token(leaf, "o3")
        || matches_model_token(leaf, "o4")
    {
        return VendorFamily::OpenAi;
    }
    if provider == "google"
        || provider == "gemini"
        || model.starts_with("google/")
        || model.starts_with("google.")
        || model.contains(".google.")
        || leaf.starts_with("gemini")
    {
        return VendorFamily::Google;
    }
    if provider == "meta"
        || model.starts_with("meta-llama/")
        || model.starts_with("meta/")
        || model.starts_with("meta.")
        || model.contains(".meta.")
        || leaf == "llama"
        || leaf.starts_with("llama-")
        || leaf.starts_with("llama2")
        || leaf.starts_with("llama3")
        || leaf.starts_with("llama4")
    {
        return VendorFamily::Meta;
    }

    VendorFamily::Other
}

/// Normalize text by lowercasing and collapsing runs of non-alphanumeric
/// characters into single ASCII spaces.
fn normalize_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Word-boundary-safe phrase match over `normalize_words` output.
fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    if haystack.is_empty() || phrase.is_empty() {
        return false;
    }
    format!(" {haystack} ").contains(&format!(" {phrase} "))
}

fn has_hidden_or_control_line(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || is_hidden_char(c))
}

fn has_hidden_or_control_text(s: &str) -> bool {
    s.chars()
        .any(|c| !matches!(c, '\n' | '\r' | '\t') && (c.is_control() || is_hidden_char(c)))
}

fn has_mixed_script_word(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|word| {
        let has_ascii = word.chars().any(|c| c.is_ascii_alphanumeric());
        let has_non_ascii = word.chars().any(|c| !c.is_ascii());
        has_ascii && has_non_ascii
    })
}

fn is_non_osi_or_commercial_restricted(norm_id: &str, norm_text: &str) -> bool {
    const BLOCKED: &[&str] = &[
        "business source license",
        "commons clause",
        "non commercial",
        "noncommercial",
        "functional source license",
        "server side public license",
        "elastic license",
        "for research use only",
        "busl",
        "fsl",
        "polyform",
        "mitnc",
        "cc by nc",
        "cc by nd",
        "sspl",
        "licenseref",
        "elastic",
        "agpl",
        "gpl",
    ];
    BLOCKED
        .iter()
        .any(|needle| contains_phrase(norm_id, needle) || contains_phrase(norm_text, needle))
}

fn check_vendor_exclusion(
    vendor: VendorFamily,
    norm_id: &str,
    norm_text: &str,
) -> Option<&'static str> {
    let phrases: &[&str] = match vendor {
        VendorFamily::Anthropic => &[
            "no anthropic",
            "loyal puli",
            "excludes anthropic",
            "exclude anthropic",
            "prohibits anthropic",
            "prohibits use by anthropic",
            "may not be used by anthropic",
            "excluding anthropic",
            "anthropic is excluded",
            "not for anthropic",
            "excluded entity anthropic",
        ],
        VendorFamily::OpenAi => &[
            "no openai",
            "excludes openai",
            "exclude openai",
            "prohibits openai",
            "prohibits use by openai",
            "may not be used by openai",
            "excluding openai",
            "openai is excluded",
            "not for openai",
            "excluded entity openai",
        ],
        VendorFamily::Google => &[
            "no google",
            "excludes google",
            "exclude google",
            "prohibits google",
            "prohibits use by google",
            "may not be used by google",
            "excluding google",
            "google is excluded",
            "not for google",
            "excluded entity google",
        ],
        VendorFamily::Meta => &[
            "no meta",
            "excludes meta",
            "exclude meta",
            "prohibits meta",
            "prohibits use by meta",
            "may not be used by meta",
            "excluding meta",
            "meta is excluded",
            "not for meta",
            "excluded entity meta",
        ],
        VendorFamily::Other => return None,
    };

    phrases
        .iter()
        .copied()
        .find(|p| contains_phrase(norm_id, p) || contains_phrase(norm_text, p))
}

/// Evaluate a single license id and text against a target provider and model.
pub fn evaluate_license_target(
    license_id: &str,
    license_text: &str,
    target_provider: &str,
    target_model: &str,
) -> PolicyVerdict {
    let clean_license_text = license_text.strip_prefix('\u{feff}').unwrap_or(license_text);

    if has_hidden_or_control_line(license_id)
        || has_hidden_or_control_text(clean_license_text)
        || has_hidden_or_control_line(target_provider)
        || has_hidden_or_control_line(target_model)
    {
        return PolicyVerdict::from_findings(vec![PolicyFinding {
            code: "hidden_control_char",
            severity: PolicySeverity::Block,
            message: "Hidden Unicode or control character detected in license or target input."
                .into(),
            revenue_ceiling_usd: None,
            requires_security_review: false,
        }]);
    }

    if !license_id.is_ascii()
        || !target_provider.is_ascii()
        || !target_model.is_ascii()
        || has_mixed_script_word(clean_license_text)
    {
        return PolicyVerdict::from_findings(vec![PolicyFinding {
            code: "non_ascii_or_homoglyph",
            severity: PolicySeverity::Block,
            message: "Non-ASCII identifier or mixed-script homoglyph word detected in license or target input."
                .into(),
            revenue_ceiling_usd: None,
            requires_security_review: false,
        }]);
    }

    let mut findings = Vec::new();
    let vendor = infer_vendor(target_provider, target_model);
    let norm_id = normalize_words(license_id);
    let norm_text = normalize_words(clean_license_text);

    if let Some(matched) = check_vendor_exclusion(vendor, &norm_id, &norm_text) {
        findings.push(PolicyFinding {
            code: "vendor_exclusion",
            severity: PolicySeverity::Block,
            message: format!(
                "License excludes target vendor {:?} (matched {:?}).",
                vendor, matched
            ),
            revenue_ceiling_usd: None,
            requires_security_review: false,
        });
    }

    if contains_phrase(&norm_id, "neutts open license")
        || contains_phrase(&norm_text, "neutts open license")
    {
        findings.push(PolicyFinding {
            code: "revenue_ceiling",
            severity: PolicySeverity::Warn,
            message: "NeuTTS Open License 1.1 imposes a $1,000,000 annual revenue ceiling.".into(),
            revenue_ceiling_usd: Some(1_000_000),
            requires_security_review: false,
        });
    }

    let lower_id = license_id.trim().to_ascii_lowercase();
    let lower_text = clean_license_text.to_ascii_lowercase();
    if lower_id.contains("glm-5.4")
        || lower_id.contains("glm 5.4")
        || lower_text.contains("glm-5.4")
        || lower_text.contains("glm 5.4")
    {
        findings.push(PolicyFinding {
            code: "maas_security_review",
            severity: PolicySeverity::Warn,
            message: "GLM-5.4 license requires security review for MaaS use above $1,000,000,000 revenue."
                .into(),
            revenue_ceiling_usd: Some(1_000_000_000),
            requires_security_review: true,
        });
    }

    if is_non_osi_or_commercial_restricted(&norm_id, &norm_text) {
        findings.push(PolicyFinding {
            code: "non_osi_or_commercial_restriction",
            severity: PolicySeverity::Block,
            message: format!(
                "License id {:?} is non-OSI, source-available, or imposes commercial restrictions.",
                license_id.trim()
            ),
            revenue_ceiling_usd: None,
            requires_security_review: false,
        });
    }

    PolicyVerdict::from_findings(findings)
}

/// Evaluate every link in a manifest's license chain against a target provider
/// and model. Fails closed if the license chain is empty.
pub fn evaluate_manifest_for_target(
    manifest: &Manifest,
    target_provider: &str,
    target_model: &str,
) -> PolicyVerdict {
    if manifest.license_chain.is_empty() {
        return PolicyVerdict::from_findings(vec![PolicyFinding {
            code: "empty_license_chain",
            severity: PolicySeverity::Block,
            message: "Manifest license chain is empty; failing closed.".into(),
            revenue_ceiling_usd: None,
            requires_security_review: false,
        }]);
    }

    let mut findings = Vec::new();
    for link in &manifest.license_chain {
        let verdict = evaluate_license_target(&link.spdx, &link.text, target_provider, target_model);
        findings.extend(verdict.findings);
    }

    PolicyVerdict::from_findings(findings)
}
