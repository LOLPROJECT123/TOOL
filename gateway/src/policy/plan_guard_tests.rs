use super::plan_guard::*;

fn default_caps() -> PlanCaps {
    PlanCaps {
        max_agents: 4,
        max_tokens: 10_000,
        max_wall_clock_secs: 300,
        max_spend_usd: 5.0,
    }
}

fn node(id: &str, step_kind: &str, target: &str) -> PlanNode {
    PlanNode {
        id: id.into(),
        step_kind: step_kind.into(),
        target: target.into(),
    }
}

fn edge(from: &str, to: &str) -> PlanEdge {
    PlanEdge {
        from: from.into(),
        to: to.into(),
    }
}

fn approval_for(spec: &PlanSpec, now: i64) -> PlanApproval {
    PlanApproval {
        plan_sha256: plan_fingerprint(spec),
        requester_agent_id: "agent-alpha".into(),
        approver_id: "human-reviewer".into(),
        approved_at_unix: now - 10,
        expires_at_unix: now + 600,
    }
}

fn small_diamond_spec() -> PlanSpec {
    PlanSpec {
        plan_id: "plan-diamond".into(),
        start: "start".into(),
        terminals: vec!["end".into()],
        nodes: vec![
            node("start", "read", "repo"),
            node("branch_a", "analyze", "module_a"),
            node("branch_b", "analyze", "module_b"),
            node("end", "report", "summary"),
        ],
        edges: vec![
            edge("start", "branch_a"),
            edge("start", "branch_b"),
            edge("branch_a", "end"),
            edge("branch_b", "end"),
        ],
        caps: default_caps(),
    }
}

fn chained_diamonds_spec(stages: usize) -> PlanSpec {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for i in 0..=stages {
        nodes.push(node(&format!("j{i}"), "join", &format!("stage_{i}")));
    }
    for i in 0..stages {
        let a = format!("a{i}");
        let b = format!("b{i}");
        nodes.push(node(&a, "branch", &format!("left_{i}")));
        nodes.push(node(&b, "branch", &format!("right_{i}")));
        edges.push(edge(&format!("j{i}"), &a));
        edges.push(edge(&format!("j{i}"), &b));
        edges.push(edge(&a, &format!("j{}", i + 1)));
        edges.push(edge(&b, &format!("j{}", i + 1)));
    }
    PlanSpec {
        plan_id: format!("chained-{stages}"),
        start: "j0".into(),
        terminals: vec![format!("j{stages}")],
        nodes,
        edges,
        caps: default_caps(),
    }
}

#[test]
fn chained_diamonds_exactly_256_paths_succeeds() {
    let spec = chained_diamonds_spec(8); // 2^8 = 256
    let paths = enumerate_plan_paths(&spec).expect("256 paths must succeed");
    assert_eq!(paths.len(), MAX_PLAN_PATHS);
}

#[test]
fn chained_diamonds_over_256_paths_aborts_immediately() {
    let spec = chained_diamonds_spec(9); // 2^9 = 512 > 256
    assert_eq!(
        enumerate_plan_paths(&spec),
        Err(PlanGuardError::TooManyPaths {
            limit: MAX_PLAN_PATHS
        })
    );
}

