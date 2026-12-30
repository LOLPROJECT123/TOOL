use super::*;

fn h(ch: char) -> String {
    std::iter::repeat(ch).take(64).collect()
}

#[test]
fn acceptance_stale_read_blocked_until_reread() {
    let reg = ClaimRegistry::new();
    let hash1 = h('1');
    let hash2 = h('2');
    let hash3 = h('3');

    // Both Agent A and Agent B read src/app.rs at hash1.
    let ra = reg.record_read("agent-a", "src/app.rs", &hash1, 100).unwrap();
    let rb = reg.record_read("agent-b", "src/app.rs", &hash1, 101).unwrap();
    assert_eq!(ra.observed_version, 0);
    assert_eq!(rb.observed_version, 0);
    assert!(!ra.invalidated && !rb.invalidated);

    // Agent A claims, commits hash2, and releases.
    reg.acquire_claim("agent-a", "src/app.rs", 60, 102).unwrap();
    reg.check_write_freshness("agent-a", "src/app.rs", &hash1, 103)
        .unwrap();
    let receipt = reg
        .commit_write("agent-a", "src/app.rs", &hash1, &hash2, 104)
        .unwrap();
    assert_eq!(receipt.path, "src/app.rs");
    assert_eq!(receipt.version, 1);
    assert_eq!(receipt.invalidated_agents, vec!["agent-b".to_string()]);
    assert!(reg.release_claim("agent-a", "src/app.rs", 105).unwrap());

    // Agent B claims and tries to write without re-reading — blocked for BOTH hash1 and hash2.
    reg.acquire_claim("agent-b", "src/app.rs", 60, 106).unwrap();

    let err_h1 = reg
        .check_write_freshness("agent-b", "src/app.rs", &hash1, 107)
        .unwrap_err();
    assert_eq!(
        err_h1,
        ClaimError::StaleRead {
            path: "src/app.rs".into(),
            observed_version: 0,
            current_version: 1,
            observed_sha256: hash1.clone(),
            current_sha256: hash2.clone(),
        }
    );
    let err_h2 = reg
        .check_write_freshness("agent-b", "src/app.rs", &hash2, 107)
        .unwrap_err();
    assert!(matches!(err_h2, ClaimError::StaleRead { .. }));

    assert!(matches!(
        reg.commit_write("agent-b", "src/app.rs", &hash1, &hash3, 108),
        Err(ClaimError::StaleRead { .. })
    ));
    assert!(matches!(
        reg.commit_write("agent-b", "src/app.rs", &hash2, &hash3, 108),
        Err(ClaimError::StaleRead { .. })
    ));

    // Agent B re-reads at hash2 -> freshness check and commit hash3 succeed.
    let rb2 = reg.record_read("agent-b", "src/app.rs", &hash2, 109).unwrap();
    assert_eq!(rb2.observed_version, 1);
    assert!(!rb2.invalidated);

    reg.check_write_freshness("agent-b", "src/app.rs", &hash2, 110)
        .unwrap();
    let receipt2 = reg
        .commit_write("agent-b", "src/app.rs", &hash2, &hash3, 111)
        .unwrap();
    assert_eq!(receipt2.version, 2);
    assert_eq!(receipt2.invalidated_agents, vec!["agent-a".to_string()]);
}

#[test]
fn path_validation_rejects_unsafe_inputs_and_normalizes() {
    let bad = vec![
        "",
        "   ",
        " src/app.rs",
        "src/app.rs ",
        "/etc/passwd",
        "\\windows\\system32",
        "C:\\Users\\a\\file.rs",
        "c:relative.rs",
        "../secret.rs",
        "src/../../secret.rs",
        "src/app.rs/",
        "src/app.rs\\",
        "foo.txt:stream",
        "src/a:b/c.rs",
        "src/a\0b.rs",
        "src/a\nb.rs",
        ".",
        "././",
        "src/.",
        "src/..",
        "src/trailing.",
        "src/ leading/file.rs",
        "src/file.rs /other.rs",
        "CON",
        "src/NUL.rs",
        "LPT1.md",
        "com9.txt",
        "src/aux",
        "conin$",
    ];
    for p in bad {
        assert!(
            matches!(normalize_workspace_rel_path(p), Err(ClaimError::InvalidPath(_))),
            "expected InvalidPath for {p:?}"
        );
    }

    let too_long = "a".repeat(MAX_PATH_BYTES + 1);
    assert!(matches!(
        normalize_workspace_rel_path(&too_long),
        Err(ClaimError::InvalidPath(_))
    ));

    assert_eq!(
        normalize_workspace_rel_path("./src\\\\nested//./File.rs").unwrap(),
        ("src/nested/File.rs".to_string(), "src/nested/file.rs".to_string())
    );
}

