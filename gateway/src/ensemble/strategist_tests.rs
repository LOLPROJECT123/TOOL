use super::*;

fn default_config() -> StrategistConfig {
    StrategistConfig {
        max_steps: 4,
        max_consecutive_failures: 2,
        max_budget_nano_usd: 1_000,
        local_only: true,
        require_independent_verifier: true,
    }
}

fn local_proposal(summary: &str, cost: u128) -> StepProposal {
    StepProposal {
        worker_id: "worker-a".to_string(),
        verifier_id: Some("verifier-b".to_string()),
        provider: "ollama".to_string(),
        model_id: "local-small".to_string(),
        target_files: vec!["src\\main.rs".to_string(), "src/lib.rs".to_string()],
        action_summary: summary.to_string(),
        estimated_cost_nano_usd: cost,
    }
}

#[test]
fn config_validation_enforces_bounds() {
    assert!(default_config().validate().is_ok());

    let mut cfg = default_config();
    cfg.max_steps = 0;
    assert!(matches!(cfg.validate(), Err(StrategistError::InvalidConfig(_))));

    cfg.max_steps = MAX_ALLOWED_STEPS + 1;
    assert!(matches!(cfg.validate(), Err(StrategistError::InvalidConfig(_))));

    cfg.max_steps = MAX_ALLOWED_STEPS;
    cfg.max_consecutive_failures = 0;
    assert!(matches!(cfg.validate(), Err(StrategistError::InvalidConfig(_))));

    cfg.max_consecutive_failures = MAX_ALLOWED_CONSECUTIVE_FAILURES + 1;
    assert!(matches!(cfg.validate(), Err(StrategistError::InvalidConfig(_))));

    cfg.max_consecutive_failures = MAX_ALLOWED_CONSECUTIVE_FAILURES;
    assert!(cfg.validate().is_ok());
}

#[test]
fn local_only_blocks_third_party_provider_case_insensitively() {
    let mut lp = StrategistLoop::new(default_config()).unwrap();
    let mut prop = local_proposal("summarize diff", 0);
    prop.provider = "OpenAI".to_string();

    let err = lp.admit_step(&prop).unwrap_err();
    assert_eq!(err, StrategistError::LocalOnlyViolation("openai".to_string()));
    assert_eq!(lp.steps_executed(), 0);
    assert_eq!(lp.status(), &LoopStatus::Running);
}

#[test]
fn local_only_fails_closed_on_unknown_cloud_providers() {
    for provider in ["anthropic", "groq", "custom_cloud"] {
        let mut lp = StrategistLoop::new(default_config()).unwrap();
        let mut prop = local_proposal("summarize diff", 0);
        prop.provider = provider.to_string();
        assert_eq!(
            lp.admit_step(&prop),
            Err(StrategistError::LocalOnlyViolation(provider.to_string()))
        );
    }
}

#[test]
fn self_verification_forbidden_on_admit_and_record_outcome() {
    let mut lp = StrategistLoop::new(default_config()).unwrap();

    // Case-insensitive match refused at admit_step
    let mut self_prop = local_proposal("edit file", 10);
    self_prop.verifier_id = Some("WORKER-A".to_string());
    assert_eq!(
        lp.admit_step(&self_prop),
        Err(StrategistError::SelfVerificationForbidden)
    );
    assert_eq!(lp.steps_executed(), 0);

    // Missing verifier refused at admit_step when require_independent_verifier is true
    let mut missing_prop = local_proposal("edit file", 10);
    missing_prop.verifier_id = None;
    assert!(matches!(
        lp.admit_step(&missing_prop),
        Err(StrategistError::InvalidProposal(_))
    ));
    assert_eq!(lp.steps_executed(), 0);

    // Valid admit with independent verifier
    let admitted = lp.admit_step(&local_proposal("edit file", 10)).unwrap();

    // Missing verifier refused on Passed; step remains pending
    assert_eq!(
        lp.record_outcome(admitted.seq, StepOutcome::Passed, 10, None),
        Err(StrategistError::SelfVerificationForbidden)
    );
    // Matching verifier (case mismatch) refused on Passed; step remains pending
    assert_eq!(
        lp.record_outcome(admitted.seq, StepOutcome::Passed, 10, Some("Worker-A")),
        Err(StrategistError::SelfVerificationForbidden)
    );
    // Verifier swap refused on Passed; step remains pending
    assert_eq!(
        lp.record_outcome(admitted.seq, StepOutcome::Passed, 10, Some("verifier-c")),
        Err(StrategistError::SelfVerificationForbidden)
    );
    // Independent verifier succeeds
    let status = lp
        .record_outcome(admitted.seq, StepOutcome::Passed, 10, Some("verifier-b"))
        .unwrap();
    assert_eq!(status, LoopStatus::Running);
    assert_eq!(lp.spent_nano_usd(), 10);
}

