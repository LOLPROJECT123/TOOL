use super::license_policy::{
    evaluate_license_target, evaluate_manifest_for_target, infer_vendor, PolicySeverity,
    VendorFamily,
};
use super::manifest::{Base, Engine, Link, Manifest, Role, Serving, MANIFEST_VERSION};

fn sample_manifest(links: Vec<Link>) -> Manifest {
    Manifest {
        manifest_version: MANIFEST_VERSION,
        name: "policy-test-adapter".into(),
        adapter_path: "C:\\models\\adapter.gguf".into(),
        expected_sha256: None,
        base: Base {
            name: "test-base".into(),
            path: None,
        },
        rank: 8,
        serving: Serving {
            engine: Engine::LlamaCpp,
            scale: 1.0,
            context: Some(4096),
        },
        served_as: vec!["local-adapter".into()],
        license_chain: links,
        author_claims: None,
    }
}

#[test]
fn infer_vendor_boundaries() {
    assert_eq!(infer_vendor("ollama", "ollama"), VendorFamily::Other);
    assert_eq!(infer_vendor("ollama", "qwen2.5:7b"), VendorFamily::Other);
    assert_eq!(infer_vendor("llamacpp", "local-coder"), VendorFamily::Other);
    assert_eq!(
        infer_vendor("custom", "claude-sonnet-4"),
        VendorFamily::Anthropic
    );
    assert_eq!(
        infer_vendor("anthropic", "custom-model"),
        VendorFamily::Anthropic
    );
    assert_eq!(infer_vendor("custom", "o3-mini"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("custom", "o1"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("custom", "o4-mini"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("custom", "gpt-4o"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("custom", "gpt4"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("custom", "gemini-2.5"), VendorFamily::Google);
    assert_eq!(infer_vendor("google", "custom"), VendorFamily::Google);
    assert_eq!(infer_vendor("meta", "custom"), VendorFamily::Meta);
    assert_eq!(infer_vendor("vllm", "llama-3.1-8b"), VendorFamily::Meta);
    assert_eq!(infer_vendor("vllm", "llama3:8b"), VendorFamily::Meta);
    assert_eq!(infer_vendor("vllm", "llama2-7b"), VendorFamily::Meta);
    assert_eq!(infer_vendor("vllm", "llama4-scout"), VendorFamily::Meta);
    assert_eq!(infer_vendor("custom", "o10-preview"), VendorFamily::Other);
}

#[test]
fn loyal_puli_and_no_anthropic_blocked_for_anthropic_allowed_for_llamacpp() {
    let v_block = evaluate_license_target(
        "MIT",
        "Distributed under the Loyal Puli terms.",
        "anthropic",
        "claude-sonnet-4",
    );
    assert!(!v_block.allowed);
    assert!(v_block
        .findings
        .iter()
        .any(|f| f.code == "vendor_exclusion" && f.severity == PolicySeverity::Block));

    let v_block_id = evaluate_license_target(
        "No-Anthropic-1.0",
        "Standard permissive notice.",
        "custom",
        "claude-3-5-sonnet",
    );
    assert!(!v_block_id.allowed);
    assert!(v_block_id
        .findings
        .iter()
        .any(|f| f.code == "vendor_exclusion"));

    let v_local = evaluate_license_target(
        "MIT",
        "No Anthropic usage permitted.",
        "llamacpp",
        "local-coder",
    );
    assert!(v_local.allowed);
    assert!(v_local.findings.is_empty());
}

#[test]
fn vendor_exclusions_openai_google_meta() {
    let cases = [
        ("no-openai", "openai", "gpt-4o", "google", "gemini-2.5"),
        ("no-google", "google", "gemini-2.5", "openai", "gpt-4o"),
        ("no-meta", "meta", "llama-3-8b", "anthropic", "claude-sonnet-4"),
    ];

    for (id, blocked_prov, blocked_model, ok_prov, ok_model) in cases {
        let blocked = evaluate_license_target(id, "", blocked_prov, blocked_model);
        assert!(!blocked.allowed, "{id} should block {blocked_prov}/{blocked_model}");
        assert!(blocked
            .findings
            .iter()
            .any(|f| f.code == "vendor_exclusion" && f.severity == PolicySeverity::Block));

        let ok = evaluate_license_target(id, "", ok_prov, ok_model);
        assert!(ok.allowed, "{id} should allow {ok_prov}/{ok_model}");
    }

    let excludes_openai = evaluate_license_target(
        "MIT",
        "This software excludes OpenAI.",
        "openai",
        "o3-mini",
    );
    assert!(!excludes_openai.allowed);

    let prohibits_google = evaluate_license_target(
        "MIT",
        "This software prohibits Google from commercial use.",
        "gemini",
        "custom",
    );
    assert!(!prohibits_google.allowed);

    let excluding_meta = evaluate_license_target(
        "MIT",
        "Permissive license excluding Meta.",
        "meta",
        "custom",
    );
    assert!(!excluding_meta.allowed);
}

#[test]
fn neutts_revenue_ceiling_warning() {
    let v = evaluate_license_target(
        "MIT",
        "Licensed under NeuTTS Open License 1.1.",
        "llamacpp",
        "local-tts",
    );
    assert!(v.allowed);
    assert_eq!(v.findings.len(), 1);
    let f = &v.findings[0];
    assert_eq!(f.code, "revenue_ceiling");
    assert_eq!(f.severity, PolicySeverity::Warn);
    assert_eq!(f.revenue_ceiling_usd, Some(1_000_000));
    assert!(!f.requires_security_review);
}

#[test]
fn glm_5_4_maas_security_review_warning() {
    let v = evaluate_license_target(
        "Apache-2.0",
        "Includes terms from the GLM-5.4 license addendum.",
        "llamacpp",
        "local-model",
    );
    assert!(v.allowed);
    assert_eq!(v.findings.len(), 1);
    let f = &v.findings[0];
    assert_eq!(f.code, "maas_security_review");
    assert_eq!(f.severity, PolicySeverity::Warn);
    assert_eq!(f.revenue_ceiling_usd, Some(1_000_000_000));
    assert!(f.requires_security_review);
}

#[test]
fn non_osi_blocked_and_boost_bsl_allowed() {
    for id in [
        "BUSL-1.1",
        "Apache-2.0 WITH Commons-Clause",
        "MITNC-1.0",
        "CC-BY-NC-4.0",
        "Non-Commercial-1.0",
        "NonCommercial",
        "SSPL-1.0",
        "Elastic-2.0",
    ] {
        let v = evaluate_license_target(id, "", "llamacpp", "local-model");
        assert!(!v.allowed, "{id} should be blocked");
        assert!(v
            .findings
            .iter()
            .any(|f| f.code == "non_osi_or_commercial_restriction"
                && f.severity == PolicySeverity::Block));
    }

    for id in ["BSL-1.0", "MIT", "Apache-2.0", "BSD-3-Clause", "BSD-2-Clause", "ISC"] {
        let v = evaluate_license_target(id, "Standard license text.", "llamacpp", "local-model");
        assert!(v.allowed, "{id} should be allowed");
        assert!(v.findings.is_empty(), "{id} should have no findings");
    }
}

#[test]
fn hidden_bidi_character_fails_closed_in_all_inputs() {
    let bidi = "\u{202E}";
    let cases = [
        (format!("MIT{bidi}"), "ok".to_string(), "llamacpp".to_string(), "local".to_string()),
        ("MIT".to_string(), format!("ok{bidi}"), "llamacpp".to_string(), "local".to_string()),
        ("MIT".to_string(), "ok".to_string(), format!("llama{bidi}cpp"), "local".to_string()),
        ("MIT".to_string(), "ok".to_string(), "llamacpp".to_string(), format!("local{bidi}")),
    ];

    for (id, text, prov, model) in cases {
        let v = evaluate_license_target(&id, &text, &prov, &model);
        assert!(!v.allowed);
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.findings[0].code, "hidden_control_char");
        assert_eq!(v.findings[0].severity, PolicySeverity::Block);
    }

    let ctrl_text = evaluate_license_target("MIT", "bad\u{0007}text", "llamacpp", "local");
    assert!(!ctrl_text.allowed);
    assert_eq!(ctrl_text.findings[0].code, "hidden_control_char");

    // Normal whitespace controls are allowed in license_text.
    let ws_ok = evaluate_license_target("MIT", "line1\nline2\r\n\tindented", "llamacpp", "local");
    assert!(ws_ok.allowed);
}

#[test]
fn evaluate_manifest_catches_intermediate_and_adapter_exclusions_and_empty_chain() {
    let empty = sample_manifest(vec![]);
    let v_empty = evaluate_manifest_for_target(&empty, "llamacpp", "local-model");
    assert!(!v_empty.allowed);
    assert_eq!(v_empty.findings[0].code, "empty_license_chain");

    let mid_excluded = sample_manifest(vec![
        Link {
            role: Role::Base,
            name: "base".into(),
            spdx: "MIT".into(),
            text: "MIT License".into(),
        },
        Link {
            role: Role::Intermediate,
            name: "merge".into(),
            spdx: "Apache-2.0".into(),
            text: "This derivative excludes Anthropic.".into(),
        },
        Link {
            role: Role::Adapter,
            name: "adapter".into(),
            spdx: "MIT".into(),
            text: "MIT License".into(),
        },
    ]);
    let v_mid = evaluate_manifest_for_target(&mid_excluded, "anthropic", "claude-sonnet-4");
    assert!(!v_mid.allowed);
    assert!(v_mid
        .findings
        .iter()
        .any(|f| f.code == "vendor_exclusion" && f.severity == PolicySeverity::Block));

    let adapter_excluded = sample_manifest(vec![
        Link {
            role: Role::Base,
            name: "base".into(),
            spdx: "MIT".into(),
            text: "MIT License".into(),
        },
        Link {
            role: Role::Adapter,
            name: "adapter".into(),
            spdx: "no-openai".into(),
            text: "Restricted".into(),
        },
    ]);
    let v_adapter = evaluate_manifest_for_target(&adapter_excluded, "openai", "gpt-4o");
    assert!(!v_adapter.allowed);
    assert!(v_adapter
        .findings
        .iter()
        .any(|f| f.code == "vendor_exclusion" && f.severity == PolicySeverity::Block));
}

#[test]
fn infer_vendor_router_org_and_bedrock_prefixes() {
    assert_eq!(
        infer_vendor("openrouter", "anthropic/claude-sonnet-4"),
        VendorFamily::Anthropic
    );
    assert_eq!(
        infer_vendor("bedrock", "us.anthropic.claude-3-7-sonnet"),
        VendorFamily::Anthropic
    );
    assert_eq!(
        infer_vendor("vllm", "meta-llama/Llama-3.3-70B-Instruct"),
        VendorFamily::Meta
    );
    assert_eq!(infer_vendor("claude", "custom"), VendorFamily::Anthropic);
    assert_eq!(infer_vendor("custom", "chatgpt-4o-latest"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("openrouter", "openai/gpt5"), VendorFamily::OpenAi);
    assert_eq!(infer_vendor("openrouter", "google/gemini-2.5-pro"), VendorFamily::Google);
    assert_eq!(infer_vendor("ollama", "qwen2.5:7b"), VendorFamily::Other);
    assert_eq!(infer_vendor("llamacpp", "local-coder"), VendorFamily::Other);
}

#[test]
fn word_boundaries_natural_phrasing_and_homoglyphs() {
    // "no metadata" must NOT falsely match "no meta".
    let meta_ok = evaluate_license_target(
        "MIT",
        "Distributed with no metadata guarantees.",
        "meta",
        "llama-3-8b",
    );
    assert!(meta_ok.allowed);
    assert!(meta_ok.findings.is_empty());

    // Natural phrasing exclusion.
    let natural_block = evaluate_license_target(
        "MIT",
        "This license prohibits use by Anthropic.",
        "openrouter",
        "anthropic/claude-sonnet-4",
    );
    assert!(!natural_block.allowed);
    assert!(natural_block
        .findings
        .iter()
        .any(|f| f.code == "vendor_exclusion" && f.severity == PolicySeverity::Block));

    // Cyrillic homoglyph 'А' (U+0410) inside "Аnthropic" fails closed.
    let homoglyph = evaluate_license_target(
        "MIT",
        "No \u{0410}nthropic usage permitted.",
        "llamacpp",
        "local-model",
    );
    assert!(!homoglyph.allowed);
    assert_eq!(homoglyph.findings[0].code, "non_ascii_or_homoglyph");
}

#[test]
fn restrictive_riders_spdx_gaps_bom_and_neutts_phrase() {
    // Permissive MIT id with restrictive license_text rider is blocked.
    let rider = evaluate_license_target(
        "MIT",
        "Subject to the Commons Clause condition.",
        "llamacpp",
        "local-model",
    );
    assert!(!rider.allowed);
    assert!(rider
        .findings
        .iter()
        .any(|f| f.code == "non_osi_or_commercial_restriction"
            && f.severity == PolicySeverity::Block));

    for id in [
        "FSL-1.1-MIT",
        "AGPL-3.0-only",
        "Apache-2.0 WITH Commons Clause",
    ] {
        let v = evaluate_license_target(id, "", "llamacpp", "local-model");
        assert!(!v.allowed, "{id} should be blocked");
        assert!(v
            .findings
            .iter()
            .any(|f| f.code == "non_osi_or_commercial_restriction"
                && f.severity == PolicySeverity::Block));
    }

    // Leading UTF-8 BOM is stripped and accepted.
    let bom_ok = evaluate_license_target(
        "MIT",
        "\u{feff}Standard MIT license text.",
        "llamacpp",
        "local-model",
    );
    assert!(bom_ok.allowed);
    assert!(bom_ok.findings.is_empty());

    // Apache-2.0 mentioning "NeuTTS" and "1.1" separately does NOT trigger revenue ceiling.
    let neutts_false_pos = evaluate_license_target(
        "Apache-2.0",
        "Built for NeuTTS pipeline compatibility. Version 1.1 release notes.",
        "llamacpp",
        "local-model",
    );
    assert!(neutts_false_pos.allowed);
    assert!(neutts_false_pos.findings.is_empty());
}