#[test]
fn case_variant_and_separator_collision() {
    let reg = ClaimRegistry::new();
    let hash1 = h('a');
    let hash2 = h('b');

    reg.record_read("agent-a", "src/App.rs", &hash1, 10).unwrap();
    reg.acquire_claim("agent-a", "src/app.rs", 30, 11).unwrap();

    // Another agent attempting a Windows-separator / case variant gets HeldByOther.
    let err = reg
        .acquire_claim("agent-b", "SRC\\APP.RS", 30, 12)
        .unwrap_err();
    assert!(matches!(err, ClaimError::HeldByOther { holder, .. } if holder == "agent-a"));

    // Committing via variant still matches Agent A's read and invalidates Agent B if present.
    reg.record_read("agent-b", "src\\app.rs", &hash1, 13).unwrap();
    let receipt = reg
        .commit_write("agent-a", "SRC/app.rs", &hash1, &hash2, 14)
        .unwrap();
    assert_eq!(receipt.version, 1);
    assert_eq!(receipt.invalidated_agents, vec!["agent-b".to_string()]);
}

#[test]
fn claim_conflict_renewal_expiry_and_release() {
    let reg = ClaimRegistry::new();

    let c1 = reg.acquire_claim("agent-a", "a.rs", 10, 100).unwrap();
    assert_eq!(c1.expires_at, 110);

    // Renewal by same owner succeeds and extends expiry.
    let c2 = reg.acquire_claim("agent-a", "a.rs", 20, 105).unwrap();
    assert_eq!(c2.acquired_at, 105);
    assert_eq!(c2.expires_at, 125);

    // Conflict while active.
    assert!(matches!(
        reg.acquire_claim("agent-b", "a.rs", 10, 124),
        Err(ClaimError::HeldByOther { holder, expires_at: 125, .. }) if holder == "agent-a"
    ));

    // Non-owner cannot release active claim.
    assert!(matches!(
        reg.release_claim("agent-b", "a.rs", 124),
        Err(ClaimError::HeldByOther { .. })
    ));

    // Expired claim can be taken over at now == expires_at.
    let c3 = reg.acquire_claim("agent-b", "a.rs", 15, 125).unwrap();
    assert_eq!(c3.agent_id, "agent-b");

    // Release absent or already-expired claim returns Ok(false).
    assert!(!reg.release_claim("agent-b", "missing.rs", 126).unwrap());
    assert!(!reg.release_claim("agent-b", "a.rs", 140).unwrap());

    // release_all_for_agent removes only that agent's claims.
    reg.acquire_claim("agent-a", "x.rs", 60, 200).unwrap();
    reg.acquire_claim("agent-a", "y.rs", 60, 200).unwrap();
    reg.acquire_claim("agent-b", "z.rs", 60, 200).unwrap();
    assert_eq!(reg.release_all_for_agent("agent-a").unwrap(), 2);
    assert!(reg.release_claim("agent-b", "z.rs", 201).unwrap());
}

#[test]
fn must_read_before_write_and_no_active_claim() {
    let reg = ClaimRegistry::new();
    let hash1 = h('1');

    // No claim held.
    assert!(matches!(
        reg.check_write_freshness("agent-a", "lib.rs", &hash1, 10),
        Err(ClaimError::NoActiveClaim { .. })
    ));

    // Claim held by another agent.
    reg.acquire_claim("agent-b", "lib.rs", 30, 10).unwrap();
    assert!(matches!(
        reg.check_write_freshness("agent-a", "lib.rs", &hash1, 11),
        Err(ClaimError::HeldByOther { .. })
    ));
    reg.release_claim("agent-b", "lib.rs", 12).unwrap();

    // Claim held without reading first.
    reg.acquire_claim("agent-a", "lib.rs", 30, 13).unwrap();
    assert!(matches!(
        reg.check_write_freshness("agent-a", "lib.rs", &hash1, 14),
        Err(ClaimError::MustReadBeforeWrite { .. })
    ));
}