#[test]
fn unicode_case_pair_and_hidden_chars_rejected() {
    let mut lp = StrategistLoop::new(default_config()).unwrap();

    let mut unicode_self = local_proposal("edit file", 0);
    unicode_self.worker_id = "worker-α".to_string();
    unicode_self.verifier_id = Some("worker-Α".to_string());
    assert_eq!(
        lp.admit_step(&unicode_self),
        Err(StrategistError::SelfVerificationForbidden)
    );

    let mut hidden_id = local_proposal("edit file", 0);
    hidden_id.worker_id = "worker\u{200b}-a".to_string();
    assert!(matches!(
        lp.admit_step(&hidden_id),
        Err(StrategistError::InvalidProposal(_))
    ));

    let mut padded_id = local_proposal("edit file", 0);
    padded_id.provider = " ollama ".to_string();
    assert!(matches!(
        lp.admit_step(&padded_id),
        Err(StrategistError::InvalidProposal(_))
    ));
}

#[test]
fn oversized_inputs_rejected_and_path_fingerprint_normalized() {
    let mut lp = StrategistLoop::new(default_config()).unwrap();

    let mut big_summary = local_proposal("ok", 0);
    big_summary.action_summary = "a".repeat(MAX_ACTION_SUMMARY_BYTES + 1);
    assert!(matches!(
        lp.admit_step(&big_summary),
        Err(StrategistError::InvalidProposal(_))
    ));

    let mut big_path = local_proposal("ok", 0);
    big_path.target_files = vec!["a".repeat(MAX_TARGET_FILE_BYTES + 1)];
    assert!(matches!(
        lp.admit_step(&big_path),
        Err(StrategistError::InvalidProposal(_))
    ));

    let mut p1 = local_proposal("patch", 0);
    p1.target_files = vec!["./src//a.rs".to_string()];
    let mut p2 = local_proposal("patch", 0);
    p2.target_files = vec!["src/a.rs".to_string()];
    assert_eq!(
        StrategistLoop::compute_fingerprint(&p1),
        StrategistLoop::compute_fingerprint(&p2)
    );
}

#[test]
fn budget_overshoot_preserves_prior_pause_reason() {
    let mut cfg = default_config();
    cfg.max_consecutive_failures = 1;
    cfg.max_budget_nano_usd = 100;
    let mut lp = StrategistLoop::new(cfg).unwrap();

    let s1 = lp.admit_step(&local_proposal("fail and overshoot", 50)).unwrap();
    let status = lp
        .record_outcome(
            s1.seq,
            StepOutcome::Failed {
                reason: "boom".to_string(),
            },
            150,
            Some("verifier-b"),
        )
        .unwrap();
    assert_eq!(
        status,
        LoopStatus::PausedForHuman {
            reason: "consecutive_failures:1".to_string()
        }
    );
}

#[test]
fn step_cap_transitions_to_paused_for_human() {
    let mut cfg = default_config();
    cfg.max_steps = 2;
    let mut lp = StrategistLoop::new(cfg).unwrap();

    let s1 = lp.admit_step(&local_proposal("step 1", 0)).unwrap();
    lp.record_outcome(s1.seq, StepOutcome::Passed, 0, Some("verifier-b"))
        .unwrap();

    let s2 = lp.admit_step(&local_proposal("step 2", 0)).unwrap();
    lp.record_outcome(s2.seq, StepOutcome::Passed, 0, Some("verifier-b"))
        .unwrap();

    let err = lp.admit_step(&local_proposal("step 3", 0)).unwrap_err();
    assert_eq!(err, StrategistError::StepCapReached(2));
    assert!(matches!(lp.status(), LoopStatus::PausedForHuman { .. }));
    assert!(matches!(
        lp.admit_step(&local_proposal("step 4", 0)),
        Err(StrategistError::LoopNotRunning(_))
    ));
}

