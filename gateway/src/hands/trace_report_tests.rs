use super::desk::{Decided, Outcome, Record, StepRecord};
use super::record_db::{SqliteRecord, StoredStep};
use super::trace_report::{
    build_report, verify_report, ReportError, TraceReport, MAX_REPORT_STEPS,
    TRACE_REPORT_SCHEMA_VERSION,
};
use super::types::Kind;
use std::time::{Duration, UNIX_EPOCH};
use uuid::Uuid;

fn make_step(session: Uuid, at_ms: u64, step: &'static str) -> StepRecord {
    StepRecord {
        id: Uuid::new_v4(),
        session,
        at: UNIX_EPOCH + Duration::from_millis(at_ms),
        program: "notepad.exe".into(),
        step,
        element: Some((Kind::TextField, "Editor".into())),
        text: Some("hello".into()),
        decided: Decided::FreeStep,
    }
}

fn make_stored_step(session_id: &str, id: &str, at_unix_ms: i64) -> StoredStep {
    StoredStep {
        id: id.into(),
        session_id: session_id.into(),
        at_unix_ms,
        program: "notepad.exe".into(),
        step: "press".into(),
        element_kind: Some("button".into()),
        element_name: Some("Save".into()),
        text: None,
        decided: "owner_yes".into(),
        outcome: Some("done".into()),
    }
}

#[test]
fn round_trip_sqlite_export_json_and_verify() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();

    let s1 = make_step(session, 1_000, "type");
    let mut s2 = make_step(session, 2_000, "press");
    s2.element = Some((Kind::Button, "Save".into()));
    s2.text = None;
    s2.decided = Decided::OwnerYes;

    // Insert out of order to confirm chronological ordering in exported report.
    record.before(&s2).unwrap();
    record.before(&s1).unwrap();
    record.after(s1.id, Outcome::Done).unwrap();
    record.after(s2.id, Outcome::Unconfirmed).unwrap();

    let report = record.export_trace_report(&session.to_string()).unwrap();
    assert_eq!(report.schema_version, TRACE_REPORT_SCHEMA_VERSION);
    assert_eq!(report.session_id, session.to_string());
    assert_eq!(report.step_count, 2);
    assert_eq!(report.steps[0].id, s1.id.to_string());
    assert_eq!(report.steps[1].id, s2.id.to_string());
    assert_eq!(report.report_sha256.len(), 64);

    let json = serde_json::to_string(&report).unwrap();
    let decoded: TraceReport = serde_json::from_str(&json).unwrap();
    verify_report(&decoded).unwrap();
    assert_eq!(decoded, report);
}

#[test]
fn empty_session_produces_valid_zero_step_report() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4().to_string();

    let report = record.export_trace_report(&session).unwrap();
    assert_eq!(report.schema_version, TRACE_REPORT_SCHEMA_VERSION);
    assert_eq!(report.session_id, session);
    assert_eq!(report.step_count, 0);
    assert!(report.steps.is_empty());
    verify_report(&report).unwrap();
}

#[test]
fn empty_or_whitespace_session_id_is_rejected() {
    let record = SqliteRecord::open_in_memory().unwrap();
    assert!(record.export_steps("").is_err());
    assert!(record.export_steps("   ").is_err());
    assert!(matches!(
        record.export_trace_report(""),
        Err(ReportError::Storage(_))
    ));

    assert_eq!(build_report("", &[]), Err(ReportError::EmptySessionId));
    assert_eq!(build_report(" \t\n", &[]), Err(ReportError::EmptySessionId));

    let mut report = build_report("sess-1", &[]).unwrap();
    report.session_id = "  ".into();
    assert_eq!(verify_report(&report), Err(ReportError::EmptySessionId));
}

#[test]
fn tampering_any_field_fails_verify() {
    let s1 = make_stored_step("sess-1", "id-1", 100);
    let mut s2 = make_stored_step("sess-1", "id-2", 200);
    s2.element_name = Some("Cancel".into());
    s2.text = Some("note".into());
    let base = build_report("sess-1", &[s1, s2]).unwrap();
    verify_report(&base).unwrap();

    // session_id
    let mut t = base.clone();
    t.session_id = "sess-2".into();
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // step_count
    let mut t = base.clone();
    t.step_count = 1;
    assert!(matches!(
        verify_report(&t),
        Err(ReportError::StepCountMismatch { declared: 1, actual: 2 })
    ));

    // program
    let mut t = base.clone();
    t.steps[0].program = "calc.exe".into();
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // element_name
    let mut t = base.clone();
    t.steps[0].element_name = Some("Delete".into());
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // text
    let mut t = base.clone();
    t.steps[1].text = Some("tampered".into());
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // outcome
    let mut t = base.clone();
    t.steps[0].outcome = Some("not_done".into());
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // schema_version
    let mut t = base.clone();
    t.schema_version = TRACE_REPORT_SCHEMA_VERSION + 1;
    assert!(matches!(
        verify_report(&t),
        Err(ReportError::UnsupportedSchemaVersion { .. })
    ));

    // step reordering
    let mut t = base.clone();
    t.steps.swap(0, 1);
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // extra step
    let mut t = base.clone();
    let extra = t.steps[0].clone();
    t.steps.push(extra);
    t.step_count = t.steps.len();
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));

    // dropped step
    let mut t = base.clone();
    t.steps.pop();
    t.step_count = t.steps.len();
    assert_eq!(verify_report(&t), Err(ReportError::DigestMismatch));
}

