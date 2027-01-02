use super::*;

fn provider(id: &str, role: VoiceRole, license: &str, offline: bool, installed: bool) -> VoiceProviderInfo {
    VoiceProviderInfo {
        id: id.into(),
        display_name: id.into(),
        role,
        license: license.into(),
        binary_name: id.into(),
        offline_capable: offline,
        installed,
        notes: String::new(),
    }
}

fn settings(enabled: bool, stt: &str, tts: &str, offline_only: bool) -> VoiceSettings {
    VoiceSettings {
        enabled,
        stt_provider_id: stt.into(),
        tts_provider_id: tts.into(),
        offline_only,
    }
}

#[test]
fn classify_allows_osi_and_os_builtin() {
    for lic in [
        "MIT",
        "mit",
        "  Apache-2.0  ",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "ISC",
        "OS Built-in",
        "os built-in",
        "OS-Builtin",
        "os-builtin",
        "OS Builtin",
    ] {
        assert_eq!(classify_voice_license(lic), LicenseStatus::Allowed, "{lic}");
    }
    let sapi = crate::voice::VoiceTtsProvider::info(&crate::voice::WindowsSapiOfflineTts);
    assert_eq!(classify_voice_license(&sapi.license), LicenseStatus::Allowed);
}

#[test]
fn classify_flags_restricted_keywords_with_boundaries() {
    for lic in [
        "CC-BY-NC-4.0",
        "Non-Commercial",
        "noncommercial",
        "Proprietary",
        "Custom Proprietary License",
        "Source-Available",
        "Research-Only",
        "AGPL-3.0-only",
        "agpl",
    ] {
        assert_eq!(classify_voice_license(lic), LicenseStatus::Restricted, "{lic}");
    }
}

#[test]
fn classify_fails_closed_on_unknown_empty_and_hidden_chars() {
    for lic in [
        "",
        "   ",
        "CustomLicense",
        "MIT\u{200B}",
        "MIT\n",
        "apache-2.0\t",
        "MIT\u{0000}",
        "GPL-3.0",
    ] {
        assert_eq!(classify_voice_license(lic), LicenseStatus::Unknown, "{lic:?}");
    }
}

#[test]
fn gate_allows_installed_selected_offline_osi_provider() {
    let info = provider("whisper_cpp", VoiceRole::Stt, "MIT", true, true);
    let s = settings(true, "whisper_cpp", "phonon_tts", true);
    let v = evaluate_voice_provider_gate(&info, &s, true, false);
    assert!(v.allowed);
    assert_eq!(v.license_status, LicenseStatus::Allowed);
    assert!(v.blockers.is_empty());
}

#[test]
fn gate_blocks_restricted_unless_allow_non_commercial() {
    for lic in ["CC-BY-NC-4.0", "AGPL-3.0", "Research-Only", "Source-Available"] {
        let info = provider("whisper_cpp", VoiceRole::Stt, lic, true, true);
        let s = settings(true, "whisper_cpp", "phonon_tts", true);
        let blocked = evaluate_voice_provider_gate(&info, &s, false, false);
        assert!(!blocked.allowed, "{lic}");
        assert_eq!(blocked.license_status, LicenseStatus::Restricted);
        assert_eq!(blocked.blockers, vec![VoiceGateBlocker::LicenseRestricted]);

        let allowed = evaluate_voice_provider_gate(&info, &s, false, true);
        assert!(allowed.allowed, "{lic}");
        assert_eq!(allowed.license_status, LicenseStatus::Restricted);
        assert!(allowed.blockers.is_empty());
    }
}

#[test]
fn gate_blocks_proprietary_even_with_allow_non_commercial() {
    let info = provider("phonon_tts", VoiceRole::Tts, "Proprietary", true, true);
    let s = settings(true, "whisper_cpp", "phonon_tts", false);
    let v = evaluate_voice_provider_gate(&info, &s, false, true);
    assert!(!v.allowed);
    assert_eq!(v.license_status, LicenseStatus::Restricted);
    assert_eq!(v.blockers, vec![VoiceGateBlocker::ProprietaryBlocked]);
}

