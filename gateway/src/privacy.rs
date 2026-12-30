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

/// Where the two switches are on the pages.
pub const AIRPLANE_PLACE: &str = "Settings → Airplane Mode";
pub const LOCAL_ONLY_PLACE: &str = "Settings → Privacy → Local Only lock (on a phone: Home, the privacy button)";

const ALLOW_OWN_COMPUTERS: &str = " For another computer, allow your own computers.";
/// What a model call that is held to this computer says it is held to.
const ONLY_MODELS_HERE: &str = "messages only go to models on this computer";

/// Whose own level refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Of {
    Chat,
    Team,
    Work,
    Run,
    Request,
}

/// Why something is refused for Local Only, Airplane Mode or a privacy level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The environment variable. `airplane_too`: Airplane Mode is on as well.
    /// `own_too`: the thing's own level refuses as well.
    Env { airplane_too: bool, own_too: Option<(Of, &'static str)> },
    /// The Local Only setting. `unreadable`: it could not be read, so it
    /// counts as on.
    Setting { unreadable: bool, airplane_too: bool, own_too: Option<(Of, &'static str)> },
    Airplane { unreadable: bool },
    /// The thing's own level refuses, whatever the switches say.
    Own { of: Of, level: &'static str },
    /// The chat's level could not be read.
    UnreadableChat,
    /// A switch held it when it was checked and no longer does.
    SwitchedSince,
}

/// The one builder of every sentence that refuses for Local Only, Airplane
/// Mode or a privacy level: the cause, what is not done (`so`), and where the
/// cause is changed in order `to` do it.
pub fn sentence(cause: Cause, so: &str, to: &str) -> String {
    let airplane_as_well = |on: bool| if on { format!(" Airplane Mode is on as well: turn it off in {AIRPLANE_PLACE} too.") } else { String::new() };
    let own_as_well = |own: Option<(Of, &'static str)>| own.map_or_else(String::new, |(of, level)| format!(" {} is set to {} as well.", whose(of).0, level_name(level)));
    let unread = |switch: &str, place: &str| format!("TOOL could not read whether {switch} is on, so it is treated as on and {so}. Turn it off in {place} to save it again and {to}.");
    match cause {
        Cause::Env { airplane_too, own_too } => format!(
            "Local Only is on, so {so}. {LOCK_ENV_VAR} set it where TOOL is started, not on the page: remove it there and restart TOOL to {to}.{}{}",
            own_as_well(own_too),
            airplane_as_well(airplane_too)
        ),
        Cause::Setting { unreadable: false, airplane_too, own_too } => {
            format!("Local Only is on, so {so}. Turn it off in {LOCAL_ONLY_PLACE} to {to}.{}{}", own_as_well(own_too), airplane_as_well(airplane_too))
        }
        Cause::Setting { unreadable: true, airplane_too, own_too } => {
            format!("{}{}{}", unread("Local Only", LOCAL_ONLY_PLACE), own_as_well(own_too), airplane_as_well(airplane_too))
        }
        Cause::Airplane { unreadable: false } => format!("Airplane Mode is on, so {so}. Turn it off in {AIRPLANE_PLACE} to {to}."),
        Cause::Airplane { unreadable: true } => unread("Airplane Mode", AIRPLANE_PLACE),
        Cause::Own { of, level } => {
            let (what, fix) = whose(of);
            format!("{what} is set to {}, so {so}. {fix} to {to}.", level_name(level))
        }
        Cause::UnreadableChat => format!("TOOL could not read this chat's privacy level, so it counts as Local Only and {so}. Open another chat to {to}."),
        Cause::SwitchedSince => format!("A privacy switch was on when this was checked, so {so}. Try again to {to}."),
    }
}

/// What a level belongs to, and how another one is chosen for it.
fn whose(of: Of) -> (&'static str, &'static str) {
    match of {
        Of::Chat => ("This chat", "Start a new chat with another level"),
        Of::Team => ("This team", "Run the team with another level"),
        Of::Work => ("This work", "Start it with another level"),
        Of::Run => ("This run", "Start a run with another level"),
        Of::Request => ("This request", "Send it with another level"),
    }
}

fn level_name(level: &str) -> &'static str {
    match normalize(level) {
        // Curly quotes: they read the same in a JSON reply.
        "fleet" => "“linked devices” (none can be linked yet)",
        "self_hosted" => "“My own computers”",
        "api_ok" => "API Allowed",
        _ => "Local Only",
    }
}

/// `sentence` for a caller who is not the owner and cannot change either
/// switch: it says whom to ask, and names no variable or page.
pub fn ask_owner(cause: Cause, so: &str, to: &str) -> String {
    let switch = match cause {
        Cause::Env { .. } | Cause::Setting { unreadable: false, .. } => "Local Only is on",
        Cause::Setting { unreadable: true, .. } => "TOOL could not read whether Local Only is on, so it is treated as on",
        Cause::Airplane { unreadable: false } => "Airplane Mode is on",
        Cause::Airplane { unreadable: true } => "TOOL could not read whether Airplane Mode is on, so it is treated as on",
        Cause::Own { of, level } => {
            let what = whose(of).0;
            return format!("{what} is set to {}, so {so}. Ask the owner for another level to {to}.", level_name(level));
        }
        Cause::UnreadableChat => "TOOL could not read this chat's privacy level, so it counts as Local Only",
        Cause::SwitchedSince => return format!("A privacy switch was on when this was checked, so {so}. Try again to {to}."),
    };
    format!("{switch}, so {so}. Ask the owner to change that to {to}.")
}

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
    /// What the cause holds it to, and what was found out about the destination.
    so: &'static str,
    detail: String,
    /// Whose level `class` is.
    whose: Of,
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
    // Each text stays short enough for a queued message to keep whole.
    // Never said of a custom server, which is refused on this computer too.
    let here = if custom { "" } else { " If that is this computer, use 127.0.0.1." };
    let engines = "Use Ollama, llama.cpp, LM Studio or vLLM.";
    let (so, detail) = if class == "self_hosted" {
        let detail = if unplaceable {
            format!("TOOL cannot tell where {shown} leads, so it counts as the internet and nothing was sent. Use an IP address or a .local name.")
        } else {
            format!("{name} is on the internet, so nothing was sent. Choose a model on your computers, or a chat that allows outside providers.")
        };
        ("messages only go to this computer and your own network", detail)
    } else {
        let detail = match to {
            // On this computer, only an outside provider's kind is refused.
            Destination::InProcess | Destination::ThisComputer if custom => format!("TOOL cannot tell if the custom server at {shown} passes them on, so nothing was sent. {engines}"),
            Destination::InProcess | Destination::ThisComputer => format!("{name} counts as an outside provider, so nothing was sent. {engines}"),
            Destination::LocalNetwork => format!("{shown} is on your network, so nothing was sent.{here}{ALLOW_OWN_COMPUTERS}"),
            Destination::Internet if unplaceable && custom => format!("TOOL cannot tell where {shown} leads, so nothing was sent. {engines}"),
            Destination::Internet if unplaceable => format!("TOOL cannot tell where {shown} leads, so nothing was sent.{here}"),
            Destination::Internet => format!("{name} is on the internet, so nothing was sent. Choose a model on this computer."),
        };
        (ONLY_MODELS_HERE, detail)
    };
    let text = format!("{} {detail}", sentence(Cause::Own { of: Of::Request, level: class }, so, "send this"));
    Refused { class, to, text, so, detail, whose: Of::Request }
}

impl Refused {
    /// The same refusal, for `cause`.
    fn for_cause(self, cause: Cause) -> Refused {
        let detail = match cause {
            Cause::Own { .. } | Cause::UnreadableChat => self.detail.clone(),
            // Another level does not get past a switch.
            _ => self.detail.replacen(ALLOW_OWN_COMPUTERS, "", 1),
        };
        let text = format!("{} {detail}", sentence(cause, self.so, "send this"));
        Refused { text, ..self }
    }

    /// The same refusal, saying whose own level it is.
    pub fn of(self, of: Of) -> Refused {
        let cause = Cause::Own { of, level: self.class };
        Refused { whose: of, ..self.for_cause(cause) }
    }
}

/// True if an env-var value means "on".
pub fn env_flag_on(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

#[cfg(test)]
thread_local! {
    /// Stands in for the environment variable, on this thread only.
    pub(crate) static TEST_ENV_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn env_lock_on() -> bool {
    #[cfg(test)]
    if TEST_ENV_LOCK.get() {
        return true;
    }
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
    stored(db, key) != Some(false)
}

/// A switch as stored; `None`: it cannot be read.
fn stored(db: &Database, key: &str) -> Option<bool> {
    db.with_conn(|conn| Ok(stored_in(conn, key))).ok().flatten()
}

/// `airplane_cause` for a caller that holds the connection, so that it can
/// check inside its own transaction.
#[cfg(test)]
pub fn airplane_cause_in(conn: &rusqlite::Connection) -> Option<Cause> {
    let on = stored_in(conn, AIRPLANE_SETTING_KEY);
    (on != Some(false)).then_some(Cause::Airplane { unreadable: on.is_none() })
}

fn stored_in(conn: &rusqlite::Connection, key: &str) -> Option<bool> {
    // Read directly, so an error is seen.
    let row = conn
        .query_row("SELECT value_json FROM settings WHERE key = ?1", [key], |r| r.get::<_, String>(0))
        .optional();
    match row {
        Ok(None) => Some(false),
        Ok(Some(text)) => serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v.get("enabled")?.as_bool()),
        Err(_) => None,
    }
}

/// Airplane Mode as the cause, if it is on.
pub fn airplane_cause(db: &Database) -> Option<Cause> {
    let on = stored(db, AIRPLANE_SETTING_KEY);
    (on != Some(false)).then_some(Cause::Airplane { unreadable: on.is_none() })
}

/// The switch that holds the whole gateway now, the two ways to turn Local
/// Only on named before Airplane Mode.
pub fn held_by(db: &Database) -> Option<Cause> {
    let airplane = airplane_cause(db);
    #[cfg(test)]
    after_lock_read();
    let airplane_too = airplane.is_some();
    if env_lock_on() {
        Some(Cause::Env { airplane_too, own_too: None })
    } else if setting_lock_on(db) {
        Some(Cause::Setting { unreadable: stored(db, LOCK_SETTING_KEY).is_none(), airplane_too, own_too: None })
    } else {
        // Airplane Mode as first read: a switch turned meanwhile frees nothing.
        airplane.or_else(|| airplane_cause(db))
    }
}

/// `cause` of a switch, saying that the thing's own level refuses as well.
fn with_own(cause: Cause, own: Option<(Of, &'static str)>) -> Cause {
    match cause {
        Cause::Env { airplane_too, .. } => Cause::Env { airplane_too, own_too: own },
        Cause::Setting { unreadable, airplane_too, .. } => Cause::Setting { unreadable, airplane_too, own_too: own },
        other => other,
    }
}

/// Why something of level `own`, which refuses by itself if `own_refuses`, is
/// refused. Airplane Mode is never the cause of what would be refused anyway.
pub fn cause(db: &Database, of: Of, own: &str, own_refuses: bool) -> Cause {
    let level = normalize(own);
    match held_by(db) {
        Some(c @ (Cause::Env { .. } | Cause::Setting { .. })) => with_own(c, own_refuses.then_some((of, level))),
        Some(c) if !own_refuses => c,
        // Turned off between the check and these words: the level did not refuse.
        None if !own_refuses && level == API_OK => Cause::SwitchedSince,
        _ => Cause::Own { of, level },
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

/// `refusal`, naming the gateway-wide switch that holds everything to this
/// computer and where it is turned off.
pub fn named(db: &Database, refusal: Refused) -> Refused {
    explain(db, refusal, None)
}

/// `named`, where `own` is the refusal the thing's own level gives by itself:
/// that one is kept unless a Local Only switch is the cause.
pub fn explain(db: &Database, refusal: Refused, own: Option<Refused>) -> Refused {
    if refusal.class != LOCAL_ONLY {
        return own.unwrap_or(refusal);
    }
    match held_by(db) {
        Some(c @ (Cause::Env { .. } | Cause::Setting { .. })) => refusal.for_cause(with_own(c, own.map(|o| (o.whose, o.class)))),
        held => match (own, held) {
            (Some(own), _) => own,
            (None, Some(c)) => refusal.for_cause(c),
            (None, None) => refusal,
        },
    }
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
    let locked = local_only_locked(db);
    #[cfg(test)]
    after_lock_read();
    if locked {
        out = LOCAL_ONLY;
    }
    out.to_string()
}

/// The stricter of the levels as they were chosen, whatever a switch says: for
/// the words of a refusal. Never decide a send with this.
pub fn chosen(candidates: &[&str]) -> String {
    candidates.iter().fold(API_OK, |out, c| stricter(out, c)).to_string()
}

/// `chosen` for a send from TOOL's own pages. Beside a Local Only switch the
/// page sends "Local Only" by itself, so only what the chat has recorded counts
/// as its own level. For the words only.
pub fn chosen_for_words(db: &Database, recorded: Option<&str>, asked: &str) -> String {
    let recorded = recorded.unwrap_or(API_OK);
    if env_lock_on() || setting_lock_on(db) {
        chosen(&[recorded])
    } else {
        chosen(&[recorded, asked])
    }
}

/// `effective` and `to_save` of the same candidates, from one reading of the
/// lock: what is taken in by the second is never stricter than what is sent.
pub fn levels(db: &Database, candidates: &[&str]) -> (String, String) {
    let source = lock_source(db);
    #[cfg(test)]
    after_lock_read();
    let mut own: &'static str = API_OK;
    for c in candidates {
        own = stricter(own, c);
    }
    let sent = if source.is_some() { LOCAL_ONLY } else { own };
    let kept = if matches!(source, Some("env" | "setting")) { LOCAL_ONLY } else { own };
    (sent.to_string(), kept.to_string())
}

#[cfg(test)]
thread_local! {
    static AFTER_LOCK_READ: std::cell::RefCell<Option<Box<dyn Fn()>>> = Default::default();
}

/// Run `hook` after each reading of the lock for a level, on this thread.
#[cfg(test)]
pub(crate) fn set_test_after_lock_read(hook: Option<Box<dyn Fn()>>) {
    AFTER_LOCK_READ.set(hook);
}

#[cfg(test)]
fn after_lock_read() {
    AFTER_LOCK_READ.with_borrow(|hook| {
        if let Some(hook) = hook {
            hook();
        }
    });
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
        // What a queued message keeps is `chat_queue`'s note length.
        let ipv6 = "http://[fd00:1234:5678:9abc:def0:1234:5678:9abc]:11434/v1";
        let name = "http://the-computer-in-the-back-office:11434/v1";
        for class in ["local_only", "fleet", "self_hosted"] {
            for to in [Destination::ThisComputer, Destination::LocalNetwork, Destination::Internet] {
                for provider in ["ollama", "openai_compat", "azure_foundry", "claude"] {
                    for endpoint in [None, Some(ipv6), Some(name)] {
                        let text = refused(class, to, provider, endpoint).to_string();
                        assert!(text.chars().count() < 450, "{} {text}", text.chars().count());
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
                assert!(text.starts_with("Airplane Mode is on, so messages only go to models on this computer. Turn it off in Settings → Airplane Mode to send this. "), "{text}");
                assert!(!text.contains("Local Only") && !text.contains("allow your own"), "{text}");
                // What a queued message keeps.
                assert!(text.chars().count() <= 600, "{}: {text}", text.chars().count());
            }
        }
        // The chat's own level is kept where only Airplane Mode holds.
        let own = || Some(lan().of(Of::Chat));
        assert!(explain(&db, lan(), own()).to_string().starts_with("This chat is set to Local Only, so "));

        set(&db, LOCK_SETTING_KEY, true);
        for text in [named(&db, lan()).to_string(), explain(&db, lan(), own()).to_string()] {
            assert!(text.starts_with("Local Only is on, so messages only go to models on this computer. Turn it off in Settings → Privacy → Local Only lock (on a phone: Home, the privacy button) to send this. ") && text.contains("Airplane Mode is on as well: turn it off"), "{text}");
        }
    }

    /// A switch turned off between a refusal and its words does not leave the
    /// widest level named as the reason.
    #[test]
    fn a_switch_turned_off_before_the_words_does_not_blame_the_level() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        if env_lock_on() {
            return;
        }
        for text in [sentence(cause(&db, Of::Chat, API_OK, false), "nothing was sent", "send this"), ask_owner(cause(&db, Of::Chat, API_OK, false), "nothing was sent", "send this")] {
            assert_eq!(text, "A privacy switch was on when this was checked, so nothing was sent. Try again to send this.");
        }
    }

    /// Airplane Mode turned off between the two looks of `held_by` does not
    /// read as "no switch holds".
    #[test]
    fn a_switch_turned_between_two_readings_frees_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("p.db")).unwrap();
        if env_lock_on() {
            return;
        }
        for local_goes_on in [true, false] {
            set(&db, AIRPLANE_SETTING_KEY, true);
            set(&db, LOCK_SETTING_KEY, false);
            let other = Database::open(&dir.path().join("p.db")).unwrap();
            set_test_after_lock_read(Some(Box::new(move || {
                set(&other, LOCK_SETTING_KEY, local_goes_on);
                set(&other, AIRPLANE_SETTING_KEY, false);
            })));
            let held = held_by(&db);
            set_test_after_lock_read(None);
            assert!(held.is_some(), "Local Only goes on: {local_goes_on}");
        }
    }

    /// Files besides this one may say the two names, but not refuse with a
    /// sentence of their own: what is listed here refuses nothing.
    #[test]
    fn no_other_file_has_its_own_refusal_sentence() {
        const NOT_REFUSALS: [&str; 12] = [
            // Words written to the audit log.
            "\"Airplane Mode\",",
            "=> \"Airplane Mode\"",
            "_ => \"Local Only\"",
            "(\"Local Only\", ",
            "(\"Airplane Mode\", ",
            "reason == \"Airplane Mode\"",
            // What something is, or was.
            "so Local Only blocks it.",
            "while Local Only was on",
            "gate_privacy",
            "Audit outcome denied",
            "A Local Only chat was pointed",
            "respect workspace and Local Only boundaries",
        ];
        const ALSO: [&str; 3] = [
            "turning off approvals, the sandbox or Local Only",
            "Local Only lock stored in",
            // Pi is not run at all: no switch is why.
            "that enforces Local Only and gives Pi",
        ];
        fn walk(root: &std::path::Path, dir: &std::path::Path, read: &mut usize, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                // Below `src` only: where the code is checked out says nothing.
                let shown = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    walk(root, &path, read, found);
                    continue;
                }
                let name = shown.rsplit('/').next().unwrap();
                if !name.ends_with(".rs") || name == "privacy.rs" || shown.contains("test") {
                    continue;
                }
                *read += 1;
                let source = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                // A file's own tests are at its end.
                let tests = source
                    .match_indices("#[cfg(test)]\nmod ")
                    .find(|(at, found)| source[at + found.len()..].lines().next().is_some_and(|l| l.ends_with('{')));
                let code = &source[..tests.map_or(source.len(), |(at, _)| at)];
                // A text that goes on over lines is read as one line.
                let mut parts = code.split("\\\n");
                let mut joined = parts.next().unwrap_or_default().to_string();
                parts.for_each(|part| joined.push_str(part.trim_start()));
                for line in joined.lines().map(str::trim).filter(|l| !l.starts_with("//")) {
                    let quoted = line.split('"').skip(1).step_by(2).any(|s| s.contains("Local Only") || s.contains("Airplane Mode"));
                    if quoted && !NOT_REFUSALS.iter().chain(&ALSO).any(|ok| line.contains(ok)) {
                        found.push(format!("{shown}: {line}"));
                    }
                }
            }
        }
        let (mut read, mut found) = (0, Vec::new());
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        walk(&src, &src, &mut read, &mut found);
        assert!(read > 100, "only {read} files were read");
        assert!(found.is_empty(), "these should be made by privacy::sentence:\n{}", found.join("\n"));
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
