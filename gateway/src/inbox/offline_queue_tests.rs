use super::*;

const NOW: &str = "2026-12-30T20:00:00Z";
const FUTURE: &str = "2026-12-30T21:00:00Z";
const PAST: &str = "2026-12-30T19:00:00Z";
const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn sample_req(card_id: &str, kind: InboxCardKind, choice: &str) -> QueuedDecisionRequest {
    QueuedDecisionRequest {
        card_id: card_id.to_string(),
        kind,
        payload_hash: HASH.to_string(),
        expires_at: FUTURE.to_string(),
        choice: choice.to_string(),
        note: None,
        queued_at: NOW.to_string(),
    }
}

fn sample_question(multi_select: bool, max_selections: usize, allow_freeform: bool) -> StructuredQuestion {
    StructuredQuestion {
        prompt: "Which deployment strategy?".to_string(),
        options: vec![
            QuestionOption {
                id: "blue_green".to_string(),
                label: "Blue/Green".to_string(),
                description: Some("Zero-downtime swap".to_string()),
            },
            QuestionOption {
                id: "canary".to_string(),
                label: "Canary".to_string(),
                description: None,
            },
            QuestionOption {
                id: "rolling".to_string(),
                label: "Rolling".to_string(),
                description: Some("Gradual instance replacement".to_string()),
            },
        ],
        allow_freeform,
        multi_select,
        max_selections,
    }
}

#[test]
fn enqueue_rejects_secret_request_cards() {
    let mut q = OfflineDecisionQueue::new();
    let err = q
        .enqueue(sample_req("card-1", InboxCardKind::SecretRequest, "approved"), NOW)
        .unwrap_err();
    assert_eq!(err, QueueError::SecretsNeverQueued);
    assert!(q.is_empty());
}

#[test]
fn enqueue_validates_card_id_and_payload_hash() {
    let mut q = OfflineDecisionQueue::new();

    for bad_id in [
        "",
        "   ",
        "bad\nid",
        "bad\u{200b}id",
        "bad\u{E0001}id",
        &"a".repeat(MAX_ID_CHARS + 1),
    ] {
        let err = q
            .enqueue(sample_req(bad_id, InboxCardKind::Approval, "approved"), NOW)
            .unwrap_err();
        assert_eq!(err, QueueError::InvalidField("card_id"));
    }

    let secret_id = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    assert_eq!(
        q.enqueue(sample_req(secret_id, InboxCardKind::Approval, "approved"), NOW)
            .unwrap_err(),
        QueueError::SecretDetectedInAnswer
    );

    for bad_hash in [
        "short",
        "0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdeg",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0",
    ] {
        let mut req = sample_req("card-h", InboxCardKind::Approval, "approved");
        req.payload_hash = bad_hash.to_string();
        let err = q.enqueue(req, NOW).unwrap_err();
        assert_eq!(err, QueueError::InvalidField("payload_hash"));
    }
}

#[test]
fn enqueue_validates_timestamps_and_expiry() {
    let mut q = OfflineDecisionQueue::new();

    assert_eq!(
        q.enqueue(sample_req("card-1", InboxCardKind::Approval, "approved"), "not-a-date")
            .unwrap_err(),
        QueueError::InvalidField("now_rfc3339")
    );

    let mut req = sample_req("card-1", InboxCardKind::Approval, "approved");
    req.expires_at = "bad".to_string();
    assert_eq!(q.enqueue(req, NOW).unwrap_err(), QueueError::InvalidField("expires_at"));

    let mut req = sample_req("card-1", InboxCardKind::Approval, "approved");
    req.queued_at = "bad".to_string();
    assert_eq!(q.enqueue(req, NOW).unwrap_err(), QueueError::InvalidField("queued_at"));

    let mut req = sample_req("card-future-q", InboxCardKind::Approval, "approved");
    req.queued_at = FUTURE.to_string();
    assert_eq!(q.enqueue(req, NOW).unwrap_err(), QueueError::InvalidField("queued_at"));

    let mut req = sample_req("card-exp", InboxCardKind::Approval, "approved");
    req.expires_at = NOW.to_string();
    assert_eq!(
        q.enqueue(req, NOW).unwrap_err(),
        QueueError::ExpiredCard("card-exp".to_string())
    );

    let mut req = sample_req("card-past", InboxCardKind::Approval, "approved");
    req.expires_at = PAST.to_string();
    assert_eq!(
        q.enqueue(req, NOW).unwrap_err(),
        QueueError::ExpiredCard("card-past".to_string())
    );
}

