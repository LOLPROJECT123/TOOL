use super::*;

#[test]
fn rejects_invalid_inputs_fail_closed() {
    let err = evaluate_phone_npu_budget(
        ThermalState::Nominal,
        BatteryState { percent: 101, charging: false },
        8192,
        false,
        true,
    )
    .unwrap_err();
    assert_eq!(err, PhoneNpuError::InvalidBatteryPercent(101));
    assert!(err.to_string().contains("101"));

    let err = evaluate_phone_npu_budget(
        ThermalState::Nominal,
        BatteryState { percent: 100, charging: true },
        0,
        false,
        true,
    )
    .unwrap_err();
    assert_eq!(err, PhoneNpuError::ZeroContextWindow);
    assert!(err.to_string().contains("0"));
}

#[test]
fn thermal_critical_rejects_even_when_charging_at_100() {
    let d = evaluate_phone_npu_budget(
        ThermalState::Critical,
        BatteryState { percent: 100, charging: true },
        16384,
        true,
        true,
    )
    .unwrap();
    assert!(!d.admitted);
    assert_eq!(d.effective_window_tokens, 0);
    assert_eq!(d.max_output_tokens, 0);
    assert_eq!(d.max_concurrent_jobs, 0);
    assert!(!d.background_dreaming_allowed);
    assert!(d.airplane_mode);
    assert!(!d.cloud_fallback_allowed);
    assert_eq!(d.throttle_reason, ThrottleReason::ThermalCritical);
    assert!(d.profile.is_none());
}

#[test]
fn battery_boundaries_discharging_and_charging() {
    // Discharging boundary matrix: (percent, admitted, reason, cap, max_out)
    let cases = [
        (0, false, ThrottleReason::BatteryCritical, 0, 0),
        (10, false, ThrottleReason::BatteryCritical, 0, 0),
        (11, true, ThrottleReason::BatteryVeryLow, 8192, 256),
        (20, true, ThrottleReason::BatteryVeryLow, 8192, 256),
        (21, true, ThrottleReason::BatteryLow, 16384, 512),
        (35, true, ThrottleReason::BatteryLow, 16384, 512),
        (36, true, ThrottleReason::None, 32768, 1024),
        (100, true, ThrottleReason::None, 32768, 1024),
    ];

    for (percent, admitted, reason, cap, max_out) in cases {
        let d = evaluate_phone_npu_budget(
            ThermalState::Nominal,
            BatteryState { percent, charging: false },
            65536,
            false,
            true,
        )
        .unwrap();
        assert_eq!(d.admitted, admitted, "discharging {percent}% admitted");
        assert_eq!(d.throttle_reason, reason, "discharging {percent}% reason");
        assert_eq!(d.effective_window_tokens, cap, "discharging {percent}% cap");
        assert_eq!(d.max_output_tokens, max_out, "discharging {percent}% max_out");
        assert_eq!(d.max_concurrent_jobs, usize::from(admitted));
        assert!(!d.background_dreaming_allowed);
        assert_eq!(d.profile.is_some(), admitted);
        assert!(d.cloud_fallback_allowed);
    }

    // Charging bypasses battery throttling and enables background dreaming under Nominal.
    for percent in [0, 10, 11, 20, 21, 35, 36, 100] {
        let d = evaluate_phone_npu_budget(
            ThermalState::Nominal,
            BatteryState { percent, charging: true },
            65536,
            false,
            false,
        )
        .unwrap();
        assert!(d.admitted, "charging {percent}% admitted");
        assert_eq!(d.throttle_reason, ThrottleReason::None, "charging {percent}% reason");
        assert_eq!(d.effective_window_tokens, 32768);
        assert_eq!(d.max_output_tokens, 1024);
        assert_eq!(d.max_concurrent_jobs, 1);
        assert!(d.background_dreaming_allowed, "charging {percent}% dreaming");
        assert!(!d.cloud_fallback_allowed);
        assert_eq!(d.profile.as_ref().unwrap().profile_id, "small_32k");
    }
}

#[test]
fn thermal_tiers_and_priority_over_battery() {
    // ThermalSerious overrides BatteryVeryLow and BatteryLow.
    let d = evaluate_phone_npu_budget(
        ThermalState::Serious,
        BatteryState { percent: 15, charging: false },
        32768,
        false,
        true,
    )
    .unwrap();
    assert!(d.admitted);
    assert_eq!(d.throttle_reason, ThrottleReason::ThermalSerious);
    assert_eq!(d.effective_window_tokens, 8192);
    assert_eq!(d.max_output_tokens, 256);
    assert_eq!(d.max_concurrent_jobs, 1);
    assert!(!d.background_dreaming_allowed);
    assert_eq!(d.profile.as_ref().unwrap().profile_id, "small_8k");

    // ThermalFair overrides BatteryLow when discharging at 30%.
    let d = evaluate_phone_npu_budget(
        ThermalState::Fair,
        BatteryState { percent: 30, charging: false },
        32768,
        false,
        true,
    )
    .unwrap();
    assert!(d.admitted);
    assert_eq!(d.throttle_reason, ThrottleReason::ThermalFair);
    assert_eq!(d.effective_window_tokens, 16384);
    assert_eq!(d.max_output_tokens, 512);
    assert!(!d.background_dreaming_allowed);
    assert_eq!(d.profile.as_ref().unwrap().profile_id, "small_16k");

    // ThermalFair while charging still caps to 16384 and disables dreaming.
    let d = evaluate_phone_npu_budget(
        ThermalState::Fair,
        BatteryState { percent: 80, charging: true },
        32768,
        false,
        false,
    )
    .unwrap();
    assert!(d.admitted);
    assert_eq!(d.throttle_reason, ThrottleReason::ThermalFair);
    assert_eq!(d.effective_window_tokens, 16384);
    assert!(!d.background_dreaming_allowed);

    // ThermalSerious while charging still caps to 8192 and disables dreaming.
    let d = evaluate_phone_npu_budget(
        ThermalState::Serious,
        BatteryState { percent: 80, charging: true },
        32768,
        false,
        false,
    )
    .unwrap();
    assert!(d.admitted);
    assert_eq!(d.throttle_reason, ThrottleReason::ThermalSerious);
    assert_eq!(d.effective_window_tokens, 8192);
    assert!(!d.background_dreaming_allowed);

    // BatteryVeryLow (15% discharging) overrides ThermalFair.
    let d = evaluate_phone_npu_budget(
        ThermalState::Fair,
        BatteryState { percent: 15, charging: false },
        32768,
        false,
        true,
    )
    .unwrap();
    assert!(d.admitted);
    assert_eq!(d.throttle_reason, ThrottleReason::BatteryVeryLow);
    assert_eq!(d.effective_window_tokens, 8192);
    assert_eq!(d.max_output_tokens, 256);

    // ThermalCritical overrides BatteryCritical.
    let d = evaluate_phone_npu_budget(
        ThermalState::Critical,
        BatteryState { percent: 5, charging: false },
        4096,
        false,
        true,
    )
    .unwrap();
    assert!(!d.admitted);
    assert_eq!(d.throttle_reason, ThrottleReason::ThermalCritical);
}

