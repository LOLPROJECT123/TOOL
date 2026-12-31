use super::external::pi_descriptor;
use super::external_registry::{
    evaluate_adapter_availability, find_adapter, list_adapters, ADAPTER_CATALOG,
};
use crate::sandbox::{SandboxTier, SandboxTierInfo};

fn confined_tier() -> SandboxTierInfo {
    SandboxTierInfo {
        tier: SandboxTier::WindowsAppContainer,
        platform: std::env::consts::OS.to_string(),
        filesystem_confined: true,
        network_isolated: true,
        verified_on_platform: true,
        notes: "test confined tier".to_string(),
        device_check: None,
    }
}

fn unconfined_tier() -> SandboxTierInfo {
    SandboxTierInfo {
        tier: SandboxTier::PolicyOnlyFallback,
        platform: std::env::consts::OS.to_string(),
        filesystem_confined: false,
        network_isolated: false,
        verified_on_platform: false,
        notes: "test unconfined tier".to_string(),
        device_check: None,
    }
}

#[test]
fn catalog_contains_pi_and_zaly_in_sorted_order() {
    let entries = list_adapters();
    let ids: Vec<&str> = entries.iter().map(|e| e.id).collect();
    assert_eq!(ids, vec!["pi", "zaly"]);

    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
}

#[test]
fn every_entry_is_non_runnable_and_requires_brokered_channel() {
    assert!(!ADAPTER_CATALOG.is_empty());
    for entry in ADAPTER_CATALOG {
        assert!(!entry.runnable, "adapter {} must not be runnable", entry.id);
        assert!(
            entry.requires_brokered_model_channel,
            "adapter {} must require a brokered model channel",
            entry.id
        );
    }
    for entry in list_adapters() {
        assert!(!entry.runnable);
        assert!(entry.requires_brokered_model_channel);
    }
}

#[test]
fn pi_entry_matches_external_pi_descriptor() {
    let desc = pi_descriptor();
    let pi = find_adapter("pi").expect("pi entry should exist");
    assert_eq!(pi.id, desc.id);
    assert_eq!(pi.display_name, desc.display_name);
    assert_eq!(pi.package_ref, desc.npm_package);
    assert_eq!(pi.binary, desc.binary);
    assert!(!pi.supports_tree_context);
    assert!(!pi.supports_masking);
    assert!(!pi.runnable);
    assert!(pi.requires_brokered_model_channel);
}

#[test]
fn zaly_entry_has_expected_metadata() {
    let zaly = find_adapter("zaly").expect("zaly entry should exist");
    assert_eq!(zaly.id, "zaly");
    assert_eq!(zaly.display_name, "Zaly coding agent");
    assert_eq!(zaly.package_ref, "zaly (candidate — package unverified)");
    assert_eq!(zaly.binary, "zaly");
    assert!(zaly.supports_tree_context);
    assert!(zaly.supports_masking);
    assert!(!zaly.runnable);
    assert!(zaly.requires_brokered_model_channel);
}

#[test]
fn find_adapter_is_case_insensitive_for_ascii() {
    assert_eq!(find_adapter("PI").map(|e| e.id), Some("pi"));
    assert_eq!(find_adapter("Pi").map(|e| e.id), Some("pi"));
    assert_eq!(find_adapter("Zaly").map(|e| e.id), Some("zaly"));
    assert_eq!(find_adapter("ZALY").map(|e| e.id), Some("zaly"));
}

#[test]
fn find_adapter_rejects_invalid_and_unknown_ids() {
    let oversized = "p".repeat(65);
    let invalid_cases = [
        "",
        "unknown",
        " pi",
        "pi ",
        " pi ",
        "\tpi",
        "pi\n",
        "pi\0",
        "pi\x1b",
        "pi\u{200B}",
        "za\u{FEFF}ly",
        "p\u{00AD}i",
        "pı",
        "ｚａｌｙ",
        oversized.as_str(),
    ];
    for raw in invalid_cases {
        assert_eq!(
            find_adapter(raw),
            None,
            "expected None for raw id {:?}",
            raw
        );
        assert_eq!(
            evaluate_adapter_availability(raw, &confined_tier()),
            None,
            "expected None availability for raw id {:?}",
            raw
        );
    }
}

fn partial_tier() -> SandboxTierInfo {
    SandboxTierInfo {
        tier: SandboxTier::WindowsAppContainer,
        platform: std::env::consts::OS.to_string(),
        filesystem_confined: true,
        network_isolated: false,
        verified_on_platform: false,
        notes: "test partial tier (no network isolation)".to_string(),
        device_check: None,
    }
}