#[test]
fn budget_cap_and_pending_reservation_prevent_concurrent_overspend() {
    let mut cfg = default_config();
    cfg.max_budget_nano_usd = 100;
    let mut lp = StrategistLoop::new(cfg).unwrap();

    // Reserve 60
    let s1 = lp.admit_step(&local_proposal("first", 60)).unwrap();
    // Concurrent request for 50 exceeds remaining 40 (60 reserved + 50 > 100)
    let err = lp.admit_step(&local_proposal("second", 50)).unwrap_err();
    assert_eq!(
        err,
        StrategistError::BudgetExceeded {
            spent_nano_usd: 60,
            requested_nano_usd: 50,
            max_budget_nano_usd: 100,
        }
    );
    assert!(matches!(lp.status(), LoopStatus::PausedForHuman { .. }));

    // Fresh loop: actual cost overshoot latches PausedForHuman
    let mut cfg2 = default_config();
    cfg2.max_budget_nano_usd = 100;
    let mut lp2 = StrategistLoop::new(cfg2).unwrap();
    let a = lp2.admit_step(&local_proposal("under est", 50)).unwrap();
    let status = lp2
        .record_outcome(a.seq, StepOutcome::Passed, 120, Some("verifier-b"))
        .unwrap();
    assert_eq!(
        status,
        LoopStatus::PausedForHuman {
            reason: "budget_exceeded".to_string()
        }
    );
    assert_eq!(lp2.spent_nano_usd(), 120);
    // Keep s1 used cleanly
    assert_eq!(s1.reserved_cost_nano_usd, 60);
}

#[test]
fn repeat_failure_loop_detection_ignores_target_file_order() {
    let mut cfg = default_config();
    cfg.max_steps = 6;
    cfg.max_consecutive_failures = 3;
    let mut lp = StrategistLoop::new(cfg).unwrap();

    let mut p1 = local_proposal("patch foo", 0);
    p1.target_files = vec!["b/file.rs".to_string(), "a\\file.rs".to_string()];
    let mut p2 = local_proposal("patch foo", 0);
    p2.target_files = vec!["a/file.rs".to_string(), "b/file.rs".to_string(), "a/file.rs".to_string()];

    assert_eq!(
        StrategistLoop::compute_fingerprint(&p1),
        StrategistLoop::compute_fingerprint(&p2)
    );

    let s1 = lp.admit_step(&p1).unwrap();
    lp.record_outcome(
        s1.seq,
        StepOutcome::Failed {
            reason: "lint fail".to_string(),
        },
        0,
        Some("verifier-b"),
    )
    .unwrap();

    let s2 = lp.admit_step(&p2).unwrap();
    lp.record_outcome(
        s2.seq,
        StepOutcome::Failed {
            reason: "lint fail again".to_string(),
        },
        0,
        Some("verifier-b"),
    )
    .unwrap();

    let err = lp.admit_step(&p1).unwrap_err();
    match err {
        StrategistError::LoopDetected { fingerprint } => {
            assert_eq!(fingerprint, s1.action_fingerprint);
        }
        other => panic!("expected LoopDetected, got {other:?}"),
    }
    assert!(matches!(lp.status(), LoopStatus::PausedForHuman { .. }));
}

