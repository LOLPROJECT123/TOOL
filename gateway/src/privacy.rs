//! Effective privacy-class resolution ("the stricter class always wins"), and
//! the one answer to "may a request at this level go to this destination".
//!
//! `may_send` is the only table. The provider layer asks it for every model
//! call, and the picker, router, teams, eval runs and small-job models ask it
//! too (see `providers::privacy_refusal`). Every call site that builds a
//! `GenerationRequest` resolves its class through this module so that:
//!   * a stricter class can never be overridden by a looser one
//!     (session `local_only` + request `api_ok` => `local_only`);
//!   * unknown / misspelled classes fail closed to `local_only`;
//!   * the gateway-wide Local Only lock applies to paths that have no
//!     per-request privacy flag (bots, delegation, channel @mentions,
//!     cascade solve, the /v1 proxy, router, teams, benchmark).
//!
//! Airplane Mode (the persisted setting `privacy.airplane_mode`) holds the same
//! lock, and also stops price sync, downloads and balances.
//!
//! The gateway-wide lock is ON when Airplane Mode is, or when either:
//!   * the `HARNESS_LOCAL_ONLY` environment variable is set to 1/true/yes/on
//!     (operator lock; cannot be turned off over the API), or
//!   * the persisted setting `privacy.local_only_lock` is `{"enabled": true}`
//!     (toggled with `PUT /api/settings/local-only`).

use crate::db::Database;
use crate::providers::{classify_host, endpoint_for_display, is_third_party_api, parse_endpoint, Destination, HostClass};
use rusqlite::OptionalExtension;

pub const LOCAL_ONLY: &str = "local_only";
pub const API_OK: &str = "api_ok";
pub const LOCK_SETTING_KEY: &str = "privacy.local_only_lock";
pub const LOCK_ENV_VAR: &str = "HARNESS_LOCAL_ONLY";
/// Airplane Mode: `{"enabled": true|false}`, on until turned off again.
pub const AIRPLANE_SETTING_KEY: &str = "privacy.airplane_mode";
/// `lock_source` when only Airplane Mode holds the lock.
pub const AIRPLANE: &str = "airplane";

const LOCAL_ONLY_LEAD: &str = "Local Only is on (for this chat or the whole gateway), so messages only go to models on this computer.";
const AIRPLANE_LEAD: &str = "Airplane Mode is on, so messages only go to models on this computer.";
const ALLOW_OWN_COMPUTERS: &str = " For another computer, allow your own computers.";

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

/// May a request at this privacy level be sent to this destination?
/// `outside_label`: the provider is one of `providers::is_third_party_api`.
///
/// "Linked devices" (`fleet`) allows this computer only until devices can be
/// linked. An unknown word counts as Local Only.
pub fn may_send(class: &str, to: Destination, outside_label: bool) -> bool {
    match normalize(class) {
        "api_ok" => match to {
            Destination::InProcess | Destination::ThisComputer | Destination::LocalNetwork | Destination::Internet => true,
        },
        "self_hosted" => match to {
            Destination::InProcess | Destination::ThisComputer | Destination::LocalNetwork => true,
            Destination::Internet => false,
        },
        _ => match to {
            Destination::InProcess => true,
            Destination::ThisComputer => !outside_label,
            Destination::LocalNetwork | Destination::Internet => false,
        },
    }
}

/// A request that its privacy level does not let go where it would go.
/// `Display` is the sentence the owner reads.
#[derive(Debug, Clone)]
pub struct Refused {
    pub class: &'static str,
    pub to: Destination,
    text: String,
}

