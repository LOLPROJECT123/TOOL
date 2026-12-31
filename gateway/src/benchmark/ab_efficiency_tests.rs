use super::*;

fn default_meta() -> ArmMeta {
    ArmMeta {
        suite_name: "core-coding".to_string(),
        suite_version: 1,
        provider: "ExampleProvider".to_string(),
        model_id: "Example-Model-1".to_string(),
    }
}

fn task(id: &str, passed: bool, total_tokens: u64, cost_usd: f64) -> TaskMeasurement {
    TaskMeasurement {
        task_id: id.to_string(),
        passed,
        total_tokens,
        cost_usd,
    }
}

#[test]
fn rejects_suite_mismatch() {
    let a = default_meta();
    let mut b = default_meta();
    b.suite_name = "other-suite".to_string();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 5.0,
    };
    assert_eq!(evaluate_same_model_ab(&a, &b, &[], &[], &claim), Err(AbError::SuiteMismatch));

    let mut b_ver = default_meta();
    b_ver.suite_version = 2;
    assert_eq!(evaluate_same_model_ab(&a, &b_ver, &[], &[], &claim), Err(AbError::SuiteMismatch));
}

#[test]
fn rejects_model_mismatch_and_allows_case_normalization() {
    let a = default_meta();
    let mut b = default_meta();
    b.model_id = "example-model-2".to_string();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 5.0,
    };
    assert_eq!(evaluate_same_model_ab(&a, &b, &[], &[], &claim), Err(AbError::ModelMismatch));

    let mut b_prov = default_meta();
    b_prov.provider = "other-provider".to_string();
    assert_eq!(evaluate_same_model_ab(&a, &b_prov, &[], &[], &claim), Err(AbError::ModelMismatch));

    let mut b_case = default_meta();
    b_case.provider = " exampleprovider ".to_string();
    b_case.model_id = "example-model-1".to_string();
    let report = evaluate_same_model_ab(&a, &b_case, &[], &[], &claim).expect("case-normalized match");
    assert_eq!(report.verdict, ClaimVerdict::InsufficientTasks);
}

#[test]
fn rejects_invalid_metadata() {
    let valid = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 10.0,
        max_solve_rate_drop_pp: 2.0,
    };

    let mut bad = default_meta();
    bad.suite_version = 0;
    assert_eq!(
        evaluate_same_model_ab(&bad, &valid, &[], &[], &claim),
        Err(AbError::InvalidInput("suite_version"))
    );

    let mut bad_name = default_meta();
    bad_name.suite_name = "   ".to_string();
    assert_eq!(
        evaluate_same_model_ab(&bad_name, &valid, &[], &[], &claim),
        Err(AbError::InvalidInput("suite_name"))
    );

    let mut hidden = default_meta();
    hidden.model_id = "model\u{200B}1".to_string();
    assert_eq!(
        evaluate_same_model_ab(&hidden, &valid, &[], &[], &claim),
        Err(AbError::InvalidInput("model_id"))
    );
}

#[test]
fn rejects_duplicate_empty_and_invalid_tasks() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 5.0,
    };

    let dup = vec![task("t1", true, 100, 0.01), task(" t1 ", true, 120, 0.02)];
    assert_eq!(
        evaluate_same_model_ab(&meta, &meta, &dup, &[], &claim),
        Err(AbError::DuplicateTaskId("t1".to_string()))
    );

    let empty = vec![task("  ", true, 100, 0.01)];
    assert_eq!(
        evaluate_same_model_ab(&meta, &meta, &empty, &[], &claim),
        Err(AbError::InvalidInput("task_id"))
    );

    let ctrl = vec![task("t\n1", true, 100, 0.01)];
    assert_eq!(
        evaluate_same_model_ab(&meta, &meta, &ctrl, &[], &claim),
        Err(AbError::InvalidInput("task_id"))
    );

    for bad_cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.001] {
        let tasks = vec![task("t1", true, 100, bad_cost)];
        assert_eq!(
            evaluate_same_model_ab(&meta, &meta, &tasks, &[], &claim),
            Err(AbError::InvalidInput("cost_usd"))
        );
    }
}

#[test]
fn rejects_invalid_claim_spec() {
    let meta = default_meta();
    for bad_savings in [0.0, -5.0, 100.1, f64::NAN, f64::INFINITY] {
        let claim = ClaimSpec {
            claimed_token_savings_pct: bad_savings,
            max_solve_rate_drop_pp: 5.0,
        };
        assert_eq!(
            evaluate_same_model_ab(&meta, &meta, &[], &[], &claim),
            Err(AbError::InvalidInput("claimed_token_savings_pct"))
        );
    }

    for bad_drop in [-0.1, 100.1, f64::NAN, f64::NEG_INFINITY] {
        let claim = ClaimSpec {
            claimed_token_savings_pct: 10.0,
            max_solve_rate_drop_pp: bad_drop,
        };
        assert_eq!(
            evaluate_same_model_ab(&meta, &meta, &[], &[], &claim),
            Err(AbError::InvalidInput("max_solve_rate_drop_pp"))
        );
    }
}