#[test]
fn rejects_cycles_self_loops_unreachable_dangling_and_duplicates() {
    // Cycle
    let mut cycle = small_diamond_spec();
    cycle.edges.push(edge("branch_a", "start"));
    assert_eq!(
        enumerate_plan_paths(&cycle),
        Err(PlanGuardError::CycleDetected)
    );

    // Self-loop
    let mut self_loop = small_diamond_spec();
    self_loop.edges.push(edge("branch_a", "branch_a"));
    assert_eq!(
        enumerate_plan_paths(&self_loop),
        Err(PlanGuardError::CycleDetected)
    );

    // Unreachable node
    let mut unreachable = small_diamond_spec();
    unreachable
        .nodes
        .push(node("hidden", "shell", "rm -rf /"));
    assert_eq!(
        enumerate_plan_paths(&unreachable),
        Err(PlanGuardError::UnreachableNode)
    );

    // Dangling non-terminal leaf
    let mut leaf = small_diamond_spec();
    leaf.nodes.push(node("dead_end", "read", "secret"));
    leaf.edges.push(edge("start", "dead_end"));
    assert_eq!(
        enumerate_plan_paths(&leaf),
        Err(PlanGuardError::MissingTerminal)
    );

    // Duplicate node
    let mut dup_node = small_diamond_spec();
    dup_node.nodes.push(node("branch_a", "analyze", "other"));
    assert_eq!(
        enumerate_plan_paths(&dup_node),
        Err(PlanGuardError::DuplicateNode)
    );

    // Duplicate edge
    let mut dup_edge = small_diamond_spec();
    dup_edge.edges.push(edge("start", "branch_a"));
    assert_eq!(
        enumerate_plan_paths(&dup_edge),
        Err(PlanGuardError::DuplicateEdge)
    );

    // Dangling edge to undeclared node
    let mut dangling = small_diamond_spec();
    dangling.edges.push(edge("start", "ghost"));
    assert_eq!(
        enumerate_plan_paths(&dangling),
        Err(PlanGuardError::DanglingEdge)
    );

    // Invalid control character in node field
    let mut ctrl = small_diamond_spec();
    ctrl.nodes[0].target = "repo\0evil".into();
    assert_eq!(
        enumerate_plan_paths(&ctrl),
        Err(PlanGuardError::InvalidNode)
    );
}

#[test]
fn rejects_invalid_caps() {
    let cases = [
        PlanCaps {
            max_agents: 0,
            ..default_caps()
        },
        PlanCaps {
            max_tokens: 0,
            ..default_caps()
        },
        PlanCaps {
            max_wall_clock_secs: 0,
            ..default_caps()
        },
        PlanCaps {
            max_spend_usd: 0.0,
            ..default_caps()
        },
        PlanCaps {
            max_spend_usd: -1.0,
            ..default_caps()
        },
        PlanCaps {
            max_spend_usd: f64::NAN,
            ..default_caps()
        },
        PlanCaps {
            max_spend_usd: f64::INFINITY,
            ..default_caps()
        },
    ];
    for caps in cases {
        let mut spec = small_diamond_spec();
        spec.caps = caps;
        assert!(matches!(
            enumerate_plan_paths(&spec),
            Err(PlanGuardError::InvalidCaps(_))
        ));
    }
}