#[test]
fn enqueue_enforces_closed_choice_allowlist() {
    let mut q = OfflineDecisionQueue::new();

    assert!(q.enqueue(sample_req("a1", InboxCardKind::Approval, "approved"), NOW).is_ok());
    assert!(q.enqueue(sample_req("a2", InboxCardKind::Approval, "denied"), NOW).is_ok());
    assert_eq!(
        q.enqueue(sample_req("a3", InboxCardKind::Approval, "answered"), NOW).unwrap_err(),
        QueueError::InvalidField("choice")
    );
    assert_eq!(
        q.enqueue(sample_req("a4", InboxCardKind::Approval, "maybe"), NOW).unwrap_err(),
        QueueError::InvalidField("choice")
    );

    assert!(q.enqueue(sample_req("q1", InboxCardKind::Question, "answered"), NOW).is_ok());
    assert_eq!(
        q.enqueue(sample_req("q2", InboxCardKind::Question, "approved"), NOW).unwrap_err(),
        QueueError::InvalidField("choice")
    );
}

#[test]
fn enqueue_validates_note_length_chars_and_secrets() {
    let mut q = OfflineDecisionQueue::new();

    let mut req = sample_req("n1", InboxCardKind::Question, "answered");
    req.note = Some("x".repeat(MAX_ANSWER_CHARS + 1));
    assert_eq!(q.enqueue(req, NOW).unwrap_err(), QueueError::InvalidField("note"));

    let mut req = sample_req("n2", InboxCardKind::Question, "answered");
    req.note = Some("hello\u{202e}world".to_string());
    assert_eq!(q.enqueue(req, NOW).unwrap_err(), QueueError::InvalidField("note"));

    let mut req = sample_req("n3", InboxCardKind::Question, "answered");
    req.note = Some("sk-proj-abcdefghijklmnopqrstuvwxyz123456".to_string());
    assert_eq!(q.enqueue(req, NOW).unwrap_err(), QueueError::SecretDetectedInAnswer);

    let mut req = sample_req("n4", InboxCardKind::Question, "answered");
    req.note = Some("Looks good, proceed.".to_string());
    assert!(q.enqueue(req, NOW).is_ok());
}

#[test]
fn enqueue_rejects_duplicates_and_enforces_capacity() {
    assert_eq!(OfflineDecisionQueue::new().max_entries(), MAX_QUEUED_DECISIONS);
    let mut q = OfflineDecisionQueue::with_max_entries(2);
    assert_eq!(q.max_entries(), 2);
    let first = q
        .enqueue(sample_req("dup-1", InboxCardKind::Approval, "approved"), NOW)
        .unwrap();
    let err = q
        .enqueue(sample_req("dup-1", InboxCardKind::Approval, "denied"), NOW)
        .unwrap_err();
    assert_eq!(err, QueueError::AlreadyQueued("dup-1".to_string()));
    assert_eq!(first.choice, "approved");

    q.enqueue(sample_req("cap-2", InboxCardKind::Approval, "denied"), NOW).unwrap();
    assert_eq!(
        q.enqueue(sample_req("cap-3", InboxCardKind::Approval, "approved"), NOW).unwrap_err(),
        QueueError::CapacityExceeded
    );
    assert_eq!(q.len(), 2);
}