#[test]
fn rejects_too_many_tasks() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let tasks: Vec<TaskMeasurement> = (0..=MAX_TASKS)
        .map(|i| task(&format!("task-{i}"), true, 100, 0.01))
        .collect();
    assert_eq!(evaluate_same_model_ab(&meta, &meta, &tasks, &[], &claim), Err(AbError::TooManyTasks));
}

#[test]
fn under_twenty_matched_tasks_returns_insufficient_tasks() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 50.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let a: Vec<TaskMeasurement> = (0..19)
        .map(|i| task(&format!("t{i:02}"), true, 1000, 0.10))
        .collect();
    let b: Vec<TaskMeasurement> = (0..19)
        .map(|i| task(&format!("t{i:02}"), true, 400, 0.04))
        .collect();

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.matched_tasks, 19);
    assert_eq!(report.verdict, ClaimVerdict::InsufficientTasks);
}

#[test]
fn reproduces_fifty_seven_pct_claim_with_sixty_pct_savings_and_no_solve_drop() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 57.0,
        max_solve_rate_drop_pp: 0.0,
    };
    let a: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 1000, 0.10))
        .collect();
    let b: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 400, 0.04))
        .collect();

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.matched_tasks, MIN_REPRODUCIBLE_TASKS);
    assert_eq!(report.verdict, ClaimVerdict::Reproduced);
    assert_eq!(report.overall_token_savings_pct, Some(60.0));
    assert_eq!(report.token_savings_pct_ci_95, Some((60.0, 60.0)));
    assert_eq!(report.solve_diff_ci_95, (0.0, 0.0));
    assert!((report.arm_a.cost_per_success_usd.expect("arm_a cps") - 0.10).abs() < 1e-12);
    assert!((report.arm_b.cost_per_success_usd.expect("arm_b cps") - 0.04).abs() < 1e-12);
}

#[test]
fn refutes_when_high_savings_has_severe_solve_drop() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 50.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let a: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 1000, 0.10))
        .collect();
    let b: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), false, 200, 0.02))
        .collect();

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.verdict, ClaimVerdict::Refuted);
    assert_eq!(report.arm_b.solved, 0);
    assert_eq!(report.arm_b.cost_per_success_usd, None);
}

#[test]
fn refutes_when_token_savings_are_too_low() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 50.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let a: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 1000, 0.10))
        .collect();
    let b: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 850, 0.085))
        .collect();

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.verdict, ClaimVerdict::Refuted);
}

#[test]
fn inconclusive_under_mixed_variance() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 30.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let a: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 1000, 0.10))
        .collect();
    // Half save 60%, half save 0% -> mean 30%, CI straddles 30%.
    let b: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| {
            let tokens = if i % 2 == 0 { 400 } else { 1000 };
            let cost = if i % 2 == 0 { 0.04 } else { 0.10 };
            task(&format!("t{i:02}"), true, tokens, cost)
        })
        .collect();

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.verdict, ClaimVerdict::Inconclusive);
}

#[test]
fn zero_solved_and_zero_arm_a_tokens() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 25.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let a: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), false, 0, 0.0))
        .collect();
    let b: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), false, 0, 0.0))
        .collect();

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.arm_a.cost_per_success_usd, None);
    assert_eq!(report.arm_b.cost_per_success_usd, None);
    assert_eq!(report.overall_token_savings_pct, None);
    assert_eq!(report.token_savings_pct_ci_95, None);
    assert_eq!(report.verdict, ClaimVerdict::Inconclusive);
}

#[test]
fn digest_is_deterministic_under_input_reordering() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 40.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let a_ordered: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), i % 3 != 0, 1000 + i as u64 * 10, 0.10))
        .collect();
    let b_ordered: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), i % 3 != 0, 500 + i as u64 * 5, 0.05))
        .collect();

    let mut a_rev = a_ordered.clone();
    let mut b_rev = b_ordered.clone();
    a_rev.reverse();
    b_rev.reverse();

    let r1 = evaluate_same_model_ab(&meta, &meta, &a_ordered, &b_ordered, &claim).expect("r1");
    let r2 = evaluate_same_model_ab(&meta, &meta, &a_rev, &b_rev, &claim).expect("r2");
    assert_eq!(r1.eval_digest, r2.eval_digest);
    assert_eq!(r1.token_savings_pct_ci_95, r2.token_savings_pct_ci_95);
    assert_eq!(r1.solve_diff_ci_95, r2.solve_diff_ci_95);
    assert_eq!(r1.verdict, r2.verdict);
}

#[test]
fn simpsons_paradox_never_returns_reproduced() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 30.0,
        max_solve_rate_drop_pp: 5.0,
    };
    // 19 small tasks save 80%, 1 huge task regresses by 50% (overall savings negative).
    let mut a: Vec<TaskMeasurement> = (0..19)
        .map(|i| task(&format!("t{i:02}"), true, 100, 0.01))
        .collect();
    let mut b: Vec<TaskMeasurement> = (0..19)
        .map(|i| task(&format!("t{i:02}"), true, 20, 0.002))
        .collect();
    a.push(task("t19", true, 10_000, 1.00));
    b.push(task("t19", true, 15_000, 1.50));

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert!(report.overall_token_savings_pct.expect("overall savings") < 0.0);
    assert_ne!(report.verdict, ClaimVerdict::Reproduced);
    assert_eq!(report.verdict, ClaimVerdict::Refuted);
}

