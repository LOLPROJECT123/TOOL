use super::confirm_rollback::{
    ConfirmOrRollback, RollbackError, RollbackReason, MAX_CONFIRM_ATTEMPTS,
    MAX_CONFIRM_WINDOW_SECS, MIN_CONFIRM_WINDOW_SECS,
};

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn happy_path_propose_effective_confirm_survives_deadline() {
    let mut state = ConfirmOrRollback::new("old-setting".to_string());
    assert_eq!(state.committed(), "old-setting");
    assert!(!state.has_pending());
    assert_eq!(state.last_rollback_reason(), None);

    let ticket = state
        .propose("new-setting".to_string(), HASH_A, "owner:1", 30, 1_000)
        .expect("propose should succeed");
    assert!(state.has_pending());
    assert_eq!(ticket.deadline_unix, 1_030);
    assert_eq!(ticket.confirm_token.len(), 64);

    // Before confirmation and before deadline, effective value is the proposal,
    // while committed remains the old baseline.
    assert_eq!(state.effective(1_010), "new-setting");
    assert_eq!(state.committed(), "old-setting");

    state
        .confirm(&ticket.change_id, &ticket.confirm_token, HASH_A, 1_029)
        .expect("confirm should succeed");
    assert!(!state.has_pending());
    assert_eq!(state.last_rollback_reason(), None);
    assert_eq!(state.committed(), "new-setting");

    // Survives past deadline after commit.
    assert_eq!(state.tick(5_000), None);
    assert_eq!(state.effective(5_001), "new-setting");
}

#[test]
fn auto_rollback_on_window_expired_via_tick_effective_and_confirm() {
    // Via tick at exact deadline
    let mut s1 = ConfirmOrRollback::new(1u32);
    let t1 = s1.propose(2, HASH_A, "owner", 20, 100).unwrap();
    assert_eq!(s1.tick(120), Some(RollbackReason::WindowExpired));
    assert!(!s1.has_pending());
    assert_eq!(s1.last_rollback_reason(), Some(RollbackReason::WindowExpired));
    assert_eq!(*s1.committed(), 1);
    assert_eq!(
        s1.confirm(&t1.change_id, &t1.confirm_token, HASH_A, 121),
        Err(RollbackError::NoPendingChange)
    );

    // Via effective
    let mut s2 = ConfirmOrRollback::new("v1");
    let _t2 = s2.propose("v2", HASH_A, "owner", 15, 200).unwrap();
    assert_eq!(*s2.effective(215), "v1");
    assert!(!s2.has_pending());
    assert_eq!(s2.last_rollback_reason(), Some(RollbackReason::WindowExpired));

    // Via confirm at now == deadline
    let mut s3 = ConfirmOrRollback::new("v1");
    let t3 = s3.propose("v2", HASH_A, "owner", 15, 300).unwrap();
    assert_eq!(
        s3.confirm(&t3.change_id, &t3.confirm_token, HASH_A, 315),
        Err(RollbackError::AutoRolledBack(RollbackReason::WindowExpired))
    );
    assert!(!s3.has_pending());
    assert_eq!(*s3.committed(), "v1");
}

#[test]
fn auto_rollback_on_clock_rollback_and_pre_epoch_never_regresses_last_unix() {
    let mut state = ConfirmOrRollback::new("safe");
    let t1 = state.propose("risky", HASH_A, "owner", 60, 1_000).unwrap();
    assert_eq!(*state.effective(1_010), "risky");

    // Moving clock backwards triggers rollback and does not lower last_unix.
    assert_eq!(state.tick(1_005), Some(RollbackReason::ClockRollback));
    assert!(!state.has_pending());
    assert_eq!(
        state.last_rollback_reason(),
        Some(RollbackReason::ClockRollback)
    );
    assert_eq!(*state.committed(), "safe");
    assert_eq!(
        state.propose("after-rollback", HASH_A, "owner", 30, 1_009),
        Err(RollbackError::InvalidTimestamp)
    );

    // Confirming the old ticket is now rejected.
    assert_eq!(
        state.confirm(&t1.change_id, &t1.confirm_token, HASH_A, 1_011),
        Err(RollbackError::NoPendingChange)
    );

    // Pre-epoch timestamp (<= 0) while pending also triggers ClockRollback.
    let _t2 = state.propose("risky-2", HASH_B, "owner", 60, 1_020).unwrap();
    assert_eq!(state.tick(0), Some(RollbackReason::ClockRollback));
    assert!(!state.has_pending());
    assert_eq!(*state.committed(), "safe");

    let _t3 = state.propose("risky-3", HASH_B, "owner", 60, 1_025).unwrap();
    assert_eq!(state.tick(-5), Some(RollbackReason::ClockRollback));
    assert!(!state.has_pending());
    assert_eq!(*state.committed(), "safe");
}

