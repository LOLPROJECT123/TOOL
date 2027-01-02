use super::passport::*;

fn rid(tag: &str, seq: u64) -> String {
    format!("{tag}-{seq}-{}", uuid::Uuid::new_v4().simple())
}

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

    // "agent:" prefix stripping and empty canonical identity rejection
    assert_eq!(
        reg.issue_root(
            req("p5", "agent:alpha", "alpha", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );
    assert_eq!(
        reg.issue_root(
            req("p6", "agent:agent:alpha", "ALPHA", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );
    assert_eq!(
        reg.issue_root(
            req("p7", "agent:", "alpha", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::InvalidField("issuer_id"))
    );

    // Fullwidth ASCII homoglyph folding
    assert_eq!(
        reg.issue_root(
            req("p8", "\u{FF41}\u{FF47}\u{FF45}\u{FF4E}\u{FF54}-a", "agent-a", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );

    // Full Unicode case-folding ("ß" -> "SS" -> "ss")
    assert_eq!(
        reg.issue_root(
            req("p9", "\u{00DF}", "SS", &["read"], 100, 1000, 200, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );
}

#[test]
fn unauthorized_attenuation_and_transitive_rings_rejected() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "A", &["read", "write"], 1000, 50_000, 500, 3),
        100,
    )
    .unwrap();

    // Unauthorized issuer (does not match parent.subject_id "A")
    assert_eq!(
        reg.attenuate(
            "root",
            req("bad-issuer", "mallory", "B", &["read"], 500, 10_000, 400, 2),
            100,
        ),
        Err(PassportError::UnauthorizedIssuer)
    );

    // Direct owner round-trip: owner -> A -> owner
    assert_eq!(
        reg.attenuate(
            "root",
            req("ring-owner", "A", "owner", &["read"], 500, 10_000, 400, 2),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );

    // Valid hop: owner -> A -> B
    reg.attenuate(
        "root",
        req("hop-b", "A", "B", &["read"], 500, 10_000, 400, 2),
        100,
    )
    .unwrap();

    // Transitive ring: owner -> A -> B -> A (and with agent: prefix)
    assert_eq!(
        reg.attenuate(
            "hop-b",
            req("ring-a", "B", "A", &["read"], 200, 5_000, 300, 1),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
    );
    assert_eq!(
        reg.attenuate(
            "hop-b",
            req("ring-a-prefix", "B", "agent:a", &["read"], 200, 5_000, 300, 1),
            100,
        ),
        Err(PassportError::SelfApprovalRejected)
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
    assert_eq!(
        validate_ident("a b", "id"),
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

    let r_id = rid("revoked", 1);
    assert_eq!(
        reg.redeem_once("grandchild", &r_id, 10, 100, 150),
        Err(PassportError::Revoked("grandchild".to_string()))
    );
}

#[test]
fn redemption_id_replay_rejected() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "a", &["read"], 1000, 50_000, 500, 2),
        100,
    )
    .unwrap();

    let replay_id = rid("replay", 1);
    reg.redeem_once("root", &replay_id, 100, 500, 150).unwrap();
    assert_eq!(
        reg.redeem_once("root", &replay_id, 100, 500, 150),
        Err(PassportError::ReplayRejected(replay_id))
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
    let r1 = rid("c1", 1);
    reg.redeem_once("c1", &r1, 60, 600, 120).unwrap();
    assert_eq!(reg.get("root").unwrap().spent_tokens, 60);
    assert_eq!(reg.get("root").unwrap().spent_nano_usd, 600);

    // child-2 tries to spend 50 tokens (fits c2's cap of 80, exceeds root's remaining 40)
    let r2 = rid("c2", 2);
    assert_eq!(
        reg.redeem_once("c2", &r2, 50, 100, 130),
        Err(PassportError::BudgetExceeded("tokens"))
    );
    // Verify atomicity: zero budget consumed on root or c2, and r2 is not burned.
    assert_eq!(reg.get("root").unwrap().spent_tokens, 60);
    assert_eq!(reg.get("root").unwrap().spent_nano_usd, 600);
    assert_eq!(reg.get("c2").unwrap().spent_tokens, 0);
    assert_eq!(reg.get("c2").unwrap().spent_nano_usd, 0);

    // Same redemption_id r2 can now succeed with an amount that fits the parent.
    reg.redeem_once("c2", &r2, 40, 400, 130).unwrap();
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

    let r1 = rid("cap", 1);
    let r2 = rid("cap", 2);
    reg.redeem_once("p1", &r1, 10, 100, 110).unwrap();
    assert_eq!(
        reg.redeem_once("p1", &r2, 10, 100, 110),
        Err(PassportError::CapacityExceeded("spent_redemptions"))
    );

    // After expiration (t = 500), lazy prune_expired recovers capacity.
    assert!(reg.prune_expired(500) >= 3);
    reg.issue_root(
        req("p4", "owner", "a4", &["read"], 100, 1_000, 900, 2),
        500,
    )
    .unwrap();
    let r3 = rid("cap", 3);
    reg.redeem_once("p4", &r3, 10, 100, 510).unwrap();
}

#[test]
fn redemption_ids_are_scoped_per_root_tree() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("r1", "owner", "a1", &["read"], 100, 1_000, 500, 2),
        100,
    )
    .unwrap();
    reg.attenuate(
        "r1",
        req("r1-c1", "a1", "b1", &["read"], 50, 500, 400, 1),
        100,
    )
    .unwrap();
    reg.issue_root(
        req("r2", "owner", "a2", &["read"], 100, 1_000, 500, 2),
        100,
    )
    .unwrap();

    // Spend shared_id under r1
    let shared_id = rid("shared", 1);
    reg.redeem_once("r1", &shared_id, 10, 100, 110).unwrap();
    // Replay under r1's child is rejected
    assert_eq!(
        reg.redeem_once("r1-c1", &shared_id, 10, 100, 110),
        Err(PassportError::ReplayRejected(shared_id.clone()))
    );
    // Same redemption_id under unrelated root r2 succeeds
    reg.redeem_once("r2", &shared_id, 10, 100, 110).unwrap();
}

#[test]
fn attenuation_checks_remaining_unspent_chain_budget() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "p", &["read"], 100, 1_000, 500, 3),
        100,
    )
    .unwrap();
    reg.attenuate(
        "root",
        req("child", "p", "c", &["read"], 90, 900, 450, 2),
        100,
    )
    .unwrap();

    // Root spends 60 tokens / 600 nano-USD directly; remaining on root is 40 / 400
    let r1 = rid("rem", 1);
    reg.redeem_once("root", &r1, 60, 600, 110).unwrap();

    // Child still has max_tokens=90, but root only has 40 left -> reject grandchild asking for 41
    assert_eq!(
        reg.attenuate(
            "child",
            req("gc-tok", "c", "g", &["read"], 41, 100, 400, 1),
            120,
        ),
        Err(PassportError::BudgetWidening("tokens"))
    );
    assert_eq!(
        reg.attenuate(
            "child",
            req("gc-usd", "c", "g", &["read"], 40, 401, 400, 1),
            120,
        ),
        Err(PassportError::BudgetWidening("budget_nano_usd"))
    );
    // Exactly remaining budget succeeds
    reg.attenuate(
        "child",
        req("gc-ok", "c", "g", &["read"], 40, 400, 400, 1),
        120,
    )
    .unwrap();
}

#[test]
fn redeem_overflow_clock_rollback_and_verify_scope() {
    let mut reg = PassportRegistry::new();
    reg.issue_root(
        req("root", "owner", "a", &["read"], 100, 1_000, 500, 2),
        100,
    )
    .unwrap();

    // Overflow checks
    let r_init = rid("ovf-init", 1);
    let r_tok = rid("ovf-tok", 2);
    let r_usd = rid("ovf-usd", 3);
    reg.redeem_once("root", &r_init, 1, 1, 100).unwrap();
    assert_eq!(
        reg.redeem_once("root", &r_tok, u64::MAX, 0, 100),
        Err(PassportError::BudgetExceeded("tokens"))
    );
    assert_eq!(
        reg.redeem_once("root", &r_usd, 0, u128::MAX, 100),
        Err(PassportError::BudgetExceeded("budget_nano_usd"))
    );

    // Clock rollback
    let r_back = rid("back", 4);
    assert_eq!(
        reg.redeem_once("root", &r_back, 1, 1, 99),
        Err(PassportError::InvalidField("clock"))
    );

    // verify_scope
    assert_eq!(reg.verify_scope("root", "read", 150), Ok(()));
    assert_eq!(
        reg.verify_scope("root", "admin", 150),
        Err(PassportError::ScopeWidening("admin".to_string()))
    );
}


// ---------------------------------------------------------------------------
// Live HTTP route tests (#27)
// ---------------------------------------------------------------------------

mod http_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use serde_json::{json, Value};
    use std::sync::{Arc, RwLock};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tower::ServiceExt;

    const OWNER_TOKEN: &str = "owner-test-token-0123456789abcdef0123456789";

    fn now_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn test_app(dir: &std::path::Path) -> (axum::Router, crate::db::Database) {
        let mut cfg = crate::config::GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = OWNER_TOKEN.into();
        let db = crate::db::Database::open(&cfg.db_path).unwrap();
        let state = crate::api::AppState {
            db: db.clone(),
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            config: cfg,
            vault: crate::SecretVault::default(),
            warm_pool: crate::WarmPool::new(1),
            discovery: Arc::new(RwLock::new(None)),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: crate::fleet::FleetState::default(),
            agents: crate::agents::AgentState::default(),
            messaging: crate::messaging::MessagingState::default(),
            blackboard: crate::blackboard::BlackboardState::default(),
            offline: crate::offline::OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            inbox: crate::inbox::InboxState::open(&dir.join("test.db"), OWNER_TOKEN).unwrap(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        };
        (crate::api::build_router(state), db)
    }

    async fn send_req(
        app: &axum::Router,
        method: &str,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    #[tokio::test]
    async fn passport_routes_full_lifecycle_and_security_gates() {
        let dir = tempfile::tempdir().unwrap();
        let (app, db) = test_app(dir.path());
        let future = now_secs() + 3600;

        // 1. Unauthenticated request -> 401
        let (st, _) = send_req(&app, "GET", "/api/passports", None, None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // 2. Non-owner agent token -> 403
        let (_agent, agent_tok) = crate::principal::issue_agent(
            &db,
            &crate::principal::IssueAgent {
                agent_id: "worker-1".into(),
                session_id: "sess-1".into(),
                caps: vec![crate::principal::Cap::ToolsCall],
                max_sandbox_mode: None,
                ttl_minutes: Some(60),
                max_calls: None,
                max_depth: None,
            },
        )
        .unwrap();
        let (st, _) = send_req(&app, "GET", "/api/passports", Some(&agent_tok), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = send_req(
            &app,
            "POST",
            "/api/passports/issue",
            Some(&agent_tok),
            Some(json!({
                "id": "ag-root",
                "subject_id": "agent-x",
                "scopes": ["read"],
                "max_tokens": 100,
                "max_budget_nano_usd": "1000",
                "expires_at": future,
                "remaining_depth": 2
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // 3. Unknown JSON field rejected -> 422 (includes attempted caller issuer_id!)
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/issue",
            Some(OWNER_TOKEN),
            Some(json!({
                "id": "root-unknown",
                "issuer_id": "spoofed-issuer",
                "subject_id": "agent-a",
                "scopes": ["read"],
                "max_tokens": 100,
                "max_budget_nano_usd": "1000",
                "expires_at": future,
                "remaining_depth": 2
            })),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

        // 4. Malformed nano-USD decimal string -> 400
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/issue",
            Some(OWNER_TOKEN),
            Some(json!({
                "id": "root-bad-budget",
                "subject_id": "agent-a",
                "scopes": ["read"],
                "max_tokens": 100,
                "max_budget_nano_usd": "12.5",
                "expires_at": future,
                "remaining_depth": 2
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");

        // 5. Issue root passport (issuer_id derived server-side as "owner")
        let (st, root) = send_req(
            &app,
            "POST",
            "/api/passports/issue",
            Some(OWNER_TOKEN),
            Some(json!({
                "id": "root-http",
                "subject_id": "agent-a",
                "scopes": ["read", "write"],
                "max_tokens": 1000,
                "max_budget_nano_usd": "50000",
                "expires_at": future,
                "remaining_depth": 2
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{root}");
        assert_eq!(root["issuer_id"], "owner");
        assert_eq!(root["max_budget_nano_usd"], "50000");

        // 6. Self-approval rejected on issue (owner issuing to owner)
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/issue",
            Some(OWNER_TOKEN),
            Some(json!({
                "id": "self-root",
                "subject_id": "owner",
                "scopes": ["read"],
                "max_tokens": 100,
                "max_budget_nano_usd": "1000",
                "expires_at": future,
                "remaining_depth": 1
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{v}");

        // 7. Attenuate rejects scope widening (403) and budget widening (400)
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/root-http/attenuate",
            Some(OWNER_TOKEN),
            Some(json!({
                "child_id": "child-wide-scope",
                "issuer_id": "agent-a",
                "subject_id": "agent-b",
                "scopes": ["read", "admin"],
                "max_tokens": 200,
                "max_budget_nano_usd": "10000",
                "expires_at": future - 100,
                "remaining_depth": 1
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{v}");

        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/root-http/attenuate",
            Some(OWNER_TOKEN),
            Some(json!({
                "child_id": "child-wide-budget",
                "issuer_id": "agent-a",
                "subject_id": "agent-b",
                "scopes": ["read"],
                "max_tokens": 1001,
                "max_budget_nano_usd": "10000",
                "expires_at": future - 100,
                "remaining_depth": 1
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");

        // 8. Valid attenuation
        let (st, child) = send_req(
            &app,
            "POST",
            "/api/passports/root-http/attenuate",
            Some(OWNER_TOKEN),
            Some(json!({
                "child_id": "child-http",
                "issuer_id": "agent-a",
                "subject_id": "agent-b",
                "scopes": ["read"],
                "max_tokens": 300,
                "max_budget_nano_usd": "20000",
                "expires_at": future - 100,
                "remaining_depth": 1
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{child}");
        assert_eq!(child["parent_id"], "root-http");

        // 9. GET /passports lists in deterministic order and states persistence mode
        let (st, list) = send_req(&app, "GET", "/api/passports", Some(OWNER_TOKEN), None).await;
        assert_eq!(st, StatusCode::OK, "{list}");
        assert_eq!(list["persistence"], "in_memory");
        let ids: Vec<&str> = list["passports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["child-http", "root-http"]);

        // 10. Redeem with wrong scope -> 403 (does not burn redemption_id)
        let r_once = rid("http-redeem", 1);
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/child-http/redeem",
            Some(OWNER_TOKEN),
            Some(json!({
                "redemption_id": r_once,
                "scope": "write",
                "tokens": 50,
                "budget_nano_usd": "500"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{v}");

        // 11. Valid redeem -> 200
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/child-http/redeem",
            Some(OWNER_TOKEN),
            Some(json!({
                "redemption_id": r_once,
                "scope": "read",
                "tokens": 50,
                "budget_nano_usd": "500"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["redeemed"], true);

        // 12. Replay same redemption_id -> 409 Conflict
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/child-http/redeem",
            Some(OWNER_TOKEN),
            Some(json!({
                "redemption_id": r_once,
                "scope": "read",
                "tokens": 10,
                "budget_nano_usd": "100"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{v}");

        // 13. Cascade revoke root -> invalidates root and child
        let (st, rev) = send_req(
            &app,
            "POST",
            "/api/passports/root-http/revoke",
            Some(OWNER_TOKEN),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{rev}");
        assert_eq!(rev["revoked_id"], "root-http");
        assert_eq!(rev["revoked_count"], 2);

        // 14. Redeem after revoke -> 403
        let r_after = rid("http-after-revoke", 2);
        let (st, v) = send_req(
            &app,
            "POST",
            "/api/passports/child-http/redeem",
            Some(OWNER_TOKEN),
            Some(json!({
                "redemption_id": r_after,
                "scope": "read",
                "tokens": 1,
                "budget_nano_usd": "1"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    }
}