#[test]
fn drain_separates_valid_expired_and_tampered_entries() {
    let mut q = OfflineDecisionQueue::new();

    let mut soon = sample_req("expiring", InboxCardKind::Approval, "approved");
    soon.expires_at = "2026-12-30T20:30:00Z".to_string();
    q.enqueue(soon, NOW).unwrap();

    let mut valid_req = sample_req("still-valid", InboxCardKind::Question, "answered");
    valid_req.expires_at = "2026-12-30T22:00:00Z".to_string();
    q.enqueue(valid_req, NOW).unwrap();

    q.enqueue(sample_req("tampered", InboxCardKind::Approval, "denied"), NOW).unwrap();
    assert!(verify_entry_digest(&q.entries_mut()[2]).is_ok());
    q.entries_mut()[2].choice = "approved".to_string();
    assert_eq!(
        verify_entry_digest(&q.entries_mut()[2]),
        Err(QueueError::DigestMismatch("tampered".to_string()))
    );

    q.enqueue(sample_req("secret-injected", InboxCardKind::Approval, "approved"), NOW)
        .unwrap();
    q.entries_mut()[3].kind = InboxCardKind::SecretRequest;
    let recomputed = compute_entry_digest(&q.entries_mut()[3]);
    q.entries_mut()[3].entry_digest = recomputed;

    let result = q.drain_valid("2026-12-30T20:45:00Z").unwrap();
    assert_eq!(result.valid.len(), 1);
    assert_eq!(result.valid[0].card_id, "still-valid");
    assert_eq!(result.expired_card_ids, vec!["expiring".to_string()]);
    assert_eq!(
        result.tampered_card_ids,
        vec!["tampered".to_string(), "secret-injected".to_string()]
    );
    assert!(q.is_empty());
}

#[test]
fn validate_question_rules() {
    assert!(validate_question(&sample_question(false, 1, false)).is_ok());
    assert!(validate_question(&sample_question(true, 2, true)).is_ok());

    let mut bad = sample_question(false, 1, false);
    bad.prompt = "   ".to_string();
    assert_eq!(validate_question(&bad), Err(QuestionError::InvalidQuestion("prompt")));

    let mut bad = sample_question(false, 1, false);
    bad.prompt = "a".repeat(MAX_PROMPT_CHARS + 1);
    assert_eq!(validate_question(&bad), Err(QuestionError::InvalidQuestion("prompt")));

    let mut bad = sample_question(false, 1, false);
    bad.options.truncate(1);
    assert_eq!(validate_question(&bad), Err(QuestionError::InvalidQuestion("options")));

    let mut bad = sample_question(false, 1, false);
    bad.options[1].id = bad.options[0].id.clone();
    assert_eq!(
        validate_question(&bad),
        Err(QuestionError::InvalidQuestion("duplicate option.id"))
    );

    let mut bad = sample_question(false, 1, false);
    bad.options[0].label = "a".repeat(MAX_LABEL_CHARS + 1);
    assert_eq!(validate_question(&bad), Err(QuestionError::InvalidQuestion("option.label")));

    let mut bad = sample_question(false, 1, false);
    bad.options[0].description = Some("bad\x07desc".to_string());
    assert_eq!(
        validate_question(&bad),
        Err(QuestionError::InvalidQuestion("description"))
    );

    let mut bad = sample_question(false, 1, false);
    bad.options[0].description = Some("d".repeat(MAX_DESCRIPTION_CHARS + 1));
    assert_eq!(
        validate_question(&bad),
        Err(QuestionError::InvalidQuestion("description"))
    );

    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    let mut bad = sample_question(false, 1, false);
    bad.prompt = format!("Use {secret}?");
    assert_eq!(validate_question(&bad), Err(QuestionError::SecretDetectedInAnswer));

    let mut bad = sample_question(false, 1, false);
    bad.options[0].id = secret.to_string();
    assert_eq!(validate_question(&bad), Err(QuestionError::SecretDetectedInAnswer));

    let mut bad = sample_question(false, 1, false);
    bad.options[0].label = format!("Key {secret}");
    assert_eq!(validate_question(&bad), Err(QuestionError::SecretDetectedInAnswer));

    let mut bad = sample_question(false, 1, false);
    bad.options[0].description = Some(format!("Desc {secret}"));
    assert_eq!(validate_question(&bad), Err(QuestionError::SecretDetectedInAnswer));

    assert_eq!(
        validate_question(&sample_question(false, 2, false)),
        Err(QuestionError::InvalidQuestion("max_selections"))
    );
    assert_eq!(
        validate_question(&sample_question(true, 0, false)),
        Err(QuestionError::InvalidQuestion("max_selections"))
    );
    assert_eq!(
        validate_question(&sample_question(true, 4, false)),
        Err(QuestionError::InvalidQuestion("max_selections"))
    );
}

