use super::*;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn check(name: &str, conclusion: &str) -> CheckRun {
    CheckRun {
        name: name.to_string(),
        conclusion: conclusion.to_string(),
    }
}

fn green_evidence() -> MergeEvidence {
    MergeEvidence {
        repo: "acme/widget".to_string(),
        pr_number: 38,
        head_sha: SHA_A.to_string(),
        expected_head_sha: SHA_A.to_string(),
        required_checks: vec!["build".to_string(), "test".to_string()],
        observed_checks: vec![
            check("build", "success"),
            check("test", "SUCCESS"),
            check("lint", "success"),
        ],
        mergeable: Mergeable::Clean,
        unresolved_change_requests: 0,
        unresolved_suspicious_count: 0,
        owner_approval_head_sha: Some(SHA_A.to_string()),
        local_git_clean: Some(true),
    }
}

#[test]
fn all_green_is_ready() {
    let verdict = evaluate_merge_gate(&green_evidence());
    assert!(verdict.ready, "expected ready verdict, got {:?}", verdict.blockers);
    assert!(verdict.blockers.is_empty());
    assert_eq!(verdict.head_sha, SHA_A);
    assert_eq!(verdict.passed_required_checks, 2);
    assert_eq!(verdict.total_required_checks, 2);
    assert_eq!(verdict.evidence_digest.len(), 64);
}

#[test]
fn head_sha_mismatch_blocks() {
    let mut ev = green_evidence();
    ev.expected_head_sha = SHA_B.to_string();
    let verdict = evaluate_merge_gate(&ev);
    assert!(!verdict.ready);
    assert!(verdict.blockers.contains(&GateBlocker::HeadShaMismatch {
        head_sha: SHA_A.to_string(),
        expected_head_sha: SHA_B.to_string(),
    }));
}

#[test]
fn stale_approval_sha_blocks() {
    let mut ev = green_evidence();
    ev.owner_approval_head_sha = Some(SHA_B.to_string());
    let verdict = evaluate_merge_gate(&ev);
    assert!(!verdict.ready);
    assert!(verdict.blockers.contains(&GateBlocker::MissingOwnerApprovalForHead {
        head_sha: SHA_A.to_string(),
        approved_sha: Some(SHA_B.to_string()),
    }));
}

#[test]
fn missing_approval_blocks() {
    let mut ev = green_evidence();
    ev.owner_approval_head_sha = None;
    let verdict = evaluate_merge_gate(&ev);
    assert!(!verdict.ready);
    assert!(verdict.blockers.contains(&GateBlocker::MissingOwnerApprovalForHead {
        head_sha: SHA_A.to_string(),
        approved_sha: None,
    }));
}

#[test]
fn invalid_repo_sha_and_pr_number_block() {
    for bad_repo in [
        "",
        "no-slash",
        "a/b/c",
        "/repo",
        "owner/",
        "owner/re..po",
        ".owner/repo",
        "owner-/repo",
        "owner/.repo",
        "owner/repo-",
        "owner/repo with space",
    ] {
        assert!(!is_valid_repo(bad_repo), "expected invalid repo: {bad_repo:?}");
    }
    let long_repo = format!("{}/{}", "a".repeat(100), "b".repeat(100));
    assert!(!is_valid_repo(&long_repo)); // 201 chars
    assert!(is_valid_repo("acme/my_repo-1.2"));

    for bad_sha in [
        "",
        "abc",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "gggggggggggggggggggggggggggggggggggggggg",
    ] {
        assert!(!is_full_sha(bad_sha), "expected invalid sha: {bad_sha:?}");
    }

    let mut ev = green_evidence();
    ev.repo = "bad..owner/repo".to_string();
    ev.pr_number = 0;
    ev.head_sha = "not-a-sha".to_string();
    ev.expected_head_sha = "also-not-a-sha".to_string();
    let verdict = evaluate_merge_gate(&ev);
    assert!(!verdict.ready);
    let invalid_count = verdict
        .blockers
        .iter()
        .filter(|b| matches!(b, GateBlocker::InvalidEvidence { .. }))
        .count();
    assert_eq!(invalid_count, 4);
}

