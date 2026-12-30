use super::passport::*;

fn req(
    id: &str,
    issuer: &str,
    subject: &str,
    scopes: &[&str],
    max_tokens: u64,
    max_budget_nano_usd: u128,
    expires_at: i64,
    remaining_depth: u8,
) -> PassportRequest {
    PassportRequest {
        id: id.to_string(),
        issuer_id: issuer.to_string(),
        subject_id: subject.to_string(),
        scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
        max_tokens,
        max_budget_nano_usd,
        expires_at,
        remaining_depth,
    }
}

#[test]
fn issue_root_and_get_computes_deterministic_digest() {
    let mut reg_a = PassportRegistry::new();
    let mut reg_b = PassportRegistry::new();

    let p_a = reg_a
        .issue_root(
            req("root-1", "owner", "agent-a", &["write", "read"], 1000, 5_000, 200, 3),
            100,
        )
        .unwrap();
    let p_b = reg_b
        .issue_root(
            req("root-1", "owner", "agent-a", &["read", "write"], 1000, 5_000, 200, 3),
            100,
        )
        .unwrap();

    assert_eq!(p_a.digest.len(), 64);
    assert_eq!(p_a.digest, p_b.digest);
    assert_eq!(reg_a.get("root-1"), Some(&p_a));
    assert!(reg_a.get("missing").is_none());
}

