//! Effective privacy-class resolution ("the stricter class always wins").
//!
//! The provider layer hard-blocks third-party APIs only when a request's
//! `privacy_class` is exactly `"local_only"`. Every call site that builds a
//! `GenerationRequest` must therefore resolve its class through this module
//! so that:
//!   * a stricter class can never be overridden by a looser one
//!     (session `local_only` + request `api_ok` => `local_only`);
//!   * unknown / misspelled classes fail closed to `local_only`;
//!   * the gateway-wide Local Only lock applies to paths that have no
//!     per-request privacy flag (bots, delegation, channel @mentions,
//!     cascade solve, the /v1 proxy, router, teams, benchmark).
//!
//! The gateway-wide lock is ON when either:
//!   * the `HARNESS_LOCAL_ONLY` environment variable is set to 1/true/yes/on
//!     (operator lock; cannot be turned off over the API), or
//!   * the persisted setting `privacy.local_only_lock` is `{"enabled": true}`
//!     (toggled with `PUT /api/settings/local-only`).

use crate::db::Database;
use rusqlite::OptionalExtension;

pub const LOCAL_ONLY: &str = "local_only";
pub const API_OK: &str = "api_ok";
pub const LOCK_SETTING_KEY: &str = "privacy.local_only_lock";
pub const LOCK_ENV_VAR: &str = "HARNESS_LOCAL_ONLY";

/// Canonical spelling of a privacy class. Unknown values fail closed.
pub fn normalize(class: &str) -> &'static str {
    match class.trim().to_ascii_lowercase().as_str() {
        "local_only" => LOCAL_ONLY,
        "fleet" => "fleet",
        "self_hosted" => "self_hosted",
        "api_ok" => API_OK,
        _ => LOCAL_ONLY,
    }
}

/// Lower = stricter.
fn rank(class: &str) -> u8 {
    match normalize(class) {
        "local_only" => 0,
        "fleet" => 1,
        "self_hosted" => 2,
        _ => 3,
    }
}

/// The stricter of two privacy classes, in canonical spelling.
pub fn stricter(a: &str, b: &str) -> &'static str {
    if rank(a) <= rank(b) {
        normalize(a)
    } else {
        normalize(b)
    }
}

/// True if an env-var value means "on".
pub fn env_flag_on(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

pub fn env_lock_on() -> bool {
    env_flag_on(std::env::var(LOCK_ENV_VAR).ok().as_deref())
}

/// Persisted gateway-wide lock. No row means not locked. A row that cannot
/// be read, or is not `{"enabled": true|false}`, means locked.
pub fn setting_lock_on(db: &Database) -> bool {
    // Not `get_setting`: it reports a read error as "no row".
    let row = db.with_conn(|conn| {
        Ok(conn
            .query_row("SELECT value_json FROM settings WHERE key = ?1", [LOCK_SETTING_KEY], |r| r.get::<_, String>(0))
            .optional()?)
    });
    match row {
        Ok(None) => false,
        Ok(Some(text)) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("enabled")?.as_bool())
            .unwrap_or(true),
        Err(_) => true,
    }
}

/// Where the gateway-wide lock comes from, if it is on.
pub fn lock_source(db: &Database) -> Option<&'static str> {
    if env_lock_on() {
        Some("env")
    } else if setting_lock_on(db) {
        Some("setting")
    } else {
        None
    }
}

pub fn local_only_locked(db: &Database) -> bool {
    lock_source(db).is_some()
}

/// Resolve the class to send to the provider layer: the strictest of all
/// candidates, forced to `local_only` while the gateway-wide lock is on.
/// An empty candidate list means "no restriction known" (`api_ok`) before
/// the lock is applied.
pub fn effective(db: &Database, candidates: &[&str]) -> String {
    let mut out: &'static str = API_OK;
    for c in candidates {
        out = stricter(out, c);
    }
    if local_only_locked(db) {
        out = LOCAL_ONLY;
    }
    out.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stricter_class_always_wins() {
        assert_eq!(stricter("local_only", "api_ok"), "local_only");
        assert_eq!(stricter("api_ok", "local_only"), "local_only");
        assert_eq!(stricter("api_ok", "fleet"), "fleet");
        assert_eq!(stricter("self_hosted", "fleet"), "fleet");
        assert_eq!(stricter("api_ok", "api_ok"), "api_ok");
        // Case/whitespace variants are canonicalised so the provider gate
        // (exact "local_only" match) still fires.
        assert_eq!(stricter(" Local_Only ", "api_ok"), "local_only");
        // Unknown classes (e.g. the old branch default "Standard") fail closed.
        assert_eq!(stricter("Standard", "api_ok"), "local_only");
        assert_eq!(normalize(""), "local_only");
    }

    #[test]
    fn env_flag_parsing() {
        assert!(env_flag_on(Some("1")));
        assert!(env_flag_on(Some(" TRUE ")));
        assert!(env_flag_on(Some("on")));
        assert!(!env_flag_on(Some("0")));
        assert!(!env_flag_on(Some("")));
        assert!(!env_flag_on(None));
    }

    #[test]
    fn persisted_lock_forces_local_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        if env_lock_on() {
            // Operator lock active in this environment: everything is local.
            assert_eq!(effective(&db, &["api_ok"]), "local_only");
            return;
        }
        assert_eq!(effective(&db, &["api_ok"]), "api_ok");
        assert_eq!(effective(&db, &[]), "api_ok");
        db.set_setting(LOCK_SETTING_KEY, &serde_json::json!({ "enabled": true }), true)
            .unwrap();
        assert_eq!(effective(&db, &["api_ok"]), "local_only");
        assert_eq!(effective(&db, &[]), "local_only");
        db.set_setting(LOCK_SETTING_KEY, &serde_json::json!({ "enabled": false }), true)
            .unwrap();
        assert_eq!(effective(&db, &["api_ok", "local_only"]), "local_only");
        assert_eq!(effective(&db, &["api_ok"]), "api_ok");
    }

    #[test]
    fn a_lock_that_cannot_be_read_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        assert!(!setting_lock_on(&db), "no row");
        for (value, on) in [
            (serde_json::json!({ "enabled": false }), false),
            (serde_json::json!({ "enabled": true }), true),
            (serde_json::json!({ "enabled": "false" }), true),
            (serde_json::json!({}), true),
            (serde_json::json!(false), true),
            (serde_json::Value::Null, true),
        ] {
            db.set_setting(LOCK_SETTING_KEY, &value, true).unwrap();
            assert_eq!(setting_lock_on(&db), on, "{value}");
        }
        for broken in ["not json", "{\"enabled\": fal", ""] {
            db.with_conn(|c| {
                c.execute("UPDATE settings SET value_json = ?1 WHERE key = ?2", [broken, LOCK_SETTING_KEY])?;
                Ok(())
            })
            .unwrap();
            assert!(setting_lock_on(&db), "{broken:?}");
        }
        db.with_conn(|c| {
            c.execute_batch("DROP TABLE settings")?;
            Ok(())
        })
        .unwrap();
        assert!(setting_lock_on(&db), "read error");
    }
}