#[test]
fn consecutive_failure_cap_resets_on_passed() {
    let mut cfg = default_config();
    cfg.max_steps = 6;
    cfg.max_consecutive_failures = 2;
    let mut lp = StrategistLoop::new(cfg).unwrap();

    let s1 = lp.admit_step(&local_proposal("attempt 1", 0)).unwrap();
    lp.record_outcome(
        s1.seq,
        StepOutcome::Failed {
            reason: "err".to_string(),
        },
        0,
        Some("verifier-b"),
    )
    .unwrap();
    assert_eq!(lp.consecutive_failures(), 1);

    let s2 = lp.admit_step(&local_proposal("attempt 2", 0)).unwrap();
    lp.record_outcome(s2.seq, StepOutcome::Passed, 0, Some("verifier-b"))
        .unwrap();
    assert_eq!(lp.consecutive_failures(), 0);
    assert_eq!(lp.status(), &LoopStatus::Running);

    let s3 = lp.admit_step(&local_proposal("attempt 3", 0)).unwrap();
    lp.record_outcome(
        s3.seq,
        StepOutcome::Failed {
            reason: "err".to_string(),
        },
        0,
        Some("verifier-b"),
    )
    .unwrap();
    let s4 = lp.admit_step(&local_proposal("attempt 4", 0)).unwrap();
    let status = lp
        .record_outcome(
            s4.seq,
            StepOutcome::Failed {
                reason: "err".to_string(),
            },
            0,
            Some("verifier-b"),
        )
        .unwrap();
    assert_eq!(
        status,
        LoopStatus::PausedForHuman {
            reason: "consecutive_failures:2".to_string()
        }
    );
}

#[test]
fn trace_redacts_secrets_and_enforces_max_trace_events() {
    let mut cfg = default_config();
    cfg.max_steps = MAX_ALLOWED_STEPS;
    let mut lp = StrategistLoop::new(cfg).unwrap();

    let secret_summary = format!(
        "leak sk-abcdefghijklmnopqrstuvwxyz0123456789 {}",
        "x".repeat(MAX_SUMMARY_BYTES * 2)
    );
    let s1 = lp.admit_step(&local_proposal(&secret_summary, 0)).unwrap();
    let detail = &lp.trace()[0].detail;
    assert!(!detail.contains("sk-abcdefghijklmnopqrstuvwxyz0123456789"));
    assert!(detail.contains("[REDACTED_SECRET]"));
    assert!(detail.len() <= MAX_SUMMARY_BYTES);

    lp.record_outcome(s1.seq, StepOutcome::Passed, 0, Some("verifier-b"))
        .unwrap();

    // Push past MAX_TRACE_EVENTS via invalid/repeated calls on a fresh loop trace helper
    let mut lp2 = StrategistLoop::new(default_config()).unwrap();
    for i in 0..(MAX_TRACE_EVENTS + 10) {
        lp2.push_trace(TraceEntry {
            seq: i as u64,
            kind: "synthetic".to_string(),
            worker_id: "worker-a".to_string(),
            fingerprint: None,
            detail: "ok".to_string(),
            cost_nano_usd: 0,
        });
    }
    assert_eq!(lp2.trace().len(), MAX_TRACE_EVENTS);
    assert_eq!(lp2.trace()[0].seq, 10);
}

#[test]
fn unknown_and_double_resolved_steps_and_mark_completed() {
    let mut lp = StrategistLoop::new(default_config()).unwrap();

    assert_eq!(
        lp.record_outcome(99, StepOutcome::Passed, 0, Some("verifier-b")),
        Err(StrategistError::UnknownStep(99))
    );

    let s1 = lp.admit_step(&local_proposal("one", 5)).unwrap();
    // Cannot complete while step is pending
    assert!(matches!(
        lp.mark_completed(),
        Err(StrategistError::InvalidProposal(_))
    ));

    lp.record_outcome(s1.seq, StepOutcome::Passed, 5, Some("verifier-b"))
        .unwrap();
    assert_eq!(
        lp.record_outcome(s1.seq, StepOutcome::Passed, 5, Some("verifier-b")),
        Err(StrategistError::StepAlreadyResolved(s1.seq))
    );

    assert!(lp.mark_completed().is_ok());
    assert_eq!(lp.status(), &LoopStatus::Completed);
    assert!(matches!(
        lp.admit_step(&local_proposal("after done", 0)),
        Err(StrategistError::LoopNotRunning(_))
    ));
}
