use super::*;

fn source(session_id: &str, text: &str) -> DreamSource {
    DreamSource {
        session_id: session_id.to_string(),
        is_temporary: false,
        privacy_class: LOCAL_ONLY.to_string(),
        event_seq: 1,
        text: text.to_string(),
    }
}

#[test]
fn temporary_chats_yield_zero_proposals() {
    let sources = vec![
        DreamSource {
            is_temporary: true,
            ..source("sess_1", "Remember that the user prefers concise diffs.")
        },
        source("temporary", "Remember another preference."),
        source(" TEMPORARY ", "Remember a third preference."),
        source("temp\u{200B}orary", "Zero-width bypass attempt."),
        source("\u{FEFF}temporary", "BOM prefix bypass attempt."),
        source("ｔｅｍｐｏｒａｒｙ", "Fullwidth bypass attempt."),
    ];

    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert!(report.proposals.is_empty());
    assert_eq!(report.skipped_temporary, 6);
    assert_eq!(report.skipped_secret, 0);
    assert_eq!(report.skipped_duplicate, 0);
    assert_eq!(report.skipped_empty, 0);
    assert_eq!(report.skipped_over_limit, 0);
}

#[test]
fn secret_bearing_sources_are_skipped() {
    let sources = vec![
        source(
            "sess_api",
            "Use key sk-proj-1234567890AbCdEfGhIj for testing.",
        ),
        source(
            "sess_bearer",
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz123456",
        ),
        source(
            "sess_pem",
            "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQ\n-----END PRIVATE KEY-----",
        ),
        source(
            "sess:sk-proj-1234567890AbCdEfGhIj",
            "Harmless body text with secret in session id.",
        ),
        source(
            "sess_hidden_secret",
            "Use key sk-proj-\u{200B}1234567890AbCdEfGhIj for testing.",
        ),
        source("sess_ok", "Use snake_case for Rust module filenames."),
    ];

    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(report.skipped_secret, 5);
    assert_eq!(report.proposals[0].source_session_id, "sess_ok");
    assert_eq!(report.proposals[0].state, DreamProposalState::Proposed);
}

#[test]
fn secret_past_source_text_limit_is_still_detected() {
    let mut text = "a ".repeat(MAX_SOURCE_TEXT_BYTES);
    text.push_str("sk-proj-1234567890AbCdEfGhIj");
    let sources = vec![source("sess_long", &text)];

    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert!(report.proposals.is_empty());
    assert_eq!(report.skipped_secret, 1);
}

#[test]
fn normalize_and_stricter_privacy_fail_closed() {
    assert_eq!(normalize_privacy("api_ok"), API_OK);
    assert_eq!(normalize_privacy(" API_OK "), API_OK);
    assert_eq!(normalize_privacy("local_only"), LOCAL_ONLY);
    assert_eq!(normalize_privacy(""), LOCAL_ONLY);
    assert_eq!(normalize_privacy("unknown_class"), LOCAL_ONLY);
    assert_eq!(normalize_privacy("self_hosted"), LOCAL_ONLY);

    assert_eq!(stricter_privacy(API_OK, API_OK), API_OK);
    assert_eq!(stricter_privacy(API_OK, LOCAL_ONLY), LOCAL_ONLY);
    assert_eq!(stricter_privacy(LOCAL_ONLY, API_OK), LOCAL_ONLY);
    assert_eq!(stricter_privacy(API_OK, "mystery"), LOCAL_ONLY);
}

#[test]
fn unknown_privacy_defaults_to_local_only_and_excluded_from_api_ok_prompt() {
    let mut src = source("sess_1", "Prefer unit tests for pure helpers.");
    src.privacy_class = "weird_future_tier".to_string();

    let report = generate_dream_proposals(&[src], &BTreeSet::new());
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(report.proposals[0].privacy_class, LOCAL_ONLY);

    let mut approved_local = report.proposals[0].clone();
    approved_local.state = DreamProposalState::Approved;

    assert!(filter_approved_for_prompt(&[approved_local.clone()], API_OK).is_empty());
    assert_eq!(
        filter_approved_for_prompt(&[approved_local], LOCAL_ONLY).len(),
        1
    );
}

#[test]
fn deduplicates_against_existing_approved_shas_and_intra_run() {
    let first = source("sess_1", "Keep gateway error messages concise.");
    let first_report = generate_dream_proposals(&[first.clone()], &BTreeSet::new());
    assert_eq!(first_report.proposals.len(), 1);
    let existing: BTreeSet<String> = first_report
        .proposals
        .iter()
        .map(|p| p.content_sha256.clone())
        .collect();

    let sources = vec![
        source("sess_2", "keep gateway error messages concise."),
        source("sess_3", "Prefer BTreeSet for deterministic ordering."),
        source("sess_4", "  prefer   BTreeSet for deterministic ordering.  "),
    ];

    let report = generate_dream_proposals(&sources, &existing);
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(report.skipped_duplicate, 2);
    assert_eq!(
        report.proposals[0].content,
        "Prefer BTreeSet for deterministic ordering."
    );
}

#[test]
fn caps_proposals_per_run_at_ten() {
    let sources: Vec<DreamSource> = (0..15)
        .map(|i| source(&format!("sess_{i}"), &format!("Unique memory note #{i}.")))
        .collect();

    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert_eq!(report.proposals.len(), MAX_PROPOSALS_PER_RUN);
    assert_eq!(report.skipped_over_limit, 5);
    assert!(report
        .proposals
        .iter()
        .all(|p| p.state == DreamProposalState::Proposed));
}

