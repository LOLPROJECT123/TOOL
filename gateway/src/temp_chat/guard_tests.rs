use super::guard::{
    validate_pin_manifest, verify_temp_chat_zero_rows, PinError, ProfilePinManifest, TableLeak,
    MAX_PINS_PER_PROFILE, MAX_PROFILES, MAX_PROFILE_ID_CHARS,
};
use rusqlite::Connection;
use std::collections::BTreeMap;

fn open_full_schema() -> Connection {
    let conn = Connection::open_in_memory().expect("open in-memory sqlite");
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT NOT NULL, title TEXT);
         CREATE TABLE events (id TEXT NOT NULL, session_id TEXT NOT NULL, payload TEXT);
         CREATE TABLE event_reasoning (id TEXT NOT NULL, session_id TEXT NOT NULL, text TEXT);
         CREATE TABLE compaction_snapshots (id TEXT NOT NULL, session_id TEXT NOT NULL, summary TEXT);
         CREATE TABLE context_requests (id TEXT NOT NULL, session_id TEXT NOT NULL, body TEXT);
         CREATE TABLE context_blobs (id TEXT NOT NULL, session_id TEXT NOT NULL, body TEXT);
         CREATE TABLE trace_spans (id TEXT NOT NULL, session_id TEXT NOT NULL, detail TEXT);
         CREATE TABLE memory_items (id TEXT NOT NULL, scope_id TEXT NOT NULL, body TEXT);
         CREATE TABLE memory_curation (id TEXT NOT NULL, source_session_id TEXT NOT NULL, note TEXT);
         CREATE TABLE memory_chat_privacy (id TEXT NOT NULL, session_id TEXT NOT NULL, level TEXT);
         CREATE TABLE btw_questions (id TEXT NOT NULL, session_id TEXT NOT NULL, text TEXT);
         CREATE TABLE rewind_checkpoints (id TEXT NOT NULL, session_id TEXT NOT NULL, label TEXT);
         CREATE TABLE usage_ledger (id TEXT NOT NULL, session_id TEXT NOT NULL);
         CREATE TABLE spend_ledger (id TEXT NOT NULL, session_id TEXT NOT NULL);
         CREATE TABLE audit_log (id TEXT NOT NULL, session_id TEXT NOT NULL);",
    )
    .expect("create schema");
    conn
}