#[test]
fn self_approval_rejected_ascii_unicode_and_hidden_chars() {
    let mut reg = PassportRegistry::new();

    // ASCII case-insensitive self-approval
    assert_eq!(
        reg.issue_root(
            req("p1", "Agent-A", "agent-a", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );

    // Unicode case-folding self-approval (Greek alpha/Alpha)
    assert_eq!(
        reg.issue_root(
            req("p2", "Agent-\u{03B1}", "Agent-\u{0391}", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );

    // Hidden zero-width character rejected by validate_ident
    assert_eq!(
        reg.issue_root(
            req("p3", "agent\u{200B}a", "agent-b", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::InvalidField("issuer_id"))
    );
    assert_eq!(
        reg.issue_root(
            req("p4", "agent-a", "agent\u{200B}b", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::InvalidField("subject_id"))
    );
}

#[test]
fn invalid_identifiers_and_scopes_rejected() {
    let mut reg = PassportRegistry::new();

    // Empty / padded / control / too-long
    assert_eq!(
        validate_ident("", "id"),
        Err(PassportError::InvalidField("id"))
    );
    assert_eq!(
        validate_ident(" lead", "id"),
        Err(PassportError::InvalidField("id"))
    );
    assert_eq!(
        validate_ident("trail ", "id"),
        Err(PassportError::InvalidField("id"))
    );
    assert_eq!(
        validate_ident("a\nb", "id"),
        Err(PassportError::InvalidField("id"))
    );
    let too_long = "x".repeat(MAX_IDENT_CHARS + 1);
    assert_eq!(
        validate_ident(&too_long, "id"),
        Err(PassportError::InvalidField("id"))
    );

    // Empty scopes
    assert_eq!(
        reg.issue_root(req("p1", "owner", "a1", &[], 100, 1000, 200, 2), 100),
        Err(PassportError::InvalidField("scopes"))
    );

    // Too many scopes
    let many: Vec<String> = (0..=MAX_SCOPES).map(|i| format!("s{i}")).collect();
    let mut bad = req("p2", "owner", "a1", &["read"], 100, 1000, 200, 2);
    bad.scopes = many;
    assert_eq!(
        reg.issue_root(bad, 100),
        Err(PassportError::InvalidField("scopes"))
    );

    // Depth exceeding MAX_DEPTH
    assert_eq!(
        reg.issue_root(
            req("p3", "owner", "a1", &["read"], 100, 1000, 200, MAX_DEPTH + 1),
            100,
        ),
        Err(PassportError::DepthExhausted)
    );

    // Expired root
    assert_eq!(
        reg.issue_root(req("p4", "owner", "a1", &["read"], 100, 1000, 100, 1), 100),
        Err(PassportError::Expired("p4".to_string()))
    );
}

#[test]
fn attenuation_rejects_all_widening_vectors() {
    let mut reg = PassportRegistry::new();
    let root = reg
        .issue_root(
            req("root", "owner", "parent", &["read", "write"], 1000, 50_000, 500, 2),
            100,
        )
        .unwrap();

    // Scope widening
    assert_eq!(
        reg.attenuate(
            "root",
            req("c1", "parent", "child", &["read", "admin"], 500, 10_000, 400, 1),
            100,
        ),
        Err(PassportError::ScopeWidening("admin".to_string()))
    );

    // Token budget widening
    assert_eq!(
        reg.attenuate(
            "root",
            req("c2", "parent", "child", &["read"], 1001, 10_000, 400, 1),
            100,
        ),
        Err(PassportError::BudgetWidening("tokens"))
    );

    // Dollar budget widening
    assert_eq!(
        reg.attenuate(
            "root",
            req("c3", "parent", "child", &["read"], 500, 50_001, 400, 1),
            100,
        ),
        Err(PassportError::BudgetWidening("budget_nano_usd"))
    );

    // Expiry widening (after parent, and <= now)
    assert_eq!(
        reg.attenuate(
            "root",
            req("c4", "parent", "child", &["read"], 500, 10_000, 501, 1),
            100,
        ),
        Err(PassportError::ExpiryWidening)
    );
    assert_eq!(
        reg.attenuate(
            "root",
            req("c5", "parent", "child", &["read"], 500, 10_000, 100, 1),
            100,
        ),
        Err(PassportError::ExpiryWidening)
    );

    // Depth widening (equal to parent depth)
    assert_eq!(
        reg.attenuate(
            "root",
            req("c6", "parent", "child", &["read"], 500, 10_000, 400, 2),
            100,
        ),
        Err(PassportError::DepthExhausted)
    );

    // Self-approval on attenuation (Unicode)
    assert_eq!(
        reg.attenuate(
            "root",
            req("c7", "Agent-\u{03B1}", "Agent-\u{0391}", &["read"], 500, 10_000, 400, 1),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );

    // Valid attenuation succeeds and binds parent_id into digest
    let child = reg
        .attenuate(
            "root",
            req("child-ok", "parent", "child", &["read"], 500, 10_000, 400, 0),
            100,
        )
        .unwrap();
    assert_eq!(child.parent_id.as_deref(), Some("root"));
    assert_ne!(child.digest, root.digest);

    // Attenuating a depth-0 child is rejected
    assert_eq!(
        reg.attenuate(
            "child-ok",
            req("grandchild", "child", "leaf", &["read"], 100, 1_000, 300, 0),
            100,
        ),
        Err(PassportError::DepthExhausted)
    );
}

#[test]
fn expired_and_revoked_parent_cannot_attenuate() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "parent", &["read"], 1000, 50_000, 200, 2),
        100,
    )
    .unwrap();

    // Expired parent
    assert_eq!(
        reg.attenuate(
            "root",
            req("c1", "parent", "child", &["read"], 500, 10_000, 250, 1),
            200,
        ),
        Err(PassportError::Expired("root".to_string()))
    );

    // Revoked parent
    reg.revoke_cascade("root").unwrap();
    assert_eq!(
        reg.attenuate(
            "root",
            req("c2", "parent", "child", &["read"], 500, 10_000, 190, 1),
            150,
        ),
        Err(PassportError::Revoked("root".to_string()))
    );
}

#[test]
fn cascade_revoke_invalidates_child_and_grandchild() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "a", &["read"], 1000, 50_000, 500, 3),
        100,
    )
    .unwrap();
    reg.attenuate(
        "root",
        req("child", "a", "b", &["read"], 500, 20_000, 400, 2),
        100,
    )
    .unwrap();
    reg.attenuate(
        "child",
        req("grandchild", "b", "c", &["read"], 200, 10_000, 300, 1),
        100,
    )
    .unwrap();

    let revoked = reg.revoke_cascade("root").unwrap();
    assert_eq!(revoked, vec!["child", "grandchild", "root"]);
    assert!(reg.get("root").unwrap().revoked);
    assert!(reg.get("child").unwrap().revoked);
    assert!(reg.get("grandchild").unwrap().revoked);

    assert_eq!(
        reg.redeem_once("grandchild", "n1", 10, 100, 150),
        Err(PassportError::Revoked("grandchild".to_string()))
    );
}

#[test]
fn nonce_replay_rejected() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "a", &["read"], 1000, 50_000, 500, 2),
        100,
    )
    .unwrap();

    reg.redeem_once("root", "nonce-1", 100, 500, 150).unwrap();
    assert_eq!(
        reg.redeem_once("root", "nonce-1", 100, 500, 150),
        Err(PassportError::ReplayRejected("nonce-1".to_string()))
    );
    assert_eq!(reg.get("root").unwrap().spent_tokens, 100);
    assert_eq!(reg.get("root").unwrap().spent_nano_usd, 500);
}