#[test]
fn zero_token_arm_a_tasks_shrinking_usable_pairs_never_reproduced() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 50.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let mut a: Vec<TaskMeasurement> = (0..19)
        .map(|i| task(&format!("t{i:02}"), true, 0, 0.0))
        .collect();
    let mut b: Vec<TaskMeasurement> = (0..19)
        .map(|i| task(&format!("t{i:02}"), true, 500, 0.05))
        .collect();
    a.push(task("t19", true, 1000, 0.10));
    b.push(task("t19", true, 100, 0.01));

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.matched_tasks, 20);
    assert_eq!(report.verdict, ClaimVerdict::Inconclusive);
}

#[test]
fn selective_task_attrition_never_returns_reproduced() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 50.0,
        max_solve_rate_drop_pp: 5.0,
    };
    let mut a: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 1000, 0.10))
        .collect();
    let b: Vec<TaskMeasurement> = (0..MIN_REPRODUCIBLE_TASKS)
        .map(|i| task(&format!("t{i:02}"), true, 400, 0.04))
        .collect();
    // Extra task present only in arm A.
    a.push(task("t99-dropped", true, 5000, 0.50));

    let report = evaluate_same_model_ab(&meta, &meta, &a, &b, &claim).expect("valid report");
    assert_eq!(report.matched_tasks, MIN_REPRODUCIBLE_TASKS);
    assert_ne!(report.verdict, ClaimVerdict::Reproduced);
    assert_eq!(report.verdict, ClaimVerdict::Inconclusive);
}

#[test]
fn rejects_excessive_cost_and_total_tokens_overflow() {
    let meta = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 5.0,
    };

    let expensive = vec![task("t1", true, 100, MAX_TASK_COST_USD + 0.01)];
    assert_eq!(
        evaluate_same_model_ab(&meta, &meta, &expensive, &[], &claim),
        Err(AbError::InvalidInput("cost_usd"))
    );

    let overflow_a = vec![task("t1", true, u64::MAX, 0.10), task("t2", true, 1, 0.10)];
    let overflow_b = vec![task("t1", true, 10, 0.01), task("t2", true, 10, 0.01)];
    assert_eq!(
        evaluate_same_model_ab(&meta, &meta, &overflow_a, &overflow_b, &claim),
        Err(AbError::InvalidInput("total_tokens"))
    );
}

#[test]
fn negative_zero_and_positive_zero_produce_identical_digest() {
    let meta = default_meta();
    let claim_pos = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 0.0,
    };
    let claim_neg = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: -0.0,
    };
    let a_pos = vec![task("t1", true, 1000, 0.0)];
    let b_pos = vec![task("t1", true, 500, 0.0)];
    let a_neg = vec![task("t1", true, 1000, -0.0)];
    let b_neg = vec![task("t1", true, 500, -0.0)];

    let r_pos = evaluate_same_model_ab(&meta, &meta, &a_pos, &b_pos, &claim_pos).expect("pos");
    let r_neg = evaluate_same_model_ab(&meta, &meta, &a_neg, &b_neg, &claim_neg).expect("neg");
    assert_eq!(r_pos.eval_digest, r_neg.eval_digest);
}

#[test]
fn rejects_unicode_tag_soft_hyphen_and_oversized_labels() {
    let valid = default_meta();
    let claim = ClaimSpec {
        claimed_token_savings_pct: 20.0,
        max_solve_rate_drop_pp: 5.0,
    };

    // Unicode Tag character (U+E0001) and soft hyphen (U+00AD).
    let mut tag = default_meta();
    tag.suite_name = "suite\u{E0001}".to_string();
    assert_eq!(
        evaluate_same_model_ab(&tag, &valid, &[], &[], &claim),
        Err(AbError::InvalidInput("suite_name"))
    );

    let mut shy = default_meta();
    shy.provider = "prov\u{00AD}ider".to_string();
    assert_eq!(
        evaluate_same_model_ab(&shy, &valid, &[], &[], &claim),
        Err(AbError::InvalidInput("provider"))
    );

    let oversized_task = vec![task(&"x".repeat(MAX_LABEL_CHARS + 1), true, 100, 0.01)];
    assert_eq!(
        evaluate_same_model_ab(&valid, &valid, &oversized_task, &[], &claim),
        Err(AbError::InvalidInput("task_id"))
    );

    let mut oversized_model = default_meta();
    oversized_model.model_id = "m".repeat(MAX_LABEL_CHARS + 1);
    assert_eq!(
        evaluate_same_model_ab(&oversized_model, &valid, &[], &[], &claim),
        Err(AbError::InvalidInput("model_id"))
    );
}
