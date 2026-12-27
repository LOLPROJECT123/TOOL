//! macOS: which requests to the system a sandboxed command may make: of its
//! services and of other programs. Whole kinds of request are refused, and
//! what build tools need is allowed by name, so what nobody listed is refused
//! as well.

/// The rules, in the order they stand in the profile (later rules win).
pub(crate) const RULES: [&str; 15] = [
    "(deny mach-lookup)",
    // The system service that prepares programs for the graphics processor, so
    // a command can use it for calculations.
    "(allow mach-lookup (xpc-service-name \"com.apple.MTLCompilerService\"))",
    // Names of users and groups (git's author, `whoami`, `id`, `~user`), and
    // the notification and log services the C library asks for in nearly
    // every program. A further name is one line here, with its reason.
    concat!(
        "(allow mach-lookup",
        " (global-name \"com.apple.system.opendirectoryd.libinfo\")",
        " (global-name \"com.apple.system.opendirectoryd.membership\")",
        " (global-name \"com.apple.system.notification_center\")",
        " (global-name \"com.apple.system.logger\")",
        " (global-name \"com.apple.logd\"))"
    ),
    "(deny mach-register)",
    "(deny lsopen)",
    "(deny appleevent-send)",
    "(deny job-creation)",
    "(deny user-preference-read user-preference-write)",
    "(deny distributed-notification-post)",
    // Signals: to what the command itself started, so that shells and test
    // runners still end their own children. TOOL's Stop is not a request of
    // the command.
    "(deny signal)",
    "(allow signal (target same-sandbox))",
    // Arguments and environment of other programs; what the command itself
    // started it may still look at.
    "(deny process-info*)",
    "(allow process-info* (target same-sandbox))",
    // By prefix: the name asked for can carry the number of a program.
    "(deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))",
    "(deny mach-priv*)",
];

/// The part of the profile these rules make.
pub(crate) fn rules() -> String {
    RULES.concat()
}

/// A profile with a word this version of macOS does not know runs nothing and
/// does not say why, so the rules are tried once per gateway start. No rule is
/// ever left out for a version that does not know it: nothing is run.
pub(crate) fn known() -> Result<(), String> {
    static KNOWN: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    KNOWN.get_or_init(|| known_with(accepted)).clone()
}

fn known_with(probe: impl FnOnce(&str) -> bool) -> Result<(), String> {
    if probe(&format!("(version 1)(allow default){}", rules())) {
        Ok(())
    } else {
        Err(super::git_map::refused("this version of macOS does not accept a sandbox rule TOOL needs for it"))
    }
}

/// Whether the system runs a program under `profile`.
fn accepted(profile: &str) -> bool {
    std::process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", profile, "/usr/bin/true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
#[path = "tests/mac_services.rs"]
mod tests;