#[test]
fn caps_inspected_sources_at_max_sources_per_run() {
    let total = MAX_SOURCES_PER_RUN + 7;
    let sources: Vec<DreamSource> = (0..total)
        .map(|i| DreamSource {
            is_temporary: true,
            ..source(&format!("sess_{i}"), &format!("Temp note {i}"))
        })
        .collect();

    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert!(report.proposals.is_empty());
    assert_eq!(report.skipped_temporary, MAX_SOURCES_PER_RUN);
    assert_eq!(report.skipped_over_limit, 7);
}

#[test]
fn filter_approved_for_prompt_excludes_proposed_rejected_and_local_on_api_ok() {
    let base = DreamProposal {
        id: "dream_0000000000000001".to_string(),
        state: DreamProposalState::Proposed,
        title: "Note".to_string(),
        content: "Body".to_string(),
        privacy_class: API_OK.to_string(),
        source_session_id: "sess_1".to_string(),
        source_event_seqs: vec![1],
        content_sha256: "a".repeat(64),
    };

    let proposed_api = base.clone();
    let rejected_api = DreamProposal {
        id: "dream_0000000000000002".to_string(),
        state: DreamProposalState::Rejected,
        ..base.clone()
    };
    let approved_api = DreamProposal {
        id: "dream_0000000000000003".to_string(),
        state: DreamProposalState::Approved,
        ..base.clone()
    };
    let approved_local = DreamProposal {
        id: "dream_0000000000000004".to_string(),
        state: DreamProposalState::Approved,
        privacy_class: LOCAL_ONLY.to_string(),
        ..base.clone()
    };
    let approved_unknown = DreamProposal {
        id: "dream_0000000000000005".to_string(),
        state: DreamProposalState::Approved,
        privacy_class: "unrecognized".to_string(),
        ..base
    };

    let all = vec![
        proposed_api,
        rejected_api,
        approved_api,
        approved_local,
        approved_unknown,
    ];

    let for_api = filter_approved_for_prompt(&all, API_OK);
    assert_eq!(for_api.len(), 1);
    assert_eq!(for_api[0].id, "dream_0000000000000003");

    let for_local = filter_approved_for_prompt(&all, LOCAL_ONLY);
    assert_eq!(for_local.len(), 3);
    assert_eq!(for_local[0].id, "dream_0000000000000003");
    assert_eq!(for_local[1].id, "dream_0000000000000004");
    assert_eq!(for_local[2].id, "dream_0000000000000005");
}

#[test]
fn utf8_safe_truncation_and_hidden_char_stripping() {
    let unicode = format!("Héllo\u{200B}\x07 {}", "é".repeat(400));
    let report = generate_dream_proposals(&[source("sess_u", &unicode)], &BTreeSet::new());
    assert_eq!(report.proposals.len(), 1);
    let p = &report.proposals[0];
    assert!(p.content.len() <= MAX_NOTE_BYTES);
    assert!(p.title.len() <= MAX_TITLE_BYTES);
    assert!(p.content.starts_with("Héllo "));
    assert!(!p.content.contains('\u{200B}'));
    assert!(!p.content.contains('\x07'));
    assert!(p.id.starts_with("dream_"));
    assert_eq!(p.id.len(), "dream_".len() + 16);
}

#[test]
fn obfuscated_secrets_in_session_id_and_past_source_limit_are_skipped() {
    let mut long_hidden = "a ".repeat(MAX_SOURCE_TEXT_BYTES);
    long_hidden.push_str("sk-proj-\u{E0001}1234567890\x07AbCdEfGhIj");

    let sources = vec![
        source(
            "sess:sk-proj-\u{E0001}1234567890\x07AbCdEfGhIj",
            "Harmless body with obfuscated secret in session id.",
        ),
        source("sess_long_hidden", &long_hidden),
        source("sess_clean", "Prefer deterministic sorting in reports."),
    ];

    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(report.skipped_secret, 2);
    assert_eq!(report.proposals[0].source_session_id, "sess_clean");
}

#[test]
fn filter_approved_for_prompt_fails_closed_for_non_local_only_targets() {
    let approved_local = DreamProposal {
        id: "dream_0000000000000001".to_string(),
        state: DreamProposalState::Approved,
        title: "Local note".to_string(),
        content: "Keep this local.".to_string(),
        privacy_class: LOCAL_ONLY.to_string(),
        source_session_id: "sess_1".to_string(),
        source_event_seqs: vec![1],
        content_sha256: "b".repeat(64),
    };
    let approved_api = DreamProposal {
        id: "dream_0000000000000002".to_string(),
        state: DreamProposalState::Approved,
        title: "API note".to_string(),
        content: "Safe for remote APIs.".to_string(),
        privacy_class: API_OK.to_string(),
        source_session_id: "sess_2".to_string(),
        source_event_seqs: vec![2],
        content_sha256: "c".repeat(64),
    };
    let all = vec![approved_local, approved_api];

    for target in ["self_hosted", "fleet", "", "unknown", API_OK] {
        let kept = filter_approved_for_prompt(&all, target);
        assert_eq!(kept.len(), 1, "target={target:?}");
        assert_eq!(kept[0].id, "dream_0000000000000002", "target={target:?}");
    }

    assert_eq!(filter_approved_for_prompt(&all, LOCAL_ONLY).len(), 2);
}

#[test]
fn empty_and_control_only_sources_are_skipped() {
    let sources = vec![
        source("sess_1", ""),
        source("sess_2", "   \n\t\r  "),
        source("sess_3", "\u{200B}\u{202E}\x00\x07"),
        source("", "Valid text with empty session id."),
        source("\u{200B}\u{FEFF}\x07  ", "Valid text with hidden-only session id."),
    ];
    let report = generate_dream_proposals(&sources, &BTreeSet::new());
    assert!(report.proposals.is_empty());
    assert_eq!(report.skipped_empty, 5);
}
