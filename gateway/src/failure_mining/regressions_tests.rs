use super::*;
use crate::failure_mining::{cases, taxonomy};
use serde_json::json;

const TWELVE_CATEGORIES: &[&str] = &[
    "malformed_tool_call",
    "wrong_tool_call",
    "wrong_format",
    "unsupported_quote",
    "wrong_answer",
    "sandbox_error",
    "engine_failed",
    "tool_error",
    "timeout",
    "provider_error",
    "stopped_at_limit",
    "empty_reply",
];

fn make_case(id: &str, type_id: &str, input: Value) -> cases::Case {
    let expected = taxonomy::get(type_id)
        .map(|t| t.expected)
        .unwrap_or("Expected outcome for unknown type.")
        .to_string();
    cases::Case {
        id: id.to_string(),
        draft: cases::Draft {
            type_id: type_id.to_string(),
            origin_table: "audit_log".to_string(),
            origin_id: format!("row-{id}"),
            origin_at: "2026-12-30T12:00:00Z".to_string(),
            app_version: Some("0.1.0".to_string()),
            session_id: Some("sess-1".to_string()),
            expected,
            input,
        },
        created_at: "2026-12-30T12:01:00Z".to_string(),
    }
}

fn synthetic_api_key() -> String {
    ["sk-", "ant-", "Ab12Cd34Ef56Gh78Ij90Kl12Mn34"].concat()
}

fn synthetic_bearer() -> String {
    ["Bearer ", "9f8e7d6c5b4a32109f8e7d6c5b4a3210"].concat()
}

fn synthetic_pem() -> String {
    let begin = ["-----BEGIN ", "PRIVATE KEY", "-----"].concat();
    let end = ["-----END ", "PRIVATE KEY", "-----"].concat();
    let body = "MIIabc123+/Qx9zK7mLpaB3dE6gH9jKMIIabc123+/Qx9zK7mLpaB3dE6gH9jK12";
    format!("{begin}\n{body}\n{end}")
}

#[test]
fn twelve_category_regression_suite_round_trips_and_verifies() {
    let mut input_cases = Vec::new();
    for (idx, type_id) in TWELVE_CATEGORIES.iter().enumerate() {
        let entry = taxonomy::get(type_id).expect("category must exist in taxonomy");
        assert_eq!(entry.kind, taxonomy::Kind::Failure, "{type_id} must be Kind::Failure");
        input_cases.push(make_case(
            &format!("case-{idx:02}"),
            type_id,
            json!({ "category": type_id, "idx": idx }),
        ));
    }

    let pack = build_regression_pack(&input_cases, "2026-12-30T18:00:00Z").expect("build pack");
    assert_eq!(pack.schema_version, SCHEMA_VERSION);
    assert_eq!(pack.case_count, 12);
    assert_eq!(pack.distinct_types.len(), 12);
    assert!(is_lower_hex_64(&pack.sha256));
    assert_eq!(verify_regression_pack(&pack), Ok(()));

    let json_text = serde_json::to_string(&pack).expect("serialize pack");
    let decoded: RegressionPack = serde_json::from_str(&json_text).expect("deserialize pack");
    assert_eq!(decoded, pack);
    assert_eq!(verify_regression_pack(&decoded), Ok(()));
}

#[test]
fn export_redacts_secrets_recursively_and_deterministically() {
    let api_key = synthetic_api_key();
    let bearer = synthetic_bearer();
    let pem = synthetic_pem();

    let mut c1 = make_case(
        "b-case",
        "provider_error",
        json!({
            "nested": {
                "auth": bearer,
                "items": [api_key, { "pem": pem }]
            }
        }),
    );
    c1.draft.expected = format!("Do not leak {api_key}");
    c1.draft.origin_id = format!("origin {api_key}");

    let c2 = make_case("a-case", "timeout", json!({ "note": "plain" }));

    let p1 = build_regression_pack(&[c1.clone(), c2.clone()], "2026-12-30T18:00:00Z").expect("build p1");
    let p2 = build_regression_pack(&[c2, c1], "2026-12-30T18:00:00Z").expect("build p2");

    // Sorting by case id makes exports deterministic regardless of input order.
    assert_eq!(p1.sha256, p2.sha256);
    assert_eq!(p1.cases[0].id, "a-case");
    assert_eq!(p1.cases[1].id, "b-case");

    let serialized = serde_json::to_string(&p1).expect("serialize");
    assert!(!serialized.contains(&api_key), "API key must be redacted");
    assert!(!serialized.contains("9f8e7d6c5b4a32109f8e7d6c5b4a3210"), "Bearer token must be redacted");
    assert!(!serialized.contains("MIIabc123+/"), "PEM body must be redacted");
    assert_eq!(verify_regression_pack(&p1), Ok(()));
}