#[test]
fn stale_reads_for_agent_lists_and_clears() {
    let reg = ClaimRegistry::new();
    let h1 = h('1');
    let h2 = h('2');

    reg.record_read("agent-a", "z.rs", &h1, 1).unwrap();
    reg.record_read("agent-a", "a.rs", &h1, 1).unwrap();
    reg.record_read("agent-b", "z.rs", &h1, 1).unwrap();
    reg.record_read("agent-b", "a.rs", &h1, 1).unwrap();

    assert!(reg.stale_reads_for_agent("agent-b").unwrap().is_empty());

    reg.acquire_claim("agent-a", "z.rs", 30, 2).unwrap();
    reg.commit_write("agent-a", "z.rs", &h1, &h2, 3).unwrap();
    reg.acquire_claim("agent-a", "a.rs", 30, 4).unwrap();
    reg.commit_write("agent-a", "a.rs", &h1, &h2, 5).unwrap();

    let stale = reg.stale_reads_for_agent("agent-b").unwrap();
    assert_eq!(stale.len(), 2);
    assert_eq!(stale[0].path, "a.rs");
    assert_eq!(stale[1].path, "z.rs");
    assert!(stale.iter().all(|e| e.invalidated));

    reg.record_read("agent-b", "a.rs", &h2, 6).unwrap();
    let stale_after = reg.stale_reads_for_agent("agent-b").unwrap();
    assert_eq!(stale_after.len(), 1);
    assert_eq!(stale_after[0].path, "z.rs");
}

#[test]
fn disk_hash_drift_detected_even_without_registry_commit() {
    let reg = ClaimRegistry::new();
    let h1 = h('1');
    let h_drift = h('d');
    let h_new = h('9');

    reg.record_read("agent-a", "main.rs", &h1, 10).unwrap();
    reg.acquire_claim("agent-a", "main.rs", 30, 11).unwrap();

    let err = reg
        .commit_write("agent-a", "main.rs", &h_drift, &h_new, 12)
        .unwrap_err();
    assert_eq!(
        err,
        ClaimError::StaleRead {
            path: "main.rs".into(),
            observed_version: 0,
            current_version: 0,
            observed_sha256: h1,
            current_sha256: h_drift,
        }
    );
}

#[test]
fn invalid_sha256_agent_id_and_ttl_rejected() {
    let upper = "A".repeat(64);
    assert_eq!(validate_sha256(&upper), Err(ClaimError::InvalidSha256));
    assert_eq!(validate_sha256("abcd"), Err(ClaimError::InvalidSha256));
    let non_hex = format!("{}g", "a".repeat(63));
    assert_eq!(validate_sha256(&non_hex), Err(ClaimError::InvalidSha256));

    assert_eq!(validate_agent_id(""), Err(ClaimError::InvalidAgentId));
    assert_eq!(validate_agent_id(" a"), Err(ClaimError::InvalidAgentId));
    assert_eq!(validate_agent_id("a "), Err(ClaimError::InvalidAgentId));
    assert_eq!(validate_agent_id("a\nb"), Err(ClaimError::InvalidAgentId));
    let long_id = "x".repeat(MAX_AGENT_ID_CHARS + 1);
    assert_eq!(validate_agent_id(&long_id), Err(ClaimError::InvalidAgentId));

    assert_eq!(validate_ttl(0), Err(ClaimError::InvalidTtl(0)));
    assert_eq!(
        validate_ttl(MAX_TTL_SECS + 1),
        Err(ClaimError::InvalidTtl(MAX_TTL_SECS + 1))
    );
    assert_eq!(validate_ttl(MIN_TTL_SECS), Ok(MIN_TTL_SECS));
    assert_eq!(validate_ttl(MAX_TTL_SECS), Ok(MAX_TTL_SECS));
}