#[test]
fn password_field_is_refused_in_build_and_verify_case_insensitive() {
    for variant in ["password_field", "PASSWORD_FIELD", "  Password_Field  "] {
        let mut s = make_stored_step("sess-pw", "step-pw", 10);
        s.element_kind = Some(variant.into());
        assert_eq!(
            build_report("sess-pw", &[s]),
            Err(ReportError::PasswordFieldRefused { step_id: "step-pw".into() })
        );

        let mut report = build_report("sess-pw", &[make_stored_step("sess-pw", "step-pw", 10)]).unwrap();
        report.steps[0].element_kind = Some(variant.into());
        assert_eq!(
            verify_report(&report),
            Err(ReportError::PasswordFieldRefused { step_id: "step-pw".into() })
        );
    }
}

#[test]
fn cross_session_row_is_refused_in_build_report() {
    let ok = make_stored_step("sess-a", "id-1", 100);
    let foreign = make_stored_step("sess-b", "id-2", 200);
    assert_eq!(
        build_report("sess-a", &[ok, foreign]),
        Err(ReportError::CrossSessionStep {
            expected: "sess-a".into(),
            actual: "sess-b".into(),
        })
    );
}

#[test]
fn negative_timestamp_is_refused_in_build_and_verify() {
    let bad = make_stored_step("sess-neg", "id-neg", -1);
    assert_eq!(
        build_report("sess-neg", &[bad]),
        Err(ReportError::NegativeTimestamp { step_id: "id-neg".into(), at_unix_ms: -1 })
    );

    let mut report =
        build_report("sess-neg", &[make_stored_step("sess-neg", "id-neg", 0)]).unwrap();
    report.steps[0].at_unix_ms = -42;
    assert_eq!(
        verify_report(&report),
        Err(ReportError::NegativeTimestamp { step_id: "id-neg".into(), at_unix_ms: -42 })
    );
}

#[test]
fn secret_injected_directly_into_sqlite_is_redacted_and_digest_matches() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = "sess-direct-secret";
    let secret = "sk-proj-1234567890abcdefghijklmnopqrstuvwxyz1234";

    record.with_conn(|conn| {
        conn.execute(
            "INSERT INTO hands_steps
                 (id, session_id, at_unix_ms, program, step, element_kind, element_name, text, decided, outcome)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                "raw-1",
                session,
                1234_i64,
                format!("app {secret}.exe"),
                format!("type {secret}"),
                "text_field",
                format!("Field {secret}"),
                format!("api_key={secret}"),
                "free_step",
                "done",
            ],
        )
        .unwrap();
    });

    let report = record.export_trace_report(session).unwrap();
    assert_eq!(report.step_count, 1);
    let entry = &report.steps[0];
    assert!(!entry.program.contains(secret), "program leaked secret");
    assert!(!entry.step.contains(secret), "step leaked secret");
    assert!(
        !entry.element_name.as_deref().unwrap().contains(secret),
        "element_name leaked secret"
    );
    assert!(!entry.text.as_deref().unwrap().contains(secret), "text leaked secret");
    verify_report(&report).unwrap();
}

#[test]
fn exceeding_max_report_steps_is_refused() {
    let session = "sess-big";
    let steps: Vec<StoredStep> = (0..=MAX_REPORT_STEPS)
        .map(|i| make_stored_step(session, &format!("id-{i}"), i as i64))
        .collect();
    assert_eq!(
        build_report(session, &steps),
        Err(ReportError::TooManySteps { count: MAX_REPORT_STEPS + 1, max: MAX_REPORT_STEPS })
    );

    let record = SqliteRecord::open_in_memory().unwrap();
    record.with_conn(|conn| {
        let tx = conn.unchecked_transaction().unwrap();
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO hands_steps
                         (id, session_id, at_unix_ms, program, step, element_kind, element_name, text, decided, outcome)
                     VALUES (?1, ?2, ?3, 'notepad.exe', 'press', 'button', 'OK', NULL, 'free_step', 'done')",
                )
                .unwrap();
            for i in 0..=MAX_REPORT_STEPS {
                stmt.execute(rusqlite::params![format!("r-{i}"), session, i as i64])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    });

    assert!(record.export_steps(session).is_err());
    assert!(matches!(
        record.export_trace_report(session),
        Err(ReportError::Storage(_))
    ));
}

#[test]
fn invalid_short_or_non_hex_digest_is_rejected() {
    let base = build_report("sess-hex", &[make_stored_step("sess-hex", "id-1", 1)]).unwrap();

    for bad in [
        "",
        "abcd",
        &"a".repeat(63),
        &"a".repeat(65),
        &format!("{}z", "a".repeat(63)),
    ] {
        let mut r = base.clone();
        r.report_sha256 = bad.into();
        assert_eq!(verify_report(&r), Err(ReportError::InvalidDigestFormat));
    }

    let mut wrong_hex = base.clone();
    let replacement = if base.report_sha256.starts_with('0') { '1' } else { '0' };
    wrong_hex.report_sha256 = format!("{replacement}{}", &base.report_sha256[1..]);
    assert_eq!(verify_report(&wrong_hex), Err(ReportError::DigestMismatch));
}

#[test]
fn unknown_json_fields_are_rejected() {
    let report = build_report("sess-u", &[make_stored_step("sess-u", "id-1", 1)]).unwrap();
    let mut val = serde_json::to_value(&report).unwrap();
    val["extra"] = serde_json::json!(true);
    assert!(serde_json::from_value::<TraceReport>(val).is_err());

    let mut val = serde_json::to_value(&report).unwrap();
    val["steps"][0]["extra"] = serde_json::json!("bad");
    assert!(serde_json::from_value::<TraceReport>(val).is_err());
}