#[test]
fn verify_rejects_unredacted_secret_even_with_valid_digest() {
    let mut pack = build_regression_pack(
        &[make_case("c-1", "provider_error", json!({ "ok": true }))],
        "2026-12-30T18:00:00Z",
    )
    .expect("build pack");

    let api_key = synthetic_api_key();
    pack.cases[0].input = json!({ "leaked": api_key });
    pack.sha256 = compute_pack_sha256(&pack);

    assert_eq!(
        verify_regression_pack(&pack),
        Err(PackError::UnredactedContent { case_id: "c-1".to_string() })
    );
}

#[test]
fn verify_rejects_tampering_and_bad_digest_formats() {
    let base = build_regression_pack(
        &[
            make_case("c-1", "wrong_answer", json!({ "ans": 41 })),
            make_case("c-2", "tool_error", json!({ "tool": "file_edit" })),
        ],
        "2026-12-30T18:00:00Z",
    )
    .expect("build base");

    let mut mutated_expected = base.clone();
    mutated_expected.cases[0].expected.push('!');
    assert_eq!(verify_regression_pack(&mutated_expected), Err(PackError::DigestMismatch));

    let mut mutated_input = base.clone();
    mutated_input.cases[0].input = json!({ "ans": 42 });
    assert_eq!(verify_regression_pack(&mutated_input), Err(PackError::DigestMismatch));

    let mut mutated_ts = base.clone();
    mutated_ts.exported_at = "2026-12-31T00:00:00Z".to_string();
    assert_eq!(verify_regression_pack(&mutated_ts), Err(PackError::DigestMismatch));

    let mut reordered = base.clone();
    reordered.cases.swap(0, 1);
    assert_eq!(verify_regression_pack(&reordered), Err(PackError::DigestMismatch));

    let mut mutated_types = base.clone();
    mutated_types.distinct_types.reverse();
    mutated_types.sha256 = compute_pack_sha256(&mutated_types);
    assert_eq!(verify_regression_pack(&mutated_types), Err(PackError::DistinctTypesMismatch));

    let mut uppercase_hex = base.clone();
    uppercase_hex.sha256 = base.sha256.to_ascii_uppercase();
    assert_eq!(verify_regression_pack(&uppercase_hex), Err(PackError::InvalidDigestFormat));

    let mut truncated_hex = base.clone();
    truncated_hex.sha256.truncate(63);
    assert_eq!(verify_regression_pack(&truncated_hex), Err(PackError::InvalidDigestFormat));
}

#[test]
fn build_and_verify_reject_structural_errors() {
    assert_eq!(
        build_regression_pack(&[], "   "),
        Err(PackError::InvalidTimestamp)
    );
    assert_eq!(
        build_regression_pack(&[make_case("  ", "wrong_answer", json!({}))], "2026-12-30T18:00:00Z"),
        Err(PackError::EmptyCaseId)
    );
    assert_eq!(
        build_regression_pack(
            &[
                make_case("dup", "wrong_answer", json!({})),
                make_case("dup", "timeout", json!({})),
            ],
            "2026-12-30T18:00:00Z"
        ),
        Err(PackError::DuplicateCaseId("dup".to_string()))
    );
    assert_eq!(
        build_regression_pack(
            &[make_case("c-1", "not_a_real_type", json!({}))],
            "2026-12-30T18:00:00Z"
        ),
        Err(PackError::UnknownFailureType("not_a_real_type".to_string()))
    );

    let max = cases::MAX_CASES as usize;
    let too_many: Vec<cases::Case> = (0..=max)
        .map(|i| make_case(&format!("id-{i}"), "timeout", json!({ "i": i })))
        .collect();
    assert_eq!(
        build_regression_pack(&too_many, "2026-12-30T18:00:00Z"),
        Err(PackError::TooManyCases { count: max + 1, max })
    );

    let mut bad_schema = build_regression_pack(&[], "2026-12-30T18:00:00Z").expect("empty pack");
    assert_eq!(verify_regression_pack(&bad_schema), Ok(()));
    bad_schema.schema_version = SCHEMA_VERSION + 1;
    assert_eq!(verify_regression_pack(&bad_schema), Err(PackError::UnsupportedSchema(SCHEMA_VERSION + 1)));

    let mut bad_count = build_regression_pack(&[], "2026-12-30T18:00:00Z").expect("empty pack");
    bad_count.case_count = 1;
    assert_eq!(
        verify_regression_pack(&bad_count),
        Err(PackError::CaseCountMismatch { declared: 1, actual: 0 })
    );
}
