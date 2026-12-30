use super::mobile_intents::{
    compute_intent_tag_hex, verify_mobile_intent, IntentError, IntentReplayGuard, IntentSource,
    MobileIntentAction, SignedMobileIntent, MAX_INTENT_ID_CHARS, MAX_NOTIFICATION_TTL_SECS,
    MAX_PAYLOAD_CHARS, MAX_WIDGET_TTL_SECS,
};

const NOW_EPOCH: i64 = 1_750_000_000;

fn dynamic_hmac_material(seed: u8, len: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for idx in 0..len {
        let byte = seed
            .wrapping_mul(17)
            .wrapping_add((idx as u8).wrapping_mul(31))
            .wrapping_add(0x41);
        out.push(byte);
    }
    out
}

fn dynamic_intent_id(seq: u64) -> String {
    format!("intent-{}-{:08x}", seq, seq.wrapping_mul(2_654_435_761))
}

fn build_signed_intent(
    seq: u64,
    source: IntentSource,
    action: MobileIntentAction,
    target_id: Option<String>,
    payload_text: Option<String>,
    issued_at: i64,
    expires_at: i64,
    hmac_material: &[u8],
) -> SignedMobileIntent {
    let mut intent = SignedMobileIntent {
        intent_id: dynamic_intent_id(seq),
        source,
        action,
        target_id,
        payload_text,
        issued_at,
        expires_at,
        tag_hex: String::new(),
    };
    intent.tag_hex = compute_intent_tag_hex(&intent, hmac_material);
    intent
}

#[test]
fn accepts_all_sources_and_actions() {
    let material = dynamic_hmac_material(3, 32);
    let mut guard = IntentReplayGuard::default();

    let sources = [
        IntentSource::Widget,
        IntentSource::Shortcut,
        IntentSource::ShareSheet,
        IntentSource::NotificationAction,
    ];
    let actions = [
        MobileIntentAction::OpenChat,
        MobileIntentAction::QuickAsk,
        MobileIntentAction::OpenInbox,
        MobileIntentAction::OpenApprovalCard,
        MobileIntentAction::ShareText,
    ];

    let mut seq = 1u64;
    for source in sources {
        for action in actions {
            let intent = build_signed_intent(
                seq,
                source,
                action,
                Some(format!("target_{seq}-ok")),
                Some(format!("Draft message #{seq}")),
                NOW_EPOCH - 10,
                NOW_EPOCH + 120,
                &material,
            );
            assert_eq!(
                verify_mobile_intent(&intent, &material, NOW_EPOCH, &mut guard),
                Ok(())
            );
            seq += 1;
        }
    }
}

#[test]
fn rejects_tampered_tag_payload_and_action() {
    let material = dynamic_hmac_material(7, 32);
    let mut guard = IntentReplayGuard::default();

    let base = build_signed_intent(
        100,
        IntentSource::Widget,
        MobileIntentAction::QuickAsk,
        Some("chat_1".to_string()),
        Some("hello".to_string()),
        NOW_EPOCH - 5,
        NOW_EPOCH + 60,
        &material,
    );

    let mut bad_tag = base.clone();
    let flipped = if bad_tag.tag_hex.starts_with('a') {
        'b'
    } else {
        'a'
    };
    bad_tag.tag_hex.replace_range(0..1, &flipped.to_string());
    assert_eq!(
        verify_mobile_intent(&bad_tag, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidSignature)
    );

    let mut bad_payload = base.clone();
    bad_payload.payload_text = Some("tampered".to_string());
    assert_eq!(
        verify_mobile_intent(&bad_payload, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidSignature)
    );

    let mut bad_action = base.clone();
    bad_action.action = MobileIntentAction::OpenApprovalCard;
    assert_eq!(
        verify_mobile_intent(&bad_action, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidSignature)
    );

    let short_material = dynamic_hmac_material(9, 15);
    assert_eq!(
        verify_mobile_intent(&base, &short_material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidSignature)
    );
}

#[test]
fn rejects_replayed_intent_id() {
    let material = dynamic_hmac_material(11, 32);
    let mut guard = IntentReplayGuard::default();

    let intent = build_signed_intent(
        200,
        IntentSource::Shortcut,
        MobileIntentAction::OpenInbox,
        None,
        None,
        NOW_EPOCH - 1,
        NOW_EPOCH + 60,
        &material,
    );

    assert_eq!(
        verify_mobile_intent(&intent, &material, NOW_EPOCH, &mut guard),
        Ok(())
    );
    assert_eq!(
        verify_mobile_intent(&intent, &material, NOW_EPOCH + 1, &mut guard),
        Err(IntentError::ReplayRejected)
    );
}

#[test]
fn rejects_expired_and_future_issued_at() {
    let material = dynamic_hmac_material(13, 32);
    let mut guard = IntentReplayGuard::default();

    let expired = build_signed_intent(
        300,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH - 120,
        NOW_EPOCH,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&expired, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::Expired)
    );

    let future = build_signed_intent(
        301,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH + 1,
        NOW_EPOCH + 60,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&future, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::ClockInvalid)
    );
}