#[test]
fn duplicate_required_check_with_failure_and_success_blocks() {
    let mut ev = green_evidence();
    ev.observed_checks = vec![
        check("build", "success"),
        check("build", "failure"),
        check("test", "success"),
    ];
    let verdict = evaluate_merge_gate(&ev);
    assert!(!verdict.ready);
    assert_eq!(verdict.passed_required_checks, 1);
    assert!(verdict.blockers.contains(&GateBlocker::RequiredCheckNotPassing {
        check: "build".to_string(),
        conclusion: "failure".to_string(),
    }));
    assert!(verdict.blockers.contains(&GateBlocker::ObservedCheckFailed {
        check: "build".to_string(),
        conclusion: "failure".to_string(),
    }));
}

#[test]
fn missing_required_check_blocks() {
    let mut ev = green_evidence();
    ev.observed_checks = vec![check("build", "success")];
    let verdict = evaluate_merge_gate(&ev);
    assert!(!verdict.ready);
    assert_eq!(verdict.passed_required_checks, 1);
    assert!(verdict.blockers.contains(&GateBlocker::RequiredCheckMissing {
        check: "test".to_string(),
    }));
}

#[test]
fn optional_check_failed_cancelled_and_pending_block() {
    let mut ev = green_evidence();
    ev.observed_checks.push(check("opt-fail", "failure"));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::ObservedCheckFailed {
        check: "opt-fail".to_string(),
        conclusion: "failure".to_string(),
    }));

    let mut ev = green_evidence();
    ev.observed_checks.push(check("opt-cancel", "cancelled"));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::ObservedCheckFailed {
        check: "opt-cancel".to_string(),
        conclusion: "cancelled".to_string(),
    }));

    for pending in ["", "pending", "queued", "in_progress", "waiting", "requested"] {
        let mut ev = green_evidence();
        ev.observed_checks.push(check("opt-wait", pending));
        let v = evaluate_merge_gate(&ev);
        assert!(!v.ready, "pending conclusion {pending:?} must block");
        assert!(v.blockers.contains(&GateBlocker::ObservedCheckPending {
            check: "opt-wait".to_string(),
            conclusion: pending.to_string(),
        }));
    }
}

#[test]
fn non_clean_mergeable_states_block() {
    for (state, expected) in [
        (Mergeable::Conflicting, "conflicting"),
        (Mergeable::Unknown, "unknown"),
    ] {
        let mut ev = green_evidence();
        ev.mergeable = state;
        let v = evaluate_merge_gate(&ev);
        assert!(!v.ready);
        assert!(v.blockers.contains(&GateBlocker::NotMergeableClean {
            mergeable: expected.to_string(),
        }));
    }
}

#[test]
fn unresolved_feedback_blocks() {
    let mut ev = green_evidence();
    ev.unresolved_change_requests = 1;
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::UnresolvedFeedback {
        change_requests: 1,
        suspicious: 0,
    }));

    let mut ev = green_evidence();
    ev.unresolved_suspicious_count = 2;
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::UnresolvedFeedback {
        change_requests: 0,
        suspicious: 2,
    }));
}

#[test]
fn local_git_clean_false_blocks_and_none_is_allowed() {
    let mut ev = green_evidence();
    ev.local_git_clean = Some(false);
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::LocalGitConflict));

    let mut ev = green_evidence();
    ev.local_git_clean = None;
    let v = evaluate_merge_gate(&ev);
    assert!(v.ready);
    assert!(v.blockers.is_empty());
}

#[test]
fn no_required_checks_and_blank_checks_block() {
    let mut ev = green_evidence();
    ev.required_checks.clear();
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::NoRequiredChecks));

    let mut ev = green_evidence();
    ev.required_checks.push("   ".to_string());
    ev.observed_checks.push(check("  ", "success"));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    let invalid_count = v
        .blockers
        .iter()
        .filter(|b| matches!(b, GateBlocker::InvalidEvidence { .. }))
        .count();
    assert_eq!(invalid_count, 2);
}

#[test]
fn too_many_observed_checks_blocks() {
    let mut ev = green_evidence();
    ev.observed_checks = (0..=MAX_CHECKS)
        .map(|i| check(&format!("check-{i}"), "success"))
        .collect();
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.contains(&GateBlocker::TooManyObservedChecks {
        count: MAX_CHECKS + 1,
        max: MAX_CHECKS,
    }));
}