impl Refused {
    /// The destination as the chat routes name it to the page.
    pub fn destination_word(&self) -> &'static str {
        match self.to {
            Destination::InProcess | Destination::ThisComputer => "this_computer",
            Destination::LocalNetwork => "your_network",
            Destination::Internet => "internet",
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Refused {}

/// The refusal of `provider` at `endpoint` (the address that would be used;
/// `None`: the vendor's own). An address appears only as scheme, host, port.
pub(crate) fn refused(class: &str, to: Destination, provider: &str, endpoint: Option<&str>) -> Refused {
    let class = normalize(class);
    let shown = endpoint_for_display(endpoint.unwrap_or_default());
    let name = crate::providers::provider_title(provider);
    // A vendor's address is a public one; any other name may be anywhere.
    let custom = provider == "openai_compat";
    let unplaceable = (custom || !is_third_party_api(provider))
        && endpoint
            .and_then(|e| parse_endpoint(e).ok())
            .is_some_and(|u| u.host_str().map(classify_host) == Some(HostClass::UnknownName));
    // Each text stays under 300 characters, the most a queued message keeps.
    // Never said of a custom server, which is refused on this computer too.
    let here = if custom { "" } else { " If that is this computer, use 127.0.0.1." };
    let engines = "Use Ollama, llama.cpp, LM Studio or vLLM.";
    let text = if class == "self_hosted" {
        let lead = "This chat's privacy is \"My own computers\": messages only go to this computer and your own network.";
        if unplaceable {
            format!("{lead} TOOL cannot tell where {shown} leads, so it counts as the internet and nothing was sent. Use an IP address or a .local name.")
        } else {
            format!("{lead} {name} is on the internet, so nothing was sent. Choose a model on your computers, or a chat that allows outside providers.")
        }
    } else {
        let lead = if class == "fleet" {
            "This chat's privacy is \"linked devices\" (none can be linked yet), so messages only go to models on this computer."
        } else {
            LOCAL_ONLY_LEAD
        };
        match to {
            // On this computer, only an outside provider's kind is refused.
            Destination::InProcess | Destination::ThisComputer if custom => format!("{lead} TOOL cannot tell if the custom server at {shown} passes them on, so nothing was sent. {engines}"),
            Destination::InProcess | Destination::ThisComputer => format!("{lead} {name} counts as an outside provider, so nothing was sent. {engines}"),
            Destination::LocalNetwork => format!("{lead} {shown} is on your network, so nothing was sent.{here}{ALLOW_OWN_COMPUTERS}"),
            Destination::Internet if unplaceable && custom => format!("{lead} TOOL cannot tell where {shown} leads, so nothing was sent. {engines}"),
            Destination::Internet if unplaceable => format!("{lead} TOOL cannot tell where {shown} leads, so nothing was sent.{here}"),
            Destination::Internet => format!("{lead} {name} is on the internet, so nothing was sent. Choose a model on this computer."),
        }
    };
    Refused { class, to, text }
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
    stored_on(db, LOCK_SETTING_KEY)
}

/// Is Airplane Mode on? Read as `setting_lock_on` is: what cannot be read
/// counts as on.
pub fn airplane_on(db: &Database) -> bool {
    stored_on(db, AIRPLANE_SETTING_KEY)
}

fn stored_on(db: &Database, key: &str) -> bool {
    // Read directly, so an error is seen.
    let row = db.with_conn(|conn| {
        Ok(conn
            .query_row("SELECT value_json FROM settings WHERE key = ?1", [key], |r| r.get::<_, String>(0))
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

/// Where the gateway-wide lock comes from, if it is on. The two ways to turn
/// Local Only on are named before Airplane Mode.
pub fn lock_source(db: &Database) -> Option<&'static str> {
    if env_lock_on() {
        Some("env")
    } else if setting_lock_on(db) {
        Some("setting")
    } else if airplane_on(db) {
        Some(AIRPLANE)
    } else {
        None
    }
}

pub fn local_only_locked(db: &Database) -> bool {
    lock_source(db).is_some()
}

/// The level to save with something, so that it is not held to "this computer
/// only" for good because Airplane Mode was on when it was made. Local Only
/// tightens it, as `effective` does. Never decide a send with this.
pub fn to_save(db: &Database, candidates: &[&str]) -> String {
    let mut out: &'static str = API_OK;
    for c in candidates {
        out = stricter(out, c);
    }
    if env_lock_on() || setting_lock_on(db) {
        out = LOCAL_ONLY;
    }
    out.to_string()
}

/// `refusal`, naming Airplane Mode where that is what holds everything to this
/// computer.
pub fn named(db: &Database, refusal: Refused) -> Refused {
    if refusal.class != LOCAL_ONLY || lock_source(db) != Some(AIRPLANE) {
        return refusal;
    }
    let text = refusal
        .text
        .replacen(LOCAL_ONLY_LEAD, AIRPLANE_LEAD, 1)
        .replacen(ALLOW_OWN_COMPUTERS, "", 1);
    Refused { text, ..refusal }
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
        // Case/whitespace variants are canonicalised.
        assert_eq!(stricter(" Local_Only ", "api_ok"), "local_only");
        // Unknown classes (e.g. the old branch default "Standard") fail closed.
        assert_eq!(stricter("Standard", "api_ok"), "local_only");
        assert_eq!(normalize(""), "local_only");
    }

    #[test]
    fn may_send_table() {
        use Destination::{InProcess, Internet, LocalNetwork, ThisComputer};
        const Y: bool = true;
        const N: bool = false;
        // In-process, this computer, local network, internet; first without,
        // then with an outside label.
        type Row = (&'static str, [bool; 4], [bool; 4]);
        const ALL: [bool; 4] = [Y, Y, Y, Y];
        const OWN: [bool; 4] = [Y, Y, Y, N];
        const HERE: [bool; 4] = [Y, Y, N, N];
        const HERE_OUTSIDE: [bool; 4] = [Y, N, N, N];
        let rows: [Row; 7] = [
            ("api_ok", ALL, ALL),
            ("self_hosted", OWN, OWN),
            ("fleet", HERE, HERE_OUTSIDE),
            ("local_only", HERE, HERE_OUTSIDE),
            ("", HERE, HERE_OUTSIDE),
            ("api-ok", HERE, HERE_OUTSIDE),
            ("API_OK", ALL, ALL),
        ];
        for (class, plain, outside) in rows {
            for (i, to) in [InProcess, ThisComputer, LocalNetwork, Internet].into_iter().enumerate() {
                assert_eq!(may_send(class, to, false), plain[i], "{class:?} {to:?}");
                assert_eq!(may_send(class, to, true), outside[i], "{class:?} {to:?} outside label");
            }
        }
    }

    #[test]
    fn refusals_show_no_path_query_or_user() {
        let address = "http://192.168.1.50:11434/private-path/v1";
        for class in ["local_only", "fleet", "self_hosted"] {
            for to in [Destination::ThisComputer, Destination::LocalNetwork, Destination::Internet] {
                for provider in ["ollama", "openai_compat", "claude"] {
                    for endpoint in [None, Some(address), Some("http://user:pw@nas:1/private-path?key=1")] {
                        let text = refused(class, to, provider, endpoint).to_string();
                        assert!(text.contains("messages only go to"), "{text}");
                        for part in ["private-path", "key=1", "user:pw", "Blocked by privacy policy"] {
                            assert!(!text.contains(part), "{part}: {text}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_refusal_fits_in_a_queue_note() {
        // The longest is the linked devices text for a full IPv6 address, at
        // 298 characters: do not lengthen it.
        let ipv6 = "http://[fd00:1234:5678:9abc:def0:1234:5678:9abc]:11434/v1";
        let name = "http://the-computer-in-the-back-office:11434/v1";
        for class in ["local_only", "fleet", "self_hosted"] {
            for to in [Destination::ThisComputer, Destination::LocalNetwork, Destination::Internet] {
                for provider in ["ollama", "openai_compat", "azure_foundry", "claude"] {
                    for endpoint in [None, Some(ipv6), Some(name)] {
                        let text = refused(class, to, provider, endpoint).to_string();
                        assert!(text.chars().count() < 300, "{} {text}", text.chars().count());
                        if provider != "openai_compat" {
                            assert!(!text.contains("custom server"), "{text}");
                        }
                    }
                }
            }
        }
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

    fn set(db: &Database, key: &str, on: bool) {
        db.set_setting(key, &serde_json::json!({ "enabled": on }), true).unwrap();
    }

    #[test]
    fn airplane_mode_holds_the_lock_and_stays_until_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.db");
        let db = Database::open(&file).unwrap();
        if env_lock_on() {
            return;
        }
        set(&db, AIRPLANE_SETTING_KEY, true);
        assert_eq!(lock_source(&db), Some(AIRPLANE));
        assert_eq!(effective(&db, &["api_ok"]), "local_only");
        assert_eq!(to_save(&db, &["api_ok"]), "api_ok", "not saved as Local Only");
        assert_eq!(to_save(&db, &["self_hosted", "api_ok"]), "self_hosted");

        // Local Only is named first, and is what gets saved.
        set(&db, LOCK_SETTING_KEY, true);
        assert_eq!(lock_source(&db), Some("setting"));
        assert_eq!(to_save(&db, &["api_ok"]), "local_only");
        set(&db, LOCK_SETTING_KEY, false);

        // Another connection to the same file, as after a restart.
        drop(db);
        let db = Database::open(&file).unwrap();
        assert!(airplane_on(&db));
        set(&db, AIRPLANE_SETTING_KEY, false);
        assert_eq!(lock_source(&db), None);
        assert_eq!(effective(&db, &["api_ok"]), "api_ok");

        db.set_setting(AIRPLANE_SETTING_KEY, &serde_json::json!("off"), true).unwrap();
        assert!(airplane_on(&db), "what cannot be understood counts as on");
    }

    #[test]
    fn a_refusal_names_airplane_mode_only_when_that_is_why() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        if env_lock_on() {
            return;
        }
        let lan = || refused("local_only", Destination::LocalNetwork, "ollama", Some("http://192.168.1.50:11434"));
        assert_eq!(named(&db, lan()).to_string(), lan().to_string());

        set(&db, AIRPLANE_SETTING_KEY, true);
        for to in [Destination::ThisComputer, Destination::LocalNetwork, Destination::Internet] {
            for provider in ["ollama", "openai_compat", "claude"] {
                let text = named(&db, refused("local_only", to, provider, Some("http://192.168.1.50:1"))).to_string();
                assert!(text.starts_with("Airplane Mode is on, so messages only go to"), "{text}");
                assert!(!text.contains("Local Only") && !text.contains("allow your own"), "{text}");
            }
        }

        set(&db, LOCK_SETTING_KEY, true);
        assert!(named(&db, lan()).to_string().starts_with("Local Only is on"));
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