#[test]
fn capacity_bounds_enforced() {
    let h1 = h('1');

    // MAX_CLAIMS
    let reg_claims = ClaimRegistry::with_limits(2, 10, 10, 10);
    reg_claims.acquire_claim("a", "f1.rs", 10, 100).unwrap();
    reg_claims.acquire_claim("a", "f2.rs", 10, 100).unwrap();
    assert_eq!(
        reg_claims.acquire_claim("a", "f3.rs", 10, 100),
        Err(ClaimError::CapacityExceeded("claims"))
    );
    // Once expired, capacity is reclaimed automatically.
    reg_claims.acquire_claim("a", "f3.rs", 10, 110).unwrap();

    // MAX_TRACKED_FILES
    let reg_files = ClaimRegistry::with_limits(10, 10, 2, 10);
    reg_files.record_read("a", "f1.rs", &h1, 1).unwrap();
    reg_files.record_read("a", "f2.rs", &h1, 1).unwrap();
    assert_eq!(
        reg_files.record_read("a", "f3.rs", &h1, 1),
        Err(ClaimError::CapacityExceeded("tracked_files"))
    );
    // Releasing agent "a" drops its reads and GCs unreferenced version==0 files.
    assert_eq!(reg_files.release_all_for_agent("a").unwrap(), 0);
    reg_files.record_read("b", "f3.rs", &h1, 2).unwrap();
    reg_files.record_read("b", "f4.rs", &h1, 2).unwrap();

    // MAX_READ_ENTRIES_PER_AGENT
    let reg_reads = ClaimRegistry::with_limits(10, 2, 10, 10);
    reg_reads.record_read("a", "f1.rs", &h1, 1).unwrap();
    reg_reads.record_read("a", "f2.rs", &h1, 1).unwrap();
    // Updating an existing entry stays within capacity.
    reg_reads.record_read("a", "f1.rs", &h1, 2).unwrap();
    assert_eq!(
        reg_reads.record_read("a", "f3.rs", &h1, 3),
        Err(ClaimError::CapacityExceeded("read_entries_per_agent"))
    );

    // MAX_TRACKED_AGENTS
    let reg_agents = ClaimRegistry::with_limits(10, 10, 10, 2);
    reg_agents.record_read("agent-1", "f1.rs", &h1, 1).unwrap();
    reg_agents.record_read("agent-2", "f1.rs", &h1, 1).unwrap();
    assert_eq!(
        reg_agents.record_read("agent-3", "f1.rs", &h1, 1),
        Err(ClaimError::CapacityExceeded("tracked_agents"))
    );
    // Releasing agent-1 frees a tracked-agent slot.
    assert_eq!(reg_agents.release_all_for_agent("agent-1").unwrap(), 0);
    reg_agents.record_read("agent-3", "f1.rs", &h1, 2).unwrap();
}

#[test]
fn external_disk_edit_recovery_and_other_agent_invalidation() {
    let reg = ClaimRegistry::new();
    let h1 = h('1');
    let h2 = h('2');
    let h3 = h('3');
    let h4 = h('4');

    reg.record_read("agent-a", "src/lib.rs", &h1, 1).unwrap();
    reg.acquire_claim("agent-a", "src/lib.rs", 60, 2).unwrap();
    let r1 = reg
        .commit_write("agent-a", "src/lib.rs", &h1, &h2, 3)
        .unwrap();
    assert_eq!(r1.version, 1);

    // Agent B reads at committed h2.
    reg.record_read("agent-b", "src/lib.rs", &h2, 4).unwrap();

    // External disk edit changes file from h2 to h3. Freshness check reports h3.
    let err = reg
        .check_write_freshness("agent-a", "src/lib.rs", &h3, 5)
        .unwrap_err();
    assert_eq!(
        err,
        ClaimError::StaleRead {
            path: "src/lib.rs".into(),
            observed_version: 1,
            current_version: 1,
            observed_sha256: h2.clone(),
            current_sha256: h3.clone(),
        }
    );

    // Agent A re-reads h3 -> advances version to 2 and invalidates Agent B.
    let ra = reg.record_read("agent-a", "src/lib.rs", &h3, 6).unwrap();
    assert_eq!(ra.observed_version, 2);
    assert!(!ra.invalidated);

    let stale_b = reg.stale_reads_for_agent("agent-b").unwrap();
    assert_eq!(stale_b.len(), 1);
    assert_eq!(stale_b[0].path, "src/lib.rs");
    assert!(stale_b[0].invalidated);

    // Agent A commits h3 -> h4 cleanly.
    let r2 = reg
        .commit_write("agent-a", "src/lib.rs", &h3, &h4, 7)
        .unwrap();
    assert_eq!(r2.version, 3);
}

#[test]
fn stale_reads_for_agent_detects_sha_mismatch() {
    let reg = ClaimRegistry::new();
    let h1 = h('1');
    let h2 = h('2');

    reg.record_read("agent-a", "cfg.rs", &h1, 1).unwrap();
    reg.record_read("agent-b", "cfg.rs", &h1, 1).unwrap();
    assert!(reg.stale_reads_for_agent("agent-b").unwrap().is_empty());

    // Simulate a state where current_sha256 differs from agent-b's entry without
    // relying on the invalidated flag.
    {
        let mut inner = reg.inner.lock().unwrap();
        let file = inner.files.get_mut("cfg.rs").unwrap();
        file.current_sha256 = Some(h2);
    }

    let stale = reg.stale_reads_for_agent("agent-b").unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].path, "cfg.rs");
    assert!(!stale[0].invalidated);
}

#[test]
fn now_secs_is_positive() {
    assert!(now_secs() > 0);
}