#[test]
fn enforces_source_specific_ttl_limits() {
    let material = dynamic_hmac_material(17, 32);
    let mut guard = IntentReplayGuard::default();

    let notif_too_long = build_signed_intent(
        400,
        IntentSource::NotificationAction,
        MobileIntentAction::OpenApprovalCard,
        Some("card_1".to_string()),
        None,
        NOW_EPOCH,
        NOW_EPOCH + MAX_NOTIFICATION_TTL_SECS + 1,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&notif_too_long, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::TtlTooLong)
    );

    let notif_exact = build_signed_intent(
        401,
        IntentSource::NotificationAction,
        MobileIntentAction::OpenApprovalCard,
        Some("card_1".to_string()),
        None,
        NOW_EPOCH,
        NOW_EPOCH + MAX_NOTIFICATION_TTL_SECS,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&notif_exact, &material, NOW_EPOCH, &mut guard),
        Ok(())
    );

    let widget_600 = build_signed_intent(
        402,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 600,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&widget_600, &material, NOW_EPOCH, &mut guard),
        Ok(())
    );

    let widget_too_long = build_signed_intent(
        403,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + MAX_WIDGET_TTL_SECS + 1,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&widget_too_long, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::TtlTooLong)
    );
}

#[test]
fn rejects_unredacted_sensitive_material_in_payload() {
    let material = dynamic_hmac_material(19, 32);
    let mut guard = IntentReplayGuard::default();

    let suffix: String = (0..24)
        .map(|i| (b'a' + ((i * 5) % 26)) as char)
        .collect();
    let sample_token = format!("{}{}{}", "sk", "-", suffix);
    let intent = build_signed_intent(
        500,
        IntentSource::ShareSheet,
        MobileIntentAction::ShareText,
        None,
        Some(format!("check {}", sample_token)),
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&intent, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::SecretInPayload)
    );
}

#[test]
fn rejects_hidden_control_and_oversized_fields() {
    let material = dynamic_hmac_material(23, 32);
    let mut guard = IntentReplayGuard::default();

    let oversized_payload = build_signed_intent(
        600,
        IntentSource::ShareSheet,
        MobileIntentAction::ShareText,
        None,
        Some("x".repeat(MAX_PAYLOAD_CHARS + 1)),
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&oversized_payload, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidPayload)
    );

    let hidden_payload = build_signed_intent(
        601,
        IntentSource::ShareSheet,
        MobileIntentAction::ShareText,
        None,
        Some(format!("hello{}world", '\u{200B}')),
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&hidden_payload, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidPayload)
    );

    let control_payload = build_signed_intent(
        602,
        IntentSource::ShareSheet,
        MobileIntentAction::ShareText,
        None,
        Some("line1\nline2".to_string()),
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&control_payload, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidPayload)
    );

    let mut bad_id = build_signed_intent(
        603,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    bad_id.intent_id = " ".to_string();
    assert_eq!(
        verify_mobile_intent(&bad_id, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidIntentId)
    );

    bad_id.intent_id = "a".repeat(MAX_INTENT_ID_CHARS + 1);
    assert_eq!(
        verify_mobile_intent(&bad_id, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidIntentId)
    );

    bad_id.intent_id = format!("abc{}def", '\u{202E}');
    assert_eq!(
        verify_mobile_intent(&bad_id, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidIntentId)
    );
}

#[test]
fn rejects_invalid_target_id() {
    let material = dynamic_hmac_material(29, 32);
    let mut guard = IntentReplayGuard::default();

    for bad_target in ["", " bad", "bad/slash", "bad:colon", "bad id"] {
        let intent = build_signed_intent(
            700,
            IntentSource::Widget,
            MobileIntentAction::OpenChat,
            Some(bad_target.to_string()),
            None,
            NOW_EPOCH,
            NOW_EPOCH + 60,
            &material,
        );
        assert_eq!(
            verify_mobile_intent(&intent, &material, NOW_EPOCH, &mut guard),
            Err(IntentError::InvalidTargetId)
        );
    }

    let oversized = build_signed_intent(
        701,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        Some("t".repeat(MAX_INTENT_ID_CHARS + 1)),
        None,
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    assert_eq!(
        verify_mobile_intent(&oversized, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidTargetId)
    );
}

#[test]
fn capacity_limit_and_prune_expired_recovery() {
    let material = dynamic_hmac_material(31, 32);
    let mut guard = IntentReplayGuard::with_limit(2);

    let first = build_signed_intent(
        800,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 10,
        &material,
    );
    let second = build_signed_intent(
        801,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 100,
        &material,
    );
    let third = build_signed_intent(
        802,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 100,
        &material,
    );

    assert_eq!(
        verify_mobile_intent(&first, &material, NOW_EPOCH, &mut guard),
        Ok(())
    );
    assert_eq!(
        verify_mobile_intent(&second, &material, NOW_EPOCH, &mut guard),
        Ok(())
    );
    assert_eq!(
        verify_mobile_intent(&third, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::CapacityExceeded)
    );

    // Once `first` expires, verifying `third` prunes `first` and succeeds.
    assert_eq!(
        verify_mobile_intent(&third, &material, NOW_EPOCH + 10, &mut guard),
        Ok(())
    );
}

#[test]
fn rejects_uppercase_and_short_tag_hex() {
    let material = dynamic_hmac_material(37, 32);
    let mut guard = IntentReplayGuard::default();

    let mut upper = build_signed_intent(
        900,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    upper.tag_hex = upper.tag_hex.to_ascii_uppercase();
    assert_eq!(
        verify_mobile_intent(&upper, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidTagFormat)
    );

    let mut short = build_signed_intent(
        901,
        IntentSource::Widget,
        MobileIntentAction::OpenChat,
        None,
        None,
        NOW_EPOCH,
        NOW_EPOCH + 60,
        &material,
    );
    short.tag_hex.truncate(63);
    assert_eq!(
        verify_mobile_intent(&short, &material, NOW_EPOCH, &mut guard),
        Err(IntentError::InvalidTagFormat)
    );
}