#[test]
fn validate_structured_answer_rules() {
    let single = sample_question(false, 1, false);
    let ok = validate_structured_answer(&single, &["canary".to_string()], None).unwrap();
    assert_eq!(ok.selected_ids, vec!["canary"]);
    assert_eq!(ok.freeform, None);

    assert_eq!(
        validate_structured_answer(&single, &["unknown".to_string()], None),
        Err(QuestionError::UnknownOption("unknown".to_string()))
    );
    assert_eq!(
        validate_structured_answer(&single, &["bad\u{E0001}opt".to_string()], None),
        Err(QuestionError::InvalidCharacters)
    );
    assert_eq!(
        validate_structured_answer(&single, &["bad\x07opt".to_string()], None),
        Err(QuestionError::InvalidCharacters)
    );
    assert_eq!(
        validate_structured_answer(&single, &[ "a".repeat(MAX_ID_CHARS + 1) ], None),
        Err(QuestionError::InvalidQuestion("option.id"))
    );
    assert_eq!(
        validate_structured_answer(&single, &[], None),
        Err(QuestionError::SelectionCountInvalid)
    );
    assert_eq!(
        validate_structured_answer(&single, &["canary".to_string(), "rolling".to_string()], None),
        Err(QuestionError::SelectionCountInvalid)
    );
    assert_eq!(
        validate_structured_answer(&single, &["canary".to_string()], Some("extra")),
        Err(QuestionError::FreeformNotAllowed)
    );

    let multi = sample_question(true, 2, true);
    let ok = validate_structured_answer(
        &multi,
        &["blue_green".to_string(), "canary".to_string()],
        Some("Prefer low risk"),
    )
    .unwrap();
    assert_eq!(ok.selected_ids, vec!["blue_green", "canary"]);
    assert_eq!(ok.freeform.as_deref(), Some("Prefer low risk"));

    let ok_freeform_only =
        validate_structured_answer(&multi, &[], Some("Custom rollout")).unwrap();
    assert!(ok_freeform_only.selected_ids.is_empty());
    assert_eq!(ok_freeform_only.freeform.as_deref(), Some("Custom rollout"));

    assert_eq!(
        validate_structured_answer(&multi, &["canary".to_string(), "canary".to_string()], None),
        Err(QuestionError::DuplicateSelection("canary".to_string()))
    );
    assert_eq!(
        validate_structured_answer(
            &multi,
            &["blue_green".to_string(), "canary".to_string(), "rolling".to_string()],
            None
        ),
        Err(QuestionError::SelectionCountInvalid)
    );
    assert_eq!(
        validate_structured_answer(&multi, &[], Some(&"z".repeat(MAX_ANSWER_CHARS + 1))),
        Err(QuestionError::FreeformTooLong)
    );
    assert_eq!(
        validate_structured_answer(&multi, &[], Some("hi\u{200b}there")),
        Err(QuestionError::InvalidCharacters)
    );
    assert_eq!(
        validate_structured_answer(&multi, &[], Some("sk-proj-abcdefghijklmnopqrstuvwxyz123456")),
        Err(QuestionError::SecretDetectedInAnswer)
    );
}