fn assert_no_forbidden_mode_literals(reasons: &[String]) {
    for reason in reasons {
        assert!(
            !reason.contains("Local Only"),
            "reason must not contain literal 'Local Only': {}",
            reason
        );
        assert!(
            !reason.contains("Airplane Mode"),
            "reason must not contain literal 'Airplane Mode': {}",
            reason
        );
    }
}

#[test]
fn availability_reports_reasons_for_confined_and_unconfined_tiers() {
    let pi_confined = evaluate_adapter_availability("pi", &confined_tier())
        .expect("pi availability should be returned");
    assert_eq!(pi_confined.entry.id, "pi");
    assert!(!pi_confined.runnable);
    assert_no_forbidden_mode_literals(&pi_confined.reasons);
    assert!(pi_confined
        .reasons
        .iter()
        .any(|r| r.contains("brokered model channel")));
    assert!(pi_confined
        .reasons
        .iter()
        .any(|r| r.contains("never hands the gateway token")));
    assert!(!pi_confined
        .reasons
        .iter()
        .any(|r| r.contains("no OS sandbox for commands")));
    assert!(!pi_confined
        .reasons
        .iter()
        .any(|r| r.contains("does not isolate network access")));
    if cfg!(target_os = "windows") {
        assert!(pi_confined
            .reasons
            .iter()
            .any(|r| r.contains("AppContainer")));
    }

    let zaly_confined = evaluate_adapter_availability("Zaly", &confined_tier())
        .expect("zaly availability should be returned");
    assert_eq!(zaly_confined.entry.id, "zaly");
    assert!(!zaly_confined.runnable);
    assert_no_forbidden_mode_literals(&zaly_confined.reasons);
    assert!(zaly_confined
        .reasons
        .iter()
        .any(|r| r.contains("brokered model channel")));
    assert!(!zaly_confined
        .reasons
        .iter()
        .any(|r| r.contains("AppContainer")));
    assert!(!zaly_confined
        .reasons
        .iter()
        .any(|r| r.contains("no OS sandbox for commands")));
    assert!(!zaly_confined
        .reasons
        .iter()
        .any(|r| r.contains("does not isolate network access")));

    let pi_unconfined = evaluate_adapter_availability("PI", &unconfined_tier())
        .expect("pi unconfined availability should be returned");
    assert_eq!(pi_unconfined.entry.id, "pi");
    assert!(!pi_unconfined.runnable);
    assert_no_forbidden_mode_literals(&pi_unconfined.reasons);
    assert!(pi_unconfined
        .reasons
        .iter()
        .any(|r| r.contains("no OS sandbox for commands")));
    assert!(pi_unconfined
        .reasons
        .iter()
        .any(|r| r.contains("does not isolate network access")));

    let zaly_unconfined = evaluate_adapter_availability("zaly", &unconfined_tier())
        .expect("zaly unconfined availability should be returned");
    assert_eq!(zaly_unconfined.entry.id, "zaly");
    assert!(!zaly_unconfined.runnable);
    assert_no_forbidden_mode_literals(&zaly_unconfined.reasons);
    assert!(zaly_unconfined
        .reasons
        .iter()
        .any(|r| r.contains("no OS sandbox for commands")));
    assert!(zaly_unconfined
        .reasons
        .iter()
        .any(|r| r.contains("does not isolate network access")));

    let pi_partial = evaluate_adapter_availability("pi", &partial_tier())
        .expect("pi partial availability should be returned");
    assert_eq!(pi_partial.entry.id, "pi");
    assert!(!pi_partial.runnable);
    assert_no_forbidden_mode_literals(&pi_partial.reasons);
    assert!(!pi_partial
        .reasons
        .iter()
        .any(|r| r.contains("no OS sandbox for commands")));
    assert!(pi_partial
        .reasons
        .iter()
        .any(|r| r.contains("does not isolate network access")));

    let zaly_partial = evaluate_adapter_availability("ZALY", &partial_tier())
        .expect("zaly partial availability should be returned");
    assert_eq!(zaly_partial.entry.id, "zaly");
    assert!(!zaly_partial.runnable);
    assert_no_forbidden_mode_literals(&zaly_partial.reasons);
    assert!(!zaly_partial
        .reasons
        .iter()
        .any(|r| r.contains("no OS sandbox for commands")));
    assert!(zaly_partial
        .reasons
        .iter()
        .any(|r| r.contains("does not isolate network access")));
}