#[test]
fn hierarchical_budget_prevents_sibling_overspend_atomically() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "parent", &["read"], 100, 1_000, 500, 2),
        100,
    )
    .unwrap();
    reg.attenuate(
        "root",
        req("c1", "parent", "child-1", &["read"], 80, 800, 400, 1),
        100,
    )
    .unwrap();
    reg.attenuate(
        "root",
        req("c2", "parent", "child-2", &["read"], 80, 800, 400, 1),
        100,
    )
    .unwrap();

    // child-1 spends 60 tokens / 600 nano-USD
    reg.redeem_once("c1", "n-c1", 60, 600, 120).unwrap();
    assert_eq!(reg.get("root").unwrap().spent_tokens, 60);
    assert_eq!(reg.get("root").unwrap().spent_nano_usd, 600);

    // child-2 tries to spend 50 tokens (fits c2's cap of 80, exceeds root's remaining 40)
    assert_eq!(
        reg.redeem_once("c2", "n-c2", 50, 100, 130),
        Err(PassportError::BudgetExceeded("tokens"))
    );
    // Verify atomicity: zero budget consumed on root or c2, and n-c2 is not burned.
    assert_eq!(reg.get("root").unwrap().spent_tokens, 60);
    assert_eq!(reg.get("root").unwrap().spent_nano_usd, 600);
    assert_eq!(reg.get("c2").unwrap().spent_tokens, 0);
    assert_eq!(reg.get("c2").unwrap().spent_nano_usd, 0);

    // Same nonce n-c2 can now succeed with an amount that fits the parent.
    reg.redeem_once("c2", "n-c2", 40, 400, 130).unwrap();
    assert_eq!(reg.get("root").unwrap().spent_tokens, 100);
    assert_eq!(reg.get("root").unwrap().spent_nano_usd, 1_000);
}

#[test]
fn capacity_limits_enforced_via_with_limits() {
    let mut reg = PassportRegistry::with_limits(2, 1);

    reg.issue_root(
        req("p1", "owner", "a1", &["read"], 100, 1_000, 500, 2),
        100,
    )
    .unwrap();
    reg.issue_root(
        req("p2", "owner", "a2", &["read"], 100, 1_000, 500, 2),
        100,
    )
    .unwrap();
    assert_eq!(
        reg.issue_root(
            req("p3", "owner", "a3", &["read"], 100, 1_000, 500, 2),
            100,
        ),
        Err(PassportError::CapacityExceeded("passports"))
    );

    reg.redeem_once("p1", "n1", 10, 100, 110).unwrap();
    assert_eq!(
        reg.redeem_once("p1", "n2", 10, 100, 110),
        Err(PassportError::CapacityExceeded("spent_nonces"))
    );
}