#[test]
fn auto_rollback_after_max_failed_attempts_mixed() {
    assert_eq!(MAX_CONFIRM_ATTEMPTS, 3);
    let mut state = ConfirmOrRollback::new("orig");
    let ticket = state.propose("next", HASH_A, "phone:1", 60, 500).unwrap();

    // 1st: wrong change_id
    assert_eq!(
        state.confirm("wrong-id", &ticket.confirm_token, HASH_A, 501),
        Err(RollbackError::WrongChangeId)
    );
    assert!(state.has_pending());

    // 2nd: wrong token
    assert_eq!(
        state.confirm(&ticket.change_id, "0000", HASH_A, 502),
        Err(RollbackError::WrongToken)
    );
    assert!(state.has_pending());

    // 3rd: wrong hash -> auto rollback
    assert_eq!(
        state.confirm(&ticket.change_id, &ticket.confirm_token, HASH_B, 503),
        Err(RollbackError::AutoRolledBack(
            RollbackReason::TooManyFailedAttempts
        ))
    );
    assert!(!state.has_pending());
    assert_eq!(
        state.last_rollback_reason(),
        Some(RollbackReason::TooManyFailedAttempts)
    );
    assert_eq!(*state.effective(504), "orig");
    assert_eq!(*state.committed(), "orig");
}

#[test]
fn overlapping_proposal_refused_until_expiry_or_manual_rollback() {
    let mut state = ConfirmOrRollback::new("base");
    let _t1 = state.propose("first", HASH_A, "owner", 30, 100).unwrap();
    assert_eq!(
        state.propose("second", HASH_B, "owner", 30, 110),
        Err(RollbackError::ChangeAlreadyPending)
    );

    // Allowed immediately after expiry.
    let _t2 = state.propose("after-expiry", HASH_B, "owner", 30, 130).unwrap();
    assert_eq!(*state.effective(135), "after-expiry");

    // Manual rollback returns true once, false when idle, and allows new proposal.
    assert!(state.rollback_now());
    assert!(!state.rollback_now());
    assert_eq!(
        state.last_rollback_reason(),
        Some(RollbackReason::ManualRollback)
    );
    assert_eq!(*state.effective(136), "base");

    let _t3 = state.propose("after-manual", HASH_A, "owner", 15, 137).unwrap();
    assert!(state.has_pending());
}

#[test]
fn propose_validation_errors() {
    let mut state = ConfirmOrRollback::new("base");

    // Window bounds
    assert_eq!(
        state.propose("x", HASH_A, "owner", MIN_CONFIRM_WINDOW_SECS - 1, 100),
        Err(RollbackError::InvalidWindow)
    );
    assert_eq!(
        state.propose("x", HASH_A, "owner", MAX_CONFIRM_WINDOW_SECS + 1, 100),
        Err(RollbackError::InvalidWindow)
    );

    // Timestamp <= 0 and backwards
    assert_eq!(
        state.propose("x", HASH_A, "owner", 30, 0),
        Err(RollbackError::InvalidTimestamp)
    );
    assert_eq!(
        state.propose("x", HASH_A, "owner", 30, -10),
        Err(RollbackError::InvalidTimestamp)
    );
    assert_eq!(state.tick(500), None);
    assert_eq!(
        state.propose("x", HASH_A, "owner", 30, 499),
        Err(RollbackError::InvalidTimestamp)
    );

    // Hash validation: uppercase, short, non-hex
    let upper = "A".repeat(64);
    let short = "a".repeat(63);
    let non_hex = format!("g{}", "a".repeat(63));
    for bad_hash in [upper.as_str(), short.as_str(), non_hex.as_str()] {
        assert_eq!(
            state.propose("x", bad_hash, "owner", 30, 500),
            Err(RollbackError::InvalidHash),
            "hash should be rejected: {bad_hash}"
        );
    }

    // Actor validation: empty, whitespace, non-ASCII, >128 chars, zero-width space
    let too_long = "a".repeat(129);
    for bad_actor in [
        "",
        "owner 1",
        "owner\t1",
        "café",
        "owner\u{200B}",
        too_long.as_str(),
    ] {
        assert_eq!(
            state.propose("x", HASH_A, bad_actor, 30, 500),
            Err(RollbackError::InvalidActor),
            "actor should be rejected: {bad_actor:?}"
        );
    }
}

