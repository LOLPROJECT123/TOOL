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
         CREATE TABLE memory_items (id TEXT NOT NULL, session_id TEXT NOT NULL, body TEXT);
         CREATE TABLE memories (id TEXT NOT NULL, session_id TEXT NOT NULL, content TEXT);
         CREATE TABLE curated_memory_notes (id TEXT NOT NULL, session_id TEXT NOT NULL, note TEXT);
         CREATE TABLE trace_events (id TEXT NOT NULL, session_id TEXT NOT NULL, detail TEXT);",
    )
    .expect("create schema");
    conn
}

#[test]
fn clean_tables_pass_zero_rows_check() {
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

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(report.zero_rows_ok);
    assert!(report.leaks.is_empty());
    assert_eq!(
        report.checked_tables,
        vec![
            "sessions",
            "events",
            "memory_items",
            "memories",
            "curated_memory_notes",
            "trace_events",
        ]
    );
}

#[test]
fn stray_temporary_sessions_fail_closed_without_returning_content() {
    let conn = open_full_schema();
    conn.execute(
        "INSERT INTO sessions (id, title) VALUES (?1, ?2)",
        ["temporary", "sensitive-title-must-not-leak"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO sessions (id, title) VALUES (?1, ?2)",
        [" TEMPORARY ", "another-sensitive-title"],
    )
    .unwrap();

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(!report.zero_rows_ok);
    assert_eq!(
        report.leaks,
        vec![TableLeak {
            table: "sessions".to_string(),
            count: 2,
        }]
    );

    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("sensitive-title-must-not-leak"));
    assert!(!json.contains("another-sensitive-title"));
}

#[test]
fn stray_temporary_event_or_trace_fails_closed() {
    let conn = open_full_schema();
    conn.execute(
        "INSERT INTO events (id, session_id, payload) VALUES (?1, ?2, ?3)",
        ["ev-9", "temporary", "private-event-payload"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO trace_events (id, session_id, detail) VALUES (?1, ?2, ?3)",
        ["tr-3", " Temporary ", "private-trace-detail"],
    )
    .unwrap();

    let report = verify_temp_chat_zero_rows(&conn).unwrap();
    assert!(!report.zero_rows_ok);
    assert_eq!(
        report.leaks,
        vec![
            TableLeak {
                table: "events".to_string(),
                count: 1,
            },
            TableLeak {
                table: "trace_events".to_string(),
                count: 1,
            },
        ]
    );

    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("private-event-payload"));
    assert!(!json.contains("private-trace-detail"));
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
fn rejects_unknown_or_padded_tile() {
    for bad_tile in ["bogus", " home ", "HOME", "home\u{200B}"] {
        let mut profiles = BTreeMap::new();
        profiles.insert("default".to_string(), vec![bad_tile.to_string()]);
        let err = validate_pin_manifest(&ProfilePinManifest { profiles }).unwrap_err();
        assert!(matches!(err, PinError::UnknownTile(_)));
        assert!(!err.to_string().contains('\u{200B}'));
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