#[test]
fn window_clamping_across_tiers() {
    for (req, expected) in [(1, 1024), (1024, 1024), (8192, 8192), (65536, 32768)] {
        let d = evaluate_phone_npu_budget(
            ThermalState::Nominal,
            BatteryState { percent: 80, charging: false },
            req,
            false,
            false,
        )
        .unwrap();
        assert_eq!(d.effective_window_tokens, expected, "nominal req={req}");
        assert_eq!(d.profile.as_ref().unwrap().window_tokens, expected);
    }

    let d_low = evaluate_phone_npu_budget(
        ThermalState::Serious,
        BatteryState { percent: 50, charging: false },
        1,
        false,
        false,
    )
    .unwrap();
    assert_eq!(d_low.effective_window_tokens, 1024);

    let d_high = evaluate_phone_npu_budget(
        ThermalState::Serious,
        BatteryState { percent: 50, charging: false },
        65536,
        false,
        false,
    )
    .unwrap();
    assert_eq!(d_high.effective_window_tokens, 8192);
}

#[test]
fn airplane_mode_forces_cloud_fallback_false_and_filters_providers() {
    let airplane = evaluate_phone_npu_budget(
        ThermalState::Nominal,
        BatteryState { percent: 80, charging: false },
        8192,
        true,
        true,
    )
    .unwrap();
    assert!(airplane.airplane_mode);
    assert!(!airplane.cloud_fallback_allowed);

    for provider in [
        "local_builtin",
        "  Ollama ",
        "LLAMACPP",
        "lmstudio",
        "vllm",
        "mlx",
        "basalt",
        "magnitude",
    ] {
        assert!(
            check_airplane_acceptance(&airplane, provider).is_ok(),
            "expected local provider '{provider}' to be accepted"
        );
    }

    for rejected in ["", "   ", "claude", "gemini", "openrouter", "unknown_engine", "openai_compat"] {
        assert!(
            check_airplane_acceptance(&airplane, rejected).is_err(),
            "expected provider '{rejected}' to be rejected in airplane mode"
        );
    }

    let online = evaluate_phone_npu_budget(
        ThermalState::Nominal,
        BatteryState { percent: 80, charging: false },
        8192,
        false,
        true,
    )
    .unwrap();
    assert!(online.cloud_fallback_allowed);
    assert!(check_airplane_acceptance(&online, "claude").is_ok());

    let denied = evaluate_phone_npu_budget(
        ThermalState::Critical,
        BatteryState { percent: 50, charging: false },
        8192,
        false,
        true,
    )
    .unwrap();
    assert!(check_airplane_acceptance(&denied, "local_builtin").is_err());
}

#[test]
fn acceptance_rejects_invalid_provider_and_enforces_no_cloud_fallback() {
    let online = evaluate_phone_npu_budget(
        ThermalState::Nominal,
        BatteryState { percent: 80, charging: false },
        8192,
        false,
        true,
    )
    .unwrap();
    for bad in ["", "   ", "claude\n", "oll\0ama", "\t"] {
        let err = check_airplane_acceptance(&online, bad).unwrap_err();
        assert_eq!(err, "provider must be a non-empty valid identifier");
    }

    let no_cloud = evaluate_phone_npu_budget(
        ThermalState::Nominal,
        BatteryState { percent: 80, charging: false },
        8192,
        false,
        false,
    )
    .unwrap();
    assert!(!no_cloud.airplane_mode);
    assert!(!no_cloud.cloud_fallback_allowed);
    assert!(check_airplane_acceptance(&no_cloud, "ollama").is_ok());
    for bad in ["claude", "gemini", "unknown_engine", "openai_compat"] {
        assert!(
            check_airplane_acceptance(&no_cloud, bad).is_err(),
            "expected '{bad}' to be rejected when cloud_fallback_allowed is false"
        );
    }

    let mut zero_window = online.clone();
    zero_window.admitted = true;
    zero_window.effective_window_tokens = 0;
    assert!(check_airplane_acceptance(&zero_window, "local_builtin").is_err());

    let long_provider = "x".repeat(200);
    let err = check_airplane_acceptance(&no_cloud, &long_provider).unwrap_err();
    assert!(err.contains(&"x".repeat(64)));
    assert!(!err.contains(&"x".repeat(65)));
}