#[test]
fn clean_tables_and_allowed_ledgers_pass_zero_rows_check() {
    let conn = open_full_schema();
    conn.execute(
        "INSERT INTO sessions (id, title) VALUES (?1, ?2)",
        ["session-abc", "ordinary chat"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (id, session_id, payload) VALUES (?1, ?2, ?3)",
        ["ev-1", "session-abc", "hello"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO usage_ledger (id, session_id) VALUES (?1, ?2)",
        ["u-1", "temporary"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO spend_ledger (id, session_id) VALUES (?1, ?2)",
        ["s-1", "temporary"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO audit_log (id, session_id) VALUES (?1, ?2)",
        ["a-1", "temporary"],
    )
    .unwrap();

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(report.zero_rows_ok);
    assert!(report.leaks.is_empty());
    assert_eq!(
        report.checked_tables,
        vec![
            "sessions",
            "events",
            "event_reasoning",
            "compaction_snapshots",
            "context_requests",
            "context_blobs",
            "trace_spans",
            "memory_items",
            "memory_curation",
            "memory_chat_privacy",
            "btw_questions",
            "rewind_checkpoints",
        ]
    );
}

#[test]
fn stray_temporary_rows_across_real_schema_fail_closed_without_content() {
    let conn = open_full_schema();
    conn.execute(
        "INSERT INTO sessions (id, title) VALUES (?1, ?2)",
        ["temporary", "private-title-must-not-leak"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (id, session_id, payload) VALUES (?1, ?2, ?3)",
        ["ev-1", " TEMPORARY ", "private-event-payload"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO context_requests (id, session_id, body) VALUES (?1, ?2, ?3)",
        ["cr-1", "temporary", "private-context-body"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO trace_spans (id, session_id, detail) VALUES (?1, ?2, ?3)",
        ["tr-1", " Temporary ", "private-trace-detail"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO memory_items (id, scope_id, body) VALUES (?1, ?2, ?3)",
        ["mi-1", "temporary", "private-memory-body"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO memory_curation (id, source_session_id, note) VALUES (?1, ?2, ?3)",
        ["mc-1", "temporary", "private-curation-note"],
    )
    .unwrap();

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(!report.zero_rows_ok);
    assert_eq!(
        report.leaks,
        vec![
            TableLeak {
                table: "sessions".to_string(),
                count: 1,
            },
            TableLeak {
                table: "events".to_string(),
                count: 1,
            },
            TableLeak {
                table: "context_requests".to_string(),
                count: 1,
            },
            TableLeak {
                table: "trace_spans".to_string(),
                count: 1,
            },
            TableLeak {
                table: "memory_items".to_string(),
                count: 1,
            },
            TableLeak {
                table: "memory_curation".to_string(),
                count: 1,
            },
        ]
    );

    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("private-title-must-not-leak"));
    assert!(!json.contains("private-event-payload"));
    assert!(!json.contains("private-context-body"));
    assert!(!json.contains("private-trace-detail"));
    assert!(!json.contains("private-memory-body"));
    assert!(!json.contains("private-curation-note"));
}

#[test]
fn detects_control_nbsp_zwsp_and_tag_char_disguised_temporary_rows() {
    let conn = open_full_schema();
    for (idx, val) in [
        "\ttemporary\n",
        "\u{00A0}temporary",
        "temporary\u{200B}",
        "temp\u{E0001}orary",
    ]
    .iter()
    .enumerate()
    {
        conn.execute(
            "INSERT INTO sessions (id, title) VALUES (?1, ?2)",
            [*val, &format!("row-{idx}")],
        )
        .unwrap();
    }

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(!report.zero_rows_ok);
    assert_eq!(
        report.leaks,
        vec![TableLeak {
            table: "sessions".to_string(),
            count: 4,
        }]
    );
}

#[test]
fn missing_optional_tables_and_columns_skipped_cleanly() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT NOT NULL);
         CREATE TABLE events (unrelated_col TEXT NOT NULL);",
    )
    .unwrap();

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(report.zero_rows_ok);
    assert_eq!(report.checked_tables, vec!["sessions"]);
    assert!(report.leaks.is_empty());

    let empty = Connection::open_in_memory().unwrap();
    let empty_report = verify_temp_chat_zero_rows(&empty).unwrap();
    assert!(empty_report.zero_rows_ok);
    assert!(empty_report.checked_tables.is_empty());
    assert!(empty_report.leaks.is_empty());
}

#[test]
fn valid_multi_profile_six_pin_manifest_returns_deterministic_digest() {
    let mut profiles_a = BTreeMap::new();
    profiles_a.insert(
        "work".to_string(),
        vec![
            "home".to_string(),
            "agent".to_string(),
            "code".to_string(),
            "projects".to_string(),
            "temp_chat".to_string(),
            "settings".to_string(),
        ],
    );
    profiles_a.insert(
        "personal".to_string(),
        vec![
            "home".to_string(),
            "images".to_string(),
            "library".to_string(),
            "voice".to_string(),
            "inbox".to_string(),
            "plugins".to_string(),
        ],
    );

    let mut profiles_b = BTreeMap::new();
    profiles_b.insert(
        "personal".to_string(),
        profiles_a.get("personal").unwrap().clone(),
    );
    profiles_b.insert("work".to_string(), profiles_a.get("work").unwrap().clone());

    let digest_a = validate_pin_manifest(&ProfilePinManifest {
        profiles: profiles_a,
    })
    .unwrap();
    let digest_b = validate_pin_manifest(&ProfilePinManifest {
        profiles: profiles_b,
    })
    .unwrap();

    assert_eq!(digest_a, digest_b);
    assert_eq!(digest_a.len(), 64);
    assert!(digest_a
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
}

#[test]
fn empty_manifest_and_zero_pin_profile_pass_and_pin_order_changes_digest() {
    let empty_digest = validate_pin_manifest(&ProfilePinManifest {
        profiles: BTreeMap::new(),
    })
    .unwrap();
    assert_eq!(empty_digest.len(), 64);

    let mut zero_pins = BTreeMap::new();
    zero_pins.insert("blank".to_string(), Vec::new());
    let zero_digest = validate_pin_manifest(&ProfilePinManifest {
        profiles: zero_pins,
    })
    .unwrap();
    assert_eq!(zero_digest.len(), 64);
    assert_ne!(empty_digest, zero_digest);

    let mut order_a = BTreeMap::new();
    order_a.insert(
        "default".to_string(),
        vec!["home".to_string(), "agent".to_string()],
    );
    let mut order_b = BTreeMap::new();
    order_b.insert(
        "default".to_string(),
        vec!["agent".to_string(), "home".to_string()],
    );
    assert_ne!(
        validate_pin_manifest(&ProfilePinManifest { profiles: order_a }).unwrap(),
        validate_pin_manifest(&ProfilePinManifest { profiles: order_b }).unwrap(),
    );
}

#[test]
fn exact_boundary_caps_pass() {
    let max_id = "a".repeat(MAX_PROFILE_ID_CHARS);
    let mut profiles = BTreeMap::new();
    for i in 0..MAX_PROFILES {
        let id = if i == 0 {
            max_id.clone()
        } else {
            format!("profile_{i}")
        };
        profiles.insert(
            id,
            vec![
                "home".to_string(),
                "agent".to_string(),
                "images".to_string(),
                "library".to_string(),
                "code".to_string(),
                "projects".to_string(),
            ],
        );
    }
    assert_eq!(profiles.len(), MAX_PROFILES);
    assert_eq!(profiles.values().next().unwrap().len(), MAX_PINS_PER_PROFILE);

    let digest = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap();
    assert_eq!(digest.len(), 64);
}

#[test]
fn rejects_too_many_pins() {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "default".to_string(),
        vec![
            "home".to_string(),
            "agent".to_string(),
            "images".to_string(),
            "library".to_string(),
            "code".to_string(),
            "projects".to_string(),
            "scheduled".to_string(),
        ],
    );

    let err = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap_err();
    assert_eq!(
        err,
        PinError::TooManyPins {
            profile_id: "default".to_string(),
            count: MAX_PINS_PER_PROFILE + 1,
        }
    );
}

#[test]
fn rejects_duplicate_pin() {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "default".to_string(),
        vec!["home".to_string(), "agent".to_string(), "home".to_string()],
    );

    let err = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap_err();
    assert_eq!(
        err,
        PinError::DuplicatePin {
            profile_id: "default".to_string(),
            tile_id: "home".to_string(),
        }
    );
}

#[test]
fn rejects_unknown_padded_hidden_oversized_and_token_shaped_tiles() {
    let oversized = "t".repeat(40);
    let token_shaped = "tok_live_abc123-def456=xyz";
    for bad_tile in [
        "bogus",
        " home ",
        "HOME",
        "home\u{200B}",
        "home\u{E0001}",
        oversized.as_str(),
        token_shaped,
    ] {
        let mut profiles = BTreeMap::new();
        profiles.insert("default".to_string(), vec![bad_tile.to_string()]);
        let err = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap_err();
        assert!(matches!(err, PinError::UnknownTile(_)));
        let msg = err.to_string();
        assert!(!msg.contains('\u{200B}'));
        assert!(!msg.contains('\u{E0001}'));
        assert!(!msg.contains(&oversized));
        assert!(!msg.contains(token_shaped));
    }
}

#[test]
fn rejects_invalid_profile_ids() {
    let too_long = "a".repeat(MAX_PROFILE_ID_CHARS + 1);
    let cases = [
        "",
        " padded",
        "padded ",
        "has space",
        "bad\nid",
        "hidden\u{200B}id",
        "tag\u{E0001}id",
        too_long.as_str(),
    ];

    for bad_id in cases {
        let mut profiles = BTreeMap::new();
        profiles.insert(bad_id.to_string(), vec!["home".to_string()]);
        let err = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap_err();
        assert!(
            matches!(err, PinError::InvalidProfileId(_)),
            "expected InvalidProfileId for {bad_id:?}, got {err:?}"
        );
        let msg = err.to_string();
        assert!(!msg.contains('\u{200B}'));
        assert!(!msg.contains('\u{E0001}'));
        assert!(!msg.contains('\n'));
    }
}

#[test]
fn rejects_too_many_profiles() {
    let mut profiles = BTreeMap::new();
    for i in 0..=MAX_PROFILES {
        profiles.insert(format!("profile_{i}"), vec!["home".to_string()]);
    }

    let err = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap_err();
    assert_eq!(err, PinError::TooManyProfiles);
}