#[test]
fn confirm_ticket_debug_redacts_token_and_tokens_are_distinct() {
    use sha2::{Digest, Sha256};

    let mut state = ConfirmOrRollback::new("base");
    let t1 = state.propose("one", HASH_A, "owner", 30, 1_000).unwrap();
    let dbg = format!("{t1:?}");
    assert!(dbg.contains("[REDACTED]"), "debug output should redact: {dbg}");
    assert!(
        !dbg.contains(&t1.confirm_token),
        "debug output leaked raw token: {dbg}"
    );

    let state_dbg = format!("{state:?}");
    let token_sha256_hex: String = Sha256::digest(t1.confirm_token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(
        !state_dbg.contains(&t1.confirm_token),
        "state debug output leaked raw token: {state_dbg}"
    );
    assert!(
        !state_dbg.contains(&token_sha256_hex),
        "state debug output leaked token sha256: {state_dbg}"
    );
    assert!(state.rollback_now());

    let t2 = state.propose("two", HASH_B, "owner", 30, 1_001).unwrap();
    assert_ne!(t1.confirm_token, t2.confirm_token);
    assert_ne!(t1.change_id, t2.change_id);
}

#[test]
fn propose_i64_max_rejected_without_poisoning_last_unix() {
    let mut state = ConfirmOrRollback::new("base");
    assert_eq!(
        state.propose("overflow", HASH_A, "owner", 30, i64::MAX),
        Err(RollbackError::InvalidTimestamp)
    );
    assert!(!state.has_pending());
    let ticket = state
        .propose("valid", HASH_A, "owner", 30, 1_000)
        .expect("subsequent valid propose should succeed");
    assert!(state.has_pending());
    assert_eq!(ticket.deadline_unix, 1_030);
}

#[test]
fn propose_and_confirm_under_clock_rollback_return_auto_rolled_back() {
    // propose while pending with now_unix < last_unix
    let mut s1 = ConfirmOrRollback::new("safe");
    let _t1 = s1.propose("pending", HASH_A, "owner", 60, 1_000).unwrap();
    assert_eq!(*s1.effective(1_010), "pending");
    assert_eq!(
        s1.propose("newer", HASH_B, "owner", 30, 1_005),
        Err(RollbackError::AutoRolledBack(RollbackReason::ClockRollback))
    );
    assert!(!s1.has_pending());
    assert_eq!(s1.last_rollback_reason(), Some(RollbackReason::ClockRollback));
    assert_eq!(*s1.committed(), "safe");

    // confirm while pending with now_unix < last_unix and wrong token
    let mut s2 = ConfirmOrRollback::new("safe");
    let t2 = s2.propose("pending", HASH_A, "owner", 60, 2_000).unwrap();
    assert_eq!(*s2.effective(2_010), "pending");
    assert_eq!(
        s2.confirm(&t2.change_id, "wrong-token", HASH_A, 2_005),
        Err(RollbackError::AutoRolledBack(RollbackReason::ClockRollback))
    );
    assert!(!s2.has_pending());
    assert_eq!(s2.last_rollback_reason(), Some(RollbackReason::ClockRollback));
    assert_eq!(*s2.committed(), "safe");
}