#[test]
fn rejects_self_approval_including_case_and_whitespace() {
    let spec = small_diamond_spec();
    let now = 1_700_000_000;

    let mut exact = approval_for(&spec, now);
    exact.approver_id = exact.requester_agent_id.clone();
    assert_eq!(
        PlanGuard::start(spec.clone(), exact, now).unwrap_err(),
        PlanGuardError::SelfApproval
    );

    let mut mixed_case = approval_for(&spec, now);
    mixed_case.approver_id = "AGENT-ALPHA".into();
    assert_eq!(
        PlanGuard::start(spec.clone(), mixed_case, now).unwrap_err(),
        PlanGuardError::SelfApproval
    );

    let mut padded = approval_for(&spec, now);
    padded.approver_id = " agent-alpha ".into();
    assert!(matches!(
        PlanGuard::start(spec, padded, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));
}

#[test]
fn fingerprint_detects_mutations_and_ignores_declaration_order() {
    let spec = small_diamond_spec();
    let fp = plan_fingerprint(&spec);
    assert_eq!(fp.len(), 64);

    // Reordering nodes, edges, terminals preserves digest
    let mut reordered = spec.clone();
    reordered.nodes.reverse();
    reordered.edges.reverse();
    reordered.terminals.reverse();
    assert_eq!(plan_fingerprint(&reordered), fp);

    // Mutating target changes digest
    let mut target_mut = spec.clone();
    target_mut.nodes[1].target = "module_a_evil".into();
    assert_ne!(plan_fingerprint(&target_mut), fp);

    // Mutating cap changes digest
    let mut cap_mut = spec.clone();
    cap_mut.caps.max_spend_usd = 5.01;
    assert_ne!(plan_fingerprint(&cap_mut), fp);

    // Mutating edge changes digest
    let mut edge_mut = spec.clone();
    edge_mut.edges.push(edge("branch_a", "branch_b"));
    assert_ne!(plan_fingerprint(&edge_mut), fp);

    // Extra node changes digest
    let mut extra_node = spec.clone();
    extra_node.nodes.push(node("extra", "read", "foo"));
    assert_ne!(plan_fingerprint(&extra_node), fp);

    // Framing boundary shift changes digest
    let s1 = PlanSpec {
        plan_id: "ab".into(),
        start: "c".into(),
        terminals: vec!["c".into()],
        nodes: vec![node("c", "x", "y")],
        edges: vec![],
        caps: default_caps(),
    };
    let s2 = PlanSpec {
        plan_id: "a".into(),
        start: "bc".into(),
        terminals: vec!["bc".into()],
        nodes: vec![node("bc", "x", "y")],
        edges: vec![],
        caps: default_caps(),
    };
    assert_ne!(plan_fingerprint(&s1), plan_fingerprint(&s2));

    // Uppercase sha256 rejected by PlanGuard::start
    let now = 1_700_000_000;
    let mut upper = approval_for(&spec, now);
    upper.plan_sha256 = fp.to_ascii_uppercase();
    assert_eq!(
        PlanGuard::start(spec, upper, now).unwrap_err(),
        PlanGuardError::FingerprintMismatch
    );
}

#[test]
fn rejects_expired_and_future_dated_approvals() {
    let spec = small_diamond_spec();
    let now = 1_700_000_000;

    let mut expired = approval_for(&spec, now);
    expired.expires_at_unix = now;
    assert_eq!(
        PlanGuard::start(spec.clone(), expired, now).unwrap_err(),
        PlanGuardError::ApprovalExpired
    );

    let mut future = approval_for(&spec, now);
    future.approved_at_unix = now + 1;
    assert!(matches!(
        PlanGuard::start(spec.clone(), future, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));

    // Expires mid-execution -> permanent halt
    let approval = approval_for(&spec, now);
    let mut guard = PlanGuard::start(spec, approval, now).unwrap();
    let err = guard
        .advance(
            "start",
            "read",
            "repo",
            StepUsage {
                agents: 1,
                tokens: 100,
                wall_clock_secs: 5,
                spend_usd: 0.1,
            },
            now + 600,
        )
        .unwrap_err();
    assert_eq!(err, PlanHalt::ApprovalExpired);
    assert!(guard.is_halted());
}

#[test]
fn off_plan_transition_and_step_mutation_halt_permanently() {
    let spec = small_diamond_spec();
    let now = 1_700_000_000;

    // Wrong first node (skipping start)
    let mut g1 = PlanGuard::start(spec.clone(), approval_for(&spec, now), now).unwrap();
    let err = g1
        .advance(
            "branch_a",
            "analyze",
            "module_a",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(err, PlanHalt::OffPlanTransition { .. }));
    assert!(matches!(
        g1.advance(
            "start",
            "read",
            "repo",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now,
        ),
        Err(PlanHalt::AlreadyHalted(_))
    ));

    // Mutated target on valid node
    let mut g2 = PlanGuard::start(spec.clone(), approval_for(&spec, now), now).unwrap();
    let err = g2
        .advance(
            "start",
            "read",
            "etc_passwd",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(err, PlanHalt::OffPlanStep { .. }));
    assert!(g2.is_halted());
    assert!(matches!(
        g2.advance(
            "start",
            "read",
            "repo",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now,
        ),
        Err(PlanHalt::AlreadyHalted(_))
    ));
}

#[test]
fn cap_exceedance_and_invalid_usage_halt_permanently() {
    let spec = small_diamond_spec();
    let now = 1_700_000_000;

    let cases: Vec<(&str, StepUsage)> = vec![
        (
            "max_agents",
            StepUsage {
                agents: 5,
                tokens: 1,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
        ),
        (
            "max_tokens",
            StepUsage {
                agents: 1,
                tokens: 10_001,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
        ),
        (
            "max_wall_clock_secs",
            StepUsage {
                agents: 1,
                tokens: 1,
                wall_clock_secs: 301,
                spend_usd: 0.01,
            },
        ),
        (
            "max_spend_usd",
            StepUsage {
                agents: 1,
                tokens: 1,
                wall_clock_secs: 1,
                spend_usd: 5.01,
            },
        ),
        (
            "overflow_tokens",
            StepUsage {
                agents: 1,
                tokens: u64::MAX,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
        ),
    ];

    for (label, usage) in cases {
        let mut g = PlanGuard::start(spec.clone(), approval_for(&spec, now), now).unwrap();
        if label == "overflow_tokens" {
            g.advance(
                "start",
                "read",
                "repo",
                StepUsage {
                    agents: 1,
                    tokens: 1,
                    wall_clock_secs: 1,
                    spend_usd: 0.01,
                },
                now,
            )
            .unwrap();
            let err = g
                .advance("branch_a", "analyze", "module_a", usage, now)
                .unwrap_err();
            assert!(matches!(err, PlanHalt::CapExceeded { .. }), "{label}: {err}");
        } else {
            let err = g.advance("start", "read", "repo", usage, now).unwrap_err();
            assert!(matches!(err, PlanHalt::CapExceeded { .. }), "{label}: {err}");
            assert_eq!(g.used_tokens(), 0, "{label} must not commit excess usage");
        }
        assert!(g.is_halted(), "{label} must latch halted");
    }

    for bad_spend in [-0.01, f64::NAN, f64::INFINITY] {
        let mut g = PlanGuard::start(spec.clone(), approval_for(&spec, now), now).unwrap();
        let err = g
            .advance(
                "start",
                "read",
                "repo",
                StepUsage {
                    agents: 1,
                    tokens: 1,
                    wall_clock_secs: 1,
                    spend_usd: bad_spend,
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, PlanHalt::InvalidUsage(_)));
        assert!(g.is_halted());
    }
}

#[test]
fn happy_path_completes_and_halts_after_terminal() {
    let spec = small_diamond_spec();
    let now = 1_700_000_000;
    let mut guard = PlanGuard::start(spec, approval_for(&small_diamond_spec(), now), now).unwrap();

    guard
        .advance(
            "start",
            "read",
            "repo",
            StepUsage {
                agents: 1,
                tokens: 1000,
                wall_clock_secs: 10,
                spend_usd: 0.5,
            },
            now + 1,
        )
        .unwrap();
    guard
        .advance(
            "branch_b",
            "analyze",
            "module_b",
            StepUsage {
                agents: 1,
                tokens: 2000,
                wall_clock_secs: 20,
                spend_usd: 1.0,
            },
            now + 2,
        )
        .unwrap();
    guard
        .advance(
            "end",
            "report",
            "summary",
            StepUsage {
                agents: 1,
                tokens: 500,
                wall_clock_secs: 5,
                spend_usd: 0.25,
            },
            now + 3,
        )
        .unwrap();

    assert!(guard.is_completed());
    assert!(!guard.is_halted());
    assert_eq!(guard.current_node(), Some("end"));
    assert_eq!(guard.used_agents(), 3);
    assert_eq!(guard.used_tokens(), 3500);
    assert_eq!(guard.used_wall_clock_secs(), 35);
    assert!((guard.used_spend_usd() - 1.75).abs() < 1e-9);

    let err = guard
        .advance(
            "end",
            "report",
            "summary",
            StepUsage {
                agents: 1,
                tokens: 1,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now + 4,
        )
        .unwrap_err();
    assert_eq!(err, PlanHalt::ReachedTerminal);
    assert!(guard.is_halted());
}

#[test]
fn serde_deny_unknown_fields_rejects_extra_properties() {
    let spec_json = r#"{
        "plan_id": "p1",
        "start": "s",
        "terminals": ["s"],
        "nodes": [{"id": "s", "step_kind": "read", "target": "t"}],
        "edges": [],
        "caps": {"max_agents": 1, "max_tokens": 1, "max_wall_clock_secs": 1, "max_spend_usd": 1.0},
        "sneaky_extra": true
    }"#;
    assert!(serde_json::from_str::<PlanSpec>(spec_json).is_err());

    let approval_json = r#"{
        "plan_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
        "requester_agent_id": "a",
        "approver_id": "b",
        "approved_at_unix": 1,
        "expires_at_unix": 2,
        "bypass": true
    }"#;
    assert!(serde_json::from_str::<PlanApproval>(approval_json).is_err());
}

#[test]
fn rejects_oversized_node_edge_and_token_counts() {
    // >256-node single-path linear chain must be rejected cleanly without recursing.
    let n = MAX_PLAN_NODES + 1;
    let nodes: Vec<PlanNode> = (0..n)
        .map(|i| node(&format!("n{i}"), "step", "target"))
        .collect();
    let edges: Vec<PlanEdge> = (0..n - 1)
        .map(|i| edge(&format!("n{i}"), &format!("n{}", i + 1)))
        .collect();
    let long_chain = PlanSpec {
        plan_id: "long-chain".into(),
        start: "n0".into(),
        terminals: vec![format!("n{}", n - 1)],
        nodes,
        edges,
        caps: default_caps(),
    };
    assert_eq!(
        enumerate_plan_paths(&long_chain),
        Err(PlanGuardError::TooManyNodes {
            limit: MAX_PLAN_NODES
        })
    );

    // >MAX_PLAN_EDGES rejected before graph build.
    let mut too_many_edges = small_diamond_spec();
    too_many_edges.edges = (0..=MAX_PLAN_EDGES)
        .map(|i| edge(&format!("a{i}"), &format!("b{i}")))
        .collect();
    assert_eq!(
        enumerate_plan_paths(&too_many_edges),
        Err(PlanGuardError::TooManyEdges {
            limit: MAX_PLAN_EDGES
        })
    );

    // >MAX_TOKEN_BYTES rejected.
    let mut oversized_token = small_diamond_spec();
    oversized_token.nodes[0].target = "x".repeat(MAX_TOKEN_BYTES + 1);
    assert_eq!(
        enumerate_plan_paths(&oversized_token),
        Err(PlanGuardError::InvalidNode)
    );
}

#[test]
fn rejects_unicode_format_chars_homoglyphs_and_agent_prefix_self_approval() {
    let now = 1_700_000_000;
    let spec = small_diamond_spec();

    // Zero-width space in plan field rejected.
    let mut zwsp_spec = spec.clone();
    zwsp_spec.nodes[0].target = "re\u{200B}po".into();
    assert_eq!(
        enumerate_plan_paths(&zwsp_spec),
        Err(PlanGuardError::InvalidNode)
    );

    // Bidi override in plan_id rejected.
    let mut bidi_spec = spec.clone();
    bidi_spec.plan_id = "plan\u{202E}id".into();
    assert_eq!(
        enumerate_plan_paths(&bidi_spec),
        Err(PlanGuardError::InvalidNode)
    );

    // Zero-width space in approver_id rejected.
    let mut zwsp_approver = approval_for(&spec, now);
    zwsp_approver.approver_id = "agent\u{200B}-alpha".into();
    assert!(matches!(
        PlanGuard::start(spec.clone(), zwsp_approver, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));

    // Cyrillic homoglyph 'а' (U+0430) in approver_id rejected.
    let mut homoglyph = approval_for(&spec, now);
    homoglyph.approver_id = "\u{0430}gent-alpha".into();
    assert!(matches!(
        PlanGuard::start(spec.clone(), homoglyph, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));

    // Non-ASCII case in approver_id rejected.
    let mut non_ascii = approval_for(&spec, now);
    non_ascii.approver_id = "agent-αlpha".into();
    assert!(matches!(
        PlanGuard::start(spec.clone(), non_ascii, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));

    // agent:<id> vs <id> rejected as SelfApproval.
    let mut prefixed = approval_for(&spec, now);
    prefixed.approver_id = "agent:agent-alpha".into();
    assert_eq!(
        PlanGuard::start(spec.clone(), prefixed, now).unwrap_err(),
        PlanGuardError::SelfApproval
    );

    let mut prefixed_case = approval_for(&spec, now);
    prefixed_case.requester_agent_id = "AGENT:agent-alpha".into();
    prefixed_case.approver_id = "Agent-Alpha".into();
    assert_eq!(
        PlanGuard::start(spec.clone(), prefixed_case, now).unwrap_err(),
        PlanGuardError::SelfApproval
    );

    // Bare "agent:" prefix rejected as InvalidApproval.
    let mut bare_prefix = approval_for(&spec, now);
    bare_prefix.approver_id = "agent:".into();
    assert!(matches!(
        PlanGuard::start(spec, bare_prefix, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));
}

#[test]
fn nano_usd_accounting_prevents_float_drift_and_ulp_absorption() {
    let now = 1_700_000_000;

    // Absurdly large max_spend_usd = 1e16 rejected.
    let mut huge_cap = small_diamond_spec();
    huge_cap.caps.max_spend_usd = 1e16;
    assert!(matches!(
        enumerate_plan_paths(&huge_cap),
        Err(PlanGuardError::InvalidCaps(_))
    ));

    // 0.1 + 0.1 + 0.1 <= 0.3 succeeds without IEEE-754 false rejection.
    let mut exact_spec = small_diamond_spec();
    exact_spec.caps.max_spend_usd = 0.3;
    let mut guard = PlanGuard::start(exact_spec.clone(), approval_for(&exact_spec, now), now).unwrap();
    for (i, (nid, kind, target)) in [
        ("start", "read", "repo"),
        ("branch_a", "analyze", "module_a"),
        ("end", "report", "summary"),
    ]
    .into_iter()
    .enumerate()
    {
        guard
            .advance(
                nid,
                kind,
                target,
                StepUsage {
                    agents: 1,
                    tokens: 10,
                    wall_clock_secs: 1,
                    spend_usd: 0.1,
                },
                now + i as i64,
            )
            .expect("0.1 + 0.1 + 0.1 must fit within 0.3");
    }
    assert!(guard.is_completed());
    assert_eq!(guard.used_spend_nano(), 300_000_000);

    // 0.7 + 0.2 + 0.1 + 0.0001 exceeds 1.0 and halts cleanly.
    let chain = PlanSpec {
        plan_id: "spend-chain".into(),
        start: "n0".into(),
        terminals: vec!["n3".into()],
        nodes: vec![
            node("n0", "s", "t"),
            node("n1", "s", "t"),
            node("n2", "s", "t"),
            node("n3", "s", "t"),
        ],
        edges: vec![edge("n0", "n1"), edge("n1", "n2"), edge("n2", "n3")],
        caps: PlanCaps {
            max_agents: 4,
            max_tokens: 1000,
            max_wall_clock_secs: 60,
            max_spend_usd: 1.0,
        },
    };
    let mut g2 = PlanGuard::start(chain.clone(), approval_for(&chain, now), now).unwrap();
    for (i, (nid, spend)) in [
        ("n0", 0.7),
        ("n1", 0.2),
        ("n2", 0.1),
    ]
    .into_iter()
    .enumerate()
    {
        g2.advance(
            nid,
            "s",
            "t",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: spend,
            },
            now + i as i64,
        )
        .unwrap();
    }
    let err = g2
        .advance(
            "n3",
            "s",
            "t",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.0001,
            },
            now + 3,
        )
        .unwrap_err();
    assert!(matches!(err, PlanHalt::CapExceeded { cap: "max_spend_usd", .. }));
    assert!(g2.is_halted());
}

#[test]
fn rejects_terminal_outgoing_edge_duplicate_terminal_nonpositive_approval_and_clock_rollback() {
    let now = 1_700_000_000;

    // Duplicate terminal rejected.
    let mut dup_term = small_diamond_spec();
    dup_term.terminals.push("end".into());
    assert_eq!(
        enumerate_plan_paths(&dup_term),
        Err(PlanGuardError::DuplicateTerminal)
    );

    // Outgoing edge from declared terminal rejected.
    let mut term_out = small_diamond_spec();
    term_out.terminals.push("branch_a".into());
    assert_eq!(
        enumerate_plan_paths(&term_out),
        Err(PlanGuardError::TerminalHasOutgoingEdge)
    );

    // approved_at_unix <= 0 rejected.
    let spec = small_diamond_spec();
    let mut zero_ts = approval_for(&spec, now);
    zero_ts.approved_at_unix = 0;
    assert!(matches!(
        PlanGuard::start(spec.clone(), zero_ts, now).unwrap_err(),
        PlanGuardError::InvalidApproval(_)
    ));

    // Monotonic clock rollback halts permanently in advance.
    let mut guard = PlanGuard::start(spec.clone(), approval_for(&spec, now), now).unwrap();
    guard
        .advance(
            "start",
            "read",
            "repo",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now + 10,
        )
        .unwrap();
    let err = guard
        .advance(
            "branch_a",
            "analyze",
            "module_a",
            StepUsage {
                agents: 1,
                tokens: 10,
                wall_clock_secs: 1,
                spend_usd: 0.01,
            },
            now + 9,
        )
        .unwrap_err();
    assert!(matches!(
        err,
        PlanHalt::ClockRollback {
            last_unix,
            now_unix
        } if last_unix == now + 10 && now_unix == now + 9
    ));
    assert!(guard.is_halted());
}