#[test]
fn digest_stable_under_reordering_and_sensitive_to_every_field() {
    let base = green_evidence();
    let base_digest = evaluate_merge_gate(&base).evidence_digest;

    let mut reordered = base.clone();
    reordered.required_checks = vec![" test ".to_string(), "build".to_string()];
    reordered.observed_checks = vec![
        check("lint", "SUCCESS"),
        check(" test ", "success"),
        check("build", "Success"),
    ];
    assert_eq!(evaluate_merge_gate(&reordered).evidence_digest, base_digest);

    let mut c = base.clone();
    c.repo = "acme/other".to_string();
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.pr_number = 39;
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.head_sha = SHA_B.to_string();
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.expected_head_sha = SHA_B.to_string();
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.required_checks.push("lint".to_string());
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.observed_checks.push(check("extra", "success"));
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.mergeable = Mergeable::Unknown;
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.unresolved_change_requests = 1;
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.unresolved_suspicious_count = 1;
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.owner_approval_head_sha = None;
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);

    let mut c = base.clone();
    c.local_git_clean = None;
    assert_ne!(evaluate_merge_gate(&c).evidence_digest, base_digest);
}

#[test]
fn optional_check_unknown_conclusions_block_and_skipped_neutral_allow() {
    for bad in ["stale", "error", "canceled", "aborted", "unknown_weird"] {
        let mut ev = green_evidence();
        ev.observed_checks.push(check("opt-bad", bad));
        let v = evaluate_merge_gate(&ev);
        assert!(!v.ready, "conclusion {bad:?} must block");
        assert!(v.blockers.contains(&GateBlocker::ObservedCheckFailed {
            check: "opt-bad".to_string(),
            conclusion: bad.to_string(),
        }));
    }

    for allowed in ["skipped", "neutral", "SKIPPED", "Neutral"] {
        let mut ev = green_evidence();
        ev.observed_checks.push(check("opt-ok", allowed));
        let v = evaluate_merge_gate(&ev);
        assert!(v.ready, "conclusion {allowed:?} should be allowed, got {:?}", v.blockers);
        assert!(v.blockers.is_empty());
    }
}

#[test]
fn case_variant_duplicate_required_check_blocks() {
    let mut ev = green_evidence();
    ev.required_checks = vec!["CodeQL".to_string()];
    ev.observed_checks = vec![
        check("CodeQL", "success"),
        check("codeql", "failure"),
    ];
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert_eq!(v.passed_required_checks, 0);
    assert!(v.blockers.contains(&GateBlocker::RequiredCheckNotPassing {
        check: "CodeQL".to_string(),
        conclusion: "failure".to_string(),
    }));
    assert!(v.blockers.contains(&GateBlocker::ObservedCheckFailed {
        check: "codeql".to_string(),
        conclusion: "failure".to_string(),
    }));
}

#[test]
fn control_hidden_chars_and_oversized_check_fields_rejected() {
    // Control char in required check name
    let mut ev = green_evidence();
    ev.required_checks.push("bad\ncheck".to_string());
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.iter().any(|b| matches!(b, GateBlocker::InvalidEvidence { .. })));

    // Hidden zero-width char in observed check name
    let mut ev = green_evidence();
    ev.observed_checks.push(check("lint\u{200B}", "success"));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.iter().any(|b| matches!(b, GateBlocker::InvalidEvidence { .. })));

    // Control char in observed conclusion
    let mut ev = green_evidence();
    ev.observed_checks.push(check("extra", "success\x00"));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.iter().any(|b| matches!(b, GateBlocker::InvalidEvidence { .. })));

    // Oversized check name (> 1000 bytes)
    let mut ev = green_evidence();
    ev.observed_checks.push(check(&"x".repeat(1001), "success"));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.iter().any(|b| matches!(b, GateBlocker::InvalidEvidence { .. })));

    // Oversized conclusion (> 40 bytes)
    let mut ev = green_evidence();
    ev.observed_checks.push(check("extra", &"s".repeat(41)));
    let v = evaluate_merge_gate(&ev);
    assert!(!v.ready);
    assert!(v.blockers.iter().any(|b| matches!(b, GateBlocker::InvalidEvidence { .. })));
}

#[test]
fn blank_check_name_changes_evidence_digest() {
    let base = green_evidence();
    let base_digest = evaluate_merge_gate(&base).evidence_digest;

    let mut with_blank_req = base.clone();
    with_blank_req.required_checks.push("   ".to_string());
    assert_ne!(evaluate_merge_gate(&with_blank_req).evidence_digest, base_digest);

    let mut with_blank_obs = base.clone();
    with_blank_obs.observed_checks.push(check("  ", "success"));
    assert_ne!(evaluate_merge_gate(&with_blank_obs).evidence_digest, base_digest);
}