#[test]
fn gate_blocks_unknown_and_empty_license_fail_closed() {
    for lic in ["", "Mystery-1.0"] {
        let info = provider("whisper_cpp", VoiceRole::Stt, lic, true, true);
        let s = settings(true, "whisper_cpp", "phonon_tts", false);
        let v = evaluate_voice_provider_gate(&info, &s, false, true);
        assert!(!v.allowed, "{lic:?}");
        assert_eq!(v.license_status, LicenseStatus::Unknown);
        assert_eq!(v.blockers, vec![VoiceGateBlocker::LicenseUnknown]);
    }
}

#[test]
fn gate_blocks_non_offline_when_offline_only_or_local_only_lock() {
    let info = provider("whisper_cpp", VoiceRole::Stt, "MIT", false, true);
    let s_offline = settings(true, "whisper_cpp", "phonon_tts", true);
    let v1 = evaluate_voice_provider_gate(&info, &s_offline, false, false);
    assert!(!v1.allowed);
    assert_eq!(v1.blockers, vec![VoiceGateBlocker::OfflineRequired]);

    let s_online = settings(true, "whisper_cpp", "phonon_tts", false);
    let v2 = evaluate_voice_provider_gate(&info, &s_online, true, false);
    assert!(!v2.allowed);
    assert_eq!(v2.blockers, vec![VoiceGateBlocker::OfflineRequired]);

    let v3 = evaluate_voice_provider_gate(&info, &s_online, false, false);
    assert!(v3.allowed);
}

#[test]
fn gate_blocks_disabled_uninstalled_and_wrong_selection() {
    let info = provider("other_tts", VoiceRole::Tts, "OS Built-in", true, false);
    let s = settings(false, "whisper_cpp", "phonon_tts", true);
    let v = evaluate_voice_provider_gate(&info, &s, false, false);
    assert!(!v.allowed);
    assert_eq!(v.license_status, LicenseStatus::Allowed);
    assert_eq!(
        v.blockers,
        vec![
            VoiceGateBlocker::VoiceDisabled,
            VoiceGateBlocker::NotInstalled,
            VoiceGateBlocker::WrongSelection,
        ]
    );
}

#[test]
fn gate_blocks_cyrillic_homoglyph_proprietary_as_unknown() {
    let info = provider("whisper_cpp", VoiceRole::Stt, "CC-BY-NC / Propriet\u{0430}ry", true, true);
    let s = settings(true, "whisper_cpp", "phonon_tts", false);
    let v = evaluate_voice_provider_gate(&info, &s, false, true);
    assert!(!v.allowed);
    assert_eq!(v.license_status, LicenseStatus::Unknown);
    assert_eq!(v.blockers, vec![VoiceGateBlocker::LicenseUnknown]);
}

#[test]
fn gate_allows_non_proprietary_when_allow_non_commercial() {
    let info = provider("whisper_cpp", VoiceRole::Stt, "CC-BY-NC (non-proprietary)", true, true);
    let s = settings(true, "whisper_cpp", "phonon_tts", false);
    let blocked = evaluate_voice_provider_gate(&info, &s, false, false);
    assert!(!blocked.allowed);
    assert_eq!(blocked.license_status, LicenseStatus::Restricted);
    assert_eq!(blocked.blockers, vec![VoiceGateBlocker::LicenseRestricted]);

    let allowed = evaluate_voice_provider_gate(&info, &s, false, true);
    assert!(allowed.allowed);
    assert_eq!(allowed.license_status, LicenseStatus::Restricted);
    assert!(allowed.blockers.is_empty());
}

#[test]
fn gate_blocks_empty_provider_id_as_wrong_selection() {
    let info = provider("   ", VoiceRole::Stt, "MIT", true, true);
    let s = settings(true, "   ", "phonon_tts", false);
    let v = evaluate_voice_provider_gate(&info, &s, false, false);
    assert!(!v.allowed);
    assert_eq!(v.blockers, vec![VoiceGateBlocker::WrongSelection]);
}
