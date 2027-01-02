//! Can a sandboxed program on this Windows computer open the NUL device and
//! ask the mount point manager for the drive letter of its folder? git needs
//! both. Some Windows versions do not let AppContainers do either, and git
//! then fails with a confusing error (issue #111).
//!
//! The check runs a copy of the gateway (`CHILD_ARG`) inside the same
//! AppContainer and job as any sandboxed command, in a fresh private folder.
//! It changes no device or profile permission. When a device is denied, git
//! is not started; everything else runs in the sandbox as before.
//!
//! "Works", "denied" and "could not check" stay three different answers:
//! only "denied" stops git, and "could not check" is never shown as working.

// Most of this is used only on Windows and by the tests.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use super::LaunchOutput;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// The one argument that makes the gateway act as the check's child.
pub const CHILD_ARG: &str = "__sandbox-device-probe";
const LINE: &str = "HARNESS_DEVICE ";
const NAMES: [&str; 3] = ["nul_read", "nul_write", "mount_point_manager"];
/// How long the check's child (or one checked program) may run before it is
/// killed.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);
/// The whole check, which also copies the gateway and may wait for another
/// sandboxed run to finish changing folder permissions.
const DEADLINE: Duration = Duration::from_secs(180);
/// Output kept from the child; more than this is not a valid answer.
const MAX_CHILD_OUTPUT: usize = 4096;
const ERROR_ACCESS_DENIED: u32 = 5;
/// The check's private folder is this and 32 hex digits.
const FOLDER_PREFIX: &str = "harness-device-check-";
/// The only file the check puts in its folder.
const CHECKER: &str = "harness-device-check.exe";
/// A younger folder may belong to a check that is still running.
const LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);
/// How long a "could not check" answer is used before a git command checks
/// again: after the first check, and after each one that follows.
const FIRST_WAIT: Duration = Duration::from_secs(5 * 60);
const LATER_WAIT: Duration = Duration::from_secs(30 * 60);
/// Checks that git commands may start, the first one included. After these
/// only the owner's "Check again" checks.
const AUTOMATIC_TRIES: u32 = 3;
/// Said when "Check again" could not check and a refusal stays.
const EARLIER_KEPT: &str = "This check could not be done. The earlier answer is kept.";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DeviceState {
    Works,
    /// Windows refused access; `code` is its error number.
    Denied { code: u32 },
    /// No answer, or an error other than "access denied".
    CouldNotCheck { code: Option<u32> },
}

/// What the check found. Holds no paths or free text: it is part of the
/// sandbox tier information every tool result carries.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceCheck {
    pub nul: DeviceState,
    pub mount_point_manager: DeviceState,
}

impl DeviceCheck {
    pub const UNKNOWN: DeviceCheck = DeviceCheck {
        nul: DeviceState::CouldNotCheck { code: None },
        mount_point_manager: DeviceState::CouldNotCheck { code: None },
    };

    /// Why git is not started, if a device it needs is denied.
    pub fn git_refusal(&self) -> Option<String> {
        let mut denied = Vec::new();
        if let DeviceState::Denied { code } = self.nul {
            denied.push(format!("the NUL device (Windows error {})", code));
        }
        if let DeviceState::Denied { code } = self.mount_point_manager {
            denied.push(format!("the mount point manager (Windows error {})", code));
        }
        if denied.is_empty() {
            return None;
        }
        Some(format!(
            "Not run: this Windows computer does not let sandboxed programs open {}. git needs that, so git is not started in the sandbox. Nothing on this computer was changed, and TOOL does not change Windows to make it work. Commands that do not need it still work. The owner can use git in a normal terminal. The owner can check again: Terminal & Sandbox > Sandbox health > Check again.",
            denied.join(" or ")
        ))
    }

    /// An answer that stays: git is refused, or both devices work. Anything
    /// else has a "could not check" in it and no refusal.
    fn is_settled(&self) -> bool {
        self.git_refusal().is_some()
            || (self.nul == DeviceState::Works && self.mount_point_manager == DeviceState::Works)
    }

    /// What the owner can do, as plain sentences. `tries_used_up`: no git
    /// command will check again.
    pub(crate) fn what_to_do(&self, tries_used_up: bool) -> Vec<String> {
        let steps: &[&str] = if self.git_refusal().is_some() {
            &[
                "Windows decides this, not TOOL.",
                "TOOL does not change Windows to make it work, and it never runs a command outside the sandbox instead.",
                "You can still use git in a normal terminal.",
            ]
        } else if self.is_settled() {
            &[]
        } else if tries_used_up {
            &["You can press Check again."]
        } else {
            &["TOOL tries the check again with a later git command. You can also press Check again."]
        };
        steps.iter().map(|s| s.to_string()).collect()
    }

    /// One plain sentence for the owner.
    pub fn summary(&self) -> &'static str {
        if self.git_refusal().is_some() {
            "git does not run in the sandbox on this computer. Other programs that open NUL may fail too."
        } else if self.nul == DeviceState::Works && self.mount_point_manager == DeviceState::Works {
            "The sandbox can use what git needs on this computer."
        } else {
            "The check did not work, so it is not known whether git runs in the sandbox here. git is still tried inside the sandbox."
        }
    }
}

/// git is the one program known to need both devices. Interpreters are not
/// stopped here: they run in the same sandbox either way.
pub fn needs_devices(program: &str) -> bool {
    let name = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    matches!(name.as_str(), "git" | "git.exe")
}

/// Plain-language notice appended to stderr when the Windows AppContainer
/// sandbox prevents git from starting its MSYS helper shell (issue #260).
pub const GIT_SHELL_BLOCKED_NOTICE: &str = "Note: the Windows sandbox prevented git from starting its helper shell (MSYS), so git hooks, ! aliases, and helper scripts did not run. The sandbox was not bypassed.";

fn contains_ascii_icase(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// True when a git command failed because the Windows sandbox blocked its
/// MSYS helper shell (`sh.exe`) from creating its named directory object or
/// exited silently with code 66.
pub(crate) fn is_git_shell_blocked(program: &str, exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> bool {
    let Some(code) = exit_code else {
        return false;
    };
    if !needs_devices(program) || code == 0 {
        return false;
    }
    if contains_ascii_icase(stderr, b"ntcreatedirectoryobject")
        && contains_ascii_icase(stderr, b"msys-2.0")
        && contains_ascii_icase(stderr, b"0xc0000022")
    {
        return true;
    }
    code == 66 && stdout.is_empty() && stderr.is_empty()
}

/// Prepend `GIT_SHELL_BLOCKED_NOTICE` (followed by `\n`) to `stderr` at
/// `insert_at` (typically `0`, or right after `NOT_ENDED_NOTE`) if
/// `is_git_shell_blocked` matches and the notice is not already present.
/// Prepending ensures downstream prefix truncation keeps the notice.
pub(crate) fn prepend_git_shell_notice_bytes(
    program: &str,
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &mut Vec<u8>,
    insert_at: usize,
) {
    if !is_git_shell_blocked(program, exit_code, stdout, stderr) {
        return;
    }
    let notice = GIT_SHELL_BLOCKED_NOTICE.as_bytes();
    if stderr.windows(notice.len()).any(|w| w == notice) {
        return;
    }
    let at = insert_at.min(stderr.len());
    let mut prefix = Vec::with_capacity(notice.len() + 1);
    prefix.extend_from_slice(notice);
    prefix.push(b'\n');
    stderr.splice(at..at, prefix);
}

/// Read the child's answer. Strict: exactly one line per check, nothing
/// repeated or unknown. Anything else is "could not check".
pub(crate) fn parse_child(out: &LaunchOutput) -> DeviceCheck {
    // Under `cargo test` the child is the test binary, which prints its own
    // lines around the answer. The gateway prints nothing else.
    parse_lines(out, cfg!(test))
}

pub(crate) fn parse_lines(out: &LaunchOutput, other_lines_allowed: bool) -> DeviceCheck {
    if out.timed_out || out.cancelled || out.exit_code != Some(0) || out.stdout.len() > MAX_CHILD_OUTPUT {
        return DeviceCheck::UNKNOWN;
    }
    let Ok(text) = std::str::from_utf8(&out.stdout) else { return DeviceCheck::UNKNOWN };
    let mut found: [Option<DeviceState>; 3] = [None; 3];
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(LINE) else {
            if other_lines_allowed {
                continue;
            }
            return DeviceCheck::UNKNOWN;
        };
        let mut words = rest.split(' ');
        let index = words.next().and_then(|n| NAMES.iter().position(|x| *x == n));
        let state = match (words.next(), words.next(), words.next()) {
            (Some("ok"), None, _) => Some(DeviceState::Works),
            (Some("err"), Some(code), None) => code.parse().ok().map(|code| match code {
                ERROR_ACCESS_DENIED => DeviceState::Denied { code },
                _ => DeviceState::CouldNotCheck { code: Some(code) },
            }),
            _ => None,
        };
        match (index, state) {
            (Some(i), Some(s)) if found[i].is_none() => found[i] = Some(s),
            _ => return DeviceCheck::UNKNOWN,
        }
    }
    let [Some(read), Some(write), Some(mount)] = found else { return DeviceCheck::UNKNOWN };
    let nul = match (read, write) {
        (d @ DeviceState::Denied { .. }, _) | (_, d @ DeviceState::Denied { .. }) => d,
        (DeviceState::Works, DeviceState::Works) => DeviceState::Works,
        (u @ DeviceState::CouldNotCheck { .. }, _) | (_, u @ DeviceState::CouldNotCheck { .. }) => u,
    };
    DeviceCheck { nul, mount_point_manager: mount }
}

/// Sets the flag when dropped, which ends the child's whole job.
struct Kill(Arc<AtomicBool>);

impl Drop for Kill {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Run the check through `launch`, which gets the flag that kills the child.
pub(crate) async fn check_devices<F, Fut>(deadline: Duration, launch: F) -> DeviceCheck
where
    F: FnOnce(Arc<AtomicBool>) -> Fut,
    Fut: Future<Output = Result<LaunchOutput, String>>,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let _kill = Kill(cancel.clone());
    #[cfg(test)]
    let started = std::time::Instant::now();
    let launched = tokio::time::timeout(deadline, launch(cancel)).await;
    #[cfg(test)]
    TEST_LAUNCH.with(|t| *t.borrow_mut() = describe_launch(&launched, started.elapsed()));
    match launched {
        Ok(Ok(out)) => parse_child(&out),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "Sandbox device check could not be run");
            DeviceCheck::UNKNOWN
        }
        Err(_) => {
            tracing::warn!("Sandbox device check did not finish in time");
            DeviceCheck::UNKNOWN
        }
    }
}

/// A kept answer.
#[derive(Clone, Copy)]
struct Answer {
    check: DeviceCheck,
    found_at: Instant,
    /// Checks so far that count towards `AUTOMATIC_TRIES`. The owner's
    /// "Check again" starts the count over, as a first check does.
    tries: u32,
    /// The last "Check again" could not check, so this is the answer from
    /// before it.
    earlier_kept: bool,
}

impl Answer {
    fn tries_used_up(&self) -> bool {
        !self.check.is_settled() && self.tries >= AUTOMATIC_TRIES
    }

    /// Whether a git command goes by this answer instead of checking again.
    fn is_usable(&self, now: Instant) -> bool {
        let wait = if self.tries <= 1 { FIRST_WAIT } else { LATER_WAIT };
        self.check.is_settled() || self.tries_used_up() || now.duration_since(self.found_at) < wait
    }
}

/// The answer, and when it was found. An answer that says "works" or
/// "denied" stays until the owner checks again; "could not check" is tried
/// again, with a limit. A refusal is not replaced by "could not check".
/// Only one check runs at a time.
pub(crate) struct Gate {
    lock: tokio::sync::Mutex<()>,
    last: RwLock<Option<Answer>>,
    /// Tests only: seconds added to the clock.
    #[cfg(test)]
    skew: std::sync::atomic::AtomicU64,
}

impl Gate {
    pub const fn new() -> Self {
        Self {
            lock: tokio::sync::Mutex::const_new(()),
            last: RwLock::new(None),
            #[cfg(test)]
            skew: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn now(&self) -> Instant {
        let now = Instant::now();
        #[cfg(test)]
        let now = now + Duration::from_secs(self.skew.load(Ordering::SeqCst));
        now
    }

    /// Tests only: let time pass for this gate.
    #[cfg(test)]
    pub(crate) fn advance(&self, by: Duration) {
        self.skew.fetch_add(by.as_secs(), Ordering::SeqCst);
    }

    fn kept(&self) -> Option<Answer> {
        *self.last.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn last(&self) -> Option<DeviceCheck> {
        self.kept().map(|a| a.check)
    }

    /// The kept answer while it is usable, or the result of running the
    /// check now. `again` runs it even then.
    pub async fn check<F, Fut>(&self, again: bool, deadline: Duration, launch: F) -> DeviceCheck
    where
        F: FnOnce(Arc<AtomicBool>) -> Fut,
        Fut: Future<Output = Result<LaunchOutput, String>>,
    {
        let _one = self.lock.lock().await;
        let kept = self.kept();
        if let Some(a) = kept {
            if !again && a.is_usable(self.now()) {
                return a.check;
            }
        }
        let found = check_devices(deadline, launch).await;
        let tries = match kept {
            Some(a) if !again => a.tries + 1,
            _ => 1,
        };
        // Only "Check again" gets here with a refusal already kept.
        let earlier = kept.filter(|a| a.check.git_refusal().is_some() && !found.is_settled());
        let check = earlier.map_or(found, |a| a.check);
        let answer = Answer { check, found_at: self.now(), tries, earlier_kept: earlier.is_some() };
        *self.last.write().unwrap_or_else(|e| e.into_inner()) = Some(answer);
        check
    }

    /// Why `program` must not be started, if it must not. The check runs
    /// only for programs that need the devices.
    pub async fn refusal<F, Fut>(&self, program: &str, deadline: Duration, launch: F) -> Option<String>
    where
        F: FnOnce(Arc<AtomicBool>) -> Fut,
        Fut: Future<Output = Result<LaunchOutput, String>>,
    {
        if !needs_devices(program) {
            return None;
        }
        self.check(false, deadline, launch).await.git_refusal()
    }

    /// What to return instead of starting `program`, or `None` to start it.
    /// A Stop (`cancel`) ends the wait, not the check: the check runs in its
    /// own task, so its real answer is kept for everyone else.
    pub async fn before_run<F, Fut>(
        &'static self,
        program: &str,
        cancel: &AtomicBool,
        deadline: Duration,
        launch: F,
    ) -> Option<Result<LaunchOutput, String>>
    where
        F: FnOnce(Arc<AtomicBool>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<LaunchOutput, String>> + Send + 'static,
    {
        let mut why = None;
        if needs_devices(program) && !cancel.load(Ordering::SeqCst) {
            let program = program.to_string();
            let check = tokio::spawn(async move { self.refusal(&program, deadline, launch).await });
            tokio::select! {
                answer = check => why = answer.unwrap_or_else(|_| Some("Not run: the sandbox device check failed.".into())),
                _ = stopped(cancel) => {}
            }
        }
        stopped_or_refused(cancel, why)
    }
}

async fn stopped(cancel: &AtomicBool) {
    while !cancel.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The last look before a start: a Stop wins over a refusal.
fn stopped_or_refused(cancel: &AtomicBool, why: Option<String>) -> Option<Result<LaunchOutput, String>> {
    if cancel.load(Ordering::SeqCst) {
        let nothing = LaunchOutput { exit_code: None, stdout: Vec::new(), stderr: Vec::new(), timed_out: false, cancelled: true, tool_lines: Vec::new() };
        return Some(Ok(nothing));
    }
    why.map(Err)
}

static GATE: Gate = Gate::new();

#[cfg(test)]
thread_local! {
    /// Tests only: the answer this thread's runs see instead of a real one.
    pub(crate) static TEST_CHECK: std::cell::RefCell<Option<DeviceCheck>> = const { std::cell::RefCell::new(None) };
    /// Tests only: the gate this thread's runs wait on.
    static TEST_GATE: std::cell::Cell<Option<&'static Gate>> = const { std::cell::Cell::new(None) };
    /// Tests only: how this thread's last check launch ended.
    pub(crate) static TEST_LAUNCH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// For a failing test: how the child ended, without its output or any path.
#[cfg(test)]
fn describe_launch(
    launched: &Result<Result<LaunchOutput, String>, tokio::time::error::Elapsed>,
    took: Duration,
) -> String {
    let how = match launched {
        Ok(Ok(o)) => format!(
            "exit code {:?}, timed out {}, cancelled {}, {} bytes of output, {} of errors",
            o.exit_code, o.timed_out, o.cancelled, o.stdout.len(), o.stderr.len()
        ),
        Ok(Err(e)) => {
            // The paths these errors name hold the user name.
            let mut e = e.clone();
            for name in ["TEMP", "LOCALAPPDATA", "USERPROFILE", "USERNAME"] {
                if let Ok(v) = std::env::var(name) {
                    if !v.is_empty() {
                        e = e.replace(&v, name);
                    }
                }
            }
            format!("not launched: {}", e)
        }
        Err(_) => "no result before the whole check's time limit".into(),
    };
    format!("{} after {} ms", how, took.as_millis())
}

/// The last answer, without running anything.
pub fn last_check() -> Option<DeviceCheck> {
    GATE.last()
}

/// The gate the owner's status page reads.
fn status_gate() -> &'static Gate {
    #[cfg(test)]
    if let Some(gate) = TEST_GATE.get() {
        return gate;
    }
    &GATE
}

/// Called before a command is started in the AppContainer.
#[cfg(target_os = "windows")]
pub(crate) async fn before_run(program: &str, cancel: &AtomicBool) -> Option<Result<LaunchOutput, String>> {
    #[cfg(test)]
    {
        if let Some(c) = TEST_CHECK.with(|t| *t.borrow()) {
            return stopped_or_refused(cancel, needs_devices(program).then(|| c.git_refusal()).flatten());
        }
        if let Some(gate) = TEST_GATE.get() {
            let launch = |_| async { Err("the test gate has no launcher".to_string()) };
            return gate.before_run(program, cancel, DEADLINE, launch).await;
        }
    }
    GATE.before_run(program, cancel, DEADLINE, real::probe).await
}

fn new_folder_name() -> String {
    format!("{}{}", FOLDER_PREFIX, uuid::Uuid::new_v4().simple())
}

pub(crate) fn is_check_folder_name(name: &str) -> bool {
    name.strip_prefix(FOLDER_PREFIX).is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Open `dir` itself, never what a link or junction points to. While the
/// handle is open the folder cannot be renamed or replaced.
#[cfg(target_os = "windows")]
fn open_folder(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
}

#[cfg(unix)]
fn open_folder(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY).open(dir)
}

fn is_real_folder(meta: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    meta.is_dir()
}

/// Remove one leftover folder if it is old and holds only the checker.
/// `Ok(false)`: left as it was.
fn remove_leftover(dir: &Path, now: SystemTime) -> std::io::Result<bool> {
    let held = open_folder(dir)?;
    let meta = held.metadata()?;
    if !is_real_folder(&meta) {
        return Ok(false);
    }
    if !now.duration_since(meta.modified()?).is_ok_and(|age| age > LEFTOVER_AGE) {
        return Ok(false);
    }
    let mut has_checker = false;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() != CHECKER || !entry.file_type()?.is_file() {
            return Ok(false);
        }
        has_checker = true;
    }
    if has_checker {
        std::fs::remove_file(dir.join(CHECKER))?;
    }
    drop(held);
    // Removes an empty folder only, and never follows a link.
    std::fs::remove_dir(dir)?;
    Ok(true)
}

/// Remove check folders a stopped gateway left directly in `temp`. Returns
/// how many were removed.
pub(crate) fn remove_leftovers(temp: &Path, now: SystemTime) -> usize {
    let entries = match std::fs::read_dir(temp) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(error = %e, "Could not look for old sandbox check folders");
            return 0;
        }
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| is_check_folder_name(n)) else { continue };
        // Only the folder's name is logged: its path holds the user name.
        match remove_leftover(&entry.path(), now) {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(folder = name, error = %e, "Left an old sandbox check folder in place"),
        }
    }
    removed
}

/// At start-up. Only Windows makes these folders.
pub fn remove_leftovers_in_background() {
    #[cfg(target_os = "windows")]
    {
        let started = std::thread::Builder::new().spawn(|| {
            let removed = remove_leftovers(&std::env::temp_dir(), SystemTime::now());
            if removed > 0 {
                tracing::info!(removed, "Removed old sandbox check folders");
            }
        });
        if let Err(e) = started {
            tracing::warn!(error = %e, "Could not start removing old sandbox check folders");
        }
    }
}

/// True for exactly `<gateway> __sandbox-device-probe`.
pub(crate) fn is_child_request<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> bool {
    let mut args = args.into_iter().skip(1);
    args.next().is_some_and(|a| a == CHILD_ARG) && args.next().is_none()
}

/// First statement of `main`. On Windows, when the gateway was started as
/// the check's child, open the two devices, print the result and end the
/// process. It reads no settings and writes no files. Elsewhere: nothing.
pub fn run_child_if_requested() {
    #[cfg(target_os = "windows")]
    if is_child_request(std::env::args_os()) {
        print_device_lines();
        std::process::exit(0);
    }
}

#[cfg(target_os = "windows")]
fn print_device_lines() {
    fn show<T>(name: &str, r: std::io::Result<T>) {
        match r {
            Ok(_) => println!("{}{} ok", LINE, name),
            Err(e) => println!("{}{} err {}", LINE, name, e.raw_os_error().unwrap_or(0)),
        }
    }
    show(NAMES[0], std::fs::OpenOptions::new().read(true).open("NUL"));
    show(NAMES[1], std::fs::OpenOptions::new().write(true).open("NUL"));
    // `canonicalize` asks Windows for the folder's final path by drive
    // letter, the lookup that goes through the mount point manager and that
    // git makes for its working folder.
    show(NAMES[2], std::fs::canonicalize("."));
}

/// Whether one program can start inside the sandbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProgramCheck {
    pub name: String,
    /// "works", "cannot_start", "not_found", "not_run" or "could_not_check".
    pub state: String,
    /// The version, or why not. Bounded; shown as plain text to the owner.
    pub detail: String,
}

/// The owner's view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceReport {
    /// False where this check is not needed (macOS, Linux).
    pub applies: bool,
    pub devices: Option<DeviceCheck>,
    pub message: String,
    /// What the owner can do about the message; empty when nothing is needed.
    pub what_to_do: Vec<String>,
    /// Filled by "Check again".
    pub programs: Vec<ProgramCheck>,
}

fn report(devices: Option<DeviceCheck>, tries_used_up: bool, programs: Vec<ProgramCheck>) -> DeviceReport {
    let applies = cfg!(target_os = "windows");
    let message = match (applies, &devices) {
        (false, _) => "This check is not needed on this system.",
        (true, None) => "Not checked yet. It is checked before the first git command in the sandbox.",
        (true, Some(c)) => c.summary(),
    };
    let devices = devices.filter(|_| applies);
    let what_to_do = devices.map(|c| c.what_to_do(tries_used_up)).unwrap_or_default();
    DeviceReport { applies, devices, message: message.into(), what_to_do, programs }
}

/// The report on what `gate` holds. Runs nothing.
fn gate_report(gate: &Gate, programs: Vec<ProgramCheck>) -> DeviceReport {
    let kept = gate.kept();
    let tries_used_up = kept.is_some_and(|a| a.tries_used_up());
    let mut shown = report(kept.map(|a| a.check), tries_used_up, programs);
    if shown.applies && kept.is_some_and(|a| a.earlier_kept) {
        shown.message = format!("{} {}", EARLIER_KEPT, shown.message);
    }
    shown
}

const PROGRAM_OK: &str = "HARNESS_PROGRAM_OK";

/// Turn one program's sandbox run into a row. `git` reports its version.
pub(crate) fn program_row(name: &str, ran: Result<LaunchOutput, String>) -> ProgramCheck {
    let bounded = |s: &str| super::redact_persisted(s.trim()).chars().take(300).collect::<String>();
    let (state, detail) = match ran {
        Err(e) if e.contains("was not found on PATH") => ("not_found", String::new()),
        Err(e) => ("cannot_start", bounded(&e)),
        Ok(o) if o.timed_out || o.cancelled => ("could_not_check", "It did not finish in time.".into()),
        Ok(o) => {
            let out = String::from_utf8_lossy(&o.stdout);
            let line = out.lines().next().unwrap_or("").trim();
            let ok = if name == "git" { line.starts_with("git version ") } else { line == PROGRAM_OK };
            if o.exit_code == Some(0) && ok {
                ("works", if name == "git" { bounded(line) } else { String::new() })
            } else {
                let code = o.exit_code.map(|c| format!("exit code {}", c)).unwrap_or_else(|| "no exit code".into());
                ("cannot_start", bounded(&format!("{}. {}", code, String::from_utf8_lossy(&o.stderr))))
            }
        }
    };
    ProgramCheck { name: name.into(), state: state.into(), detail }
}

#[cfg(target_os = "windows")]
mod real {
    use super::*;
    use crate::sandbox::{appcontainer_journal_dir, launch_in_appcontainer_opts, win_appcontainer, RunOptions, SandboxMode};
    use std::path::{Path, PathBuf};

    /// A new folder only this check uses, removed when dropped.
    struct Private(PathBuf);

    impl Private {
        fn new() -> Result<Self, String> {
            let dir = std::env::temp_dir().join(new_folder_name());
            std::fs::create_dir(&dir).map_err(|e| format!("could not create the check folder: {}", e))?;
            Ok(Self(dir))
        }
    }

    impl Drop for Private {
        fn drop(&mut self) {
            if let Err(e) = std::fs::remove_dir_all(&self.0) {
                tracing::warn!(error = %e, "Could not remove the sandbox check folder");
            }
        }
    }

    /// The launch every sandboxed command uses, read-only, in `dir`.
    fn launch(dir: &Path, parts: &[&str], cancel: Arc<AtomicBool>) -> Result<LaunchOutput, String> {
        let mut opts = RunOptions::new(CHILD_DEADLINE);
        opts.cancel = cancel;
        opts.max_output = MAX_CHILD_OUTPUT;
        let name = win_appcontainer::new_run_name();
        launch_in_appcontainer_opts(&appcontainer_journal_dir(), &name, &SandboxMode::ReadOnly, dir, parts, &opts)
    }

    #[cfg(not(test))]
    fn child_args() -> &'static [&'static str] {
        &[CHILD_ARG]
    }

    /// The test binary has its own `main`; its ignored test is the child.
    #[cfg(test)]
    fn child_args() -> &'static [&'static str] {
        &["sandbox::device_probe::tests::device_child", "--exact", "--ignored", "--nocapture", "--test-threads=1"]
    }

    /// Start a copy of this program as the check's child. The sandbox can
    /// read its own folder, wherever the gateway itself is installed.
    pub(super) async fn probe(cancel: Arc<AtomicBool>) -> Result<LaunchOutput, String> {
        tokio::task::spawn_blocking(move || {
            let dir = Private::new()?;
            let exe = dir.0.join(CHECKER);
            std::env::current_exe()
                .and_then(|me| std::fs::copy(me, &exe))
                .map_err(|e| format!("could not copy the checker: {}", e))?;
            let exe = exe.to_string_lossy().into_owned();
            let mut parts = vec![exe.as_str()];
            parts.extend_from_slice(child_args());
            launch(&dir.0, &parts, cancel)
        })
        .await
        .map_err(|e| format!("check task failed: {}", e))?
    }

    async fn run_program(parts: &'static [&'static str]) -> Result<LaunchOutput, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let _kill = Kill(cancel.clone());
        tokio::task::spawn_blocking(move || {
            let dir = Private::new()?;
            launch(&dir.0, parts, cancel)
        })
        .await
        .map_err(|e| format!("check task failed: {}", e))?
    }

    /// Check the devices again, then whether git and Python start.
    pub(super) async fn full() -> DeviceReport {
        let devices = GATE.check(true, DEADLINE, probe).await;
        let mut programs = Vec::new();
        const PY: &str = "print('HARNESS_PROGRAM_OK')";
        for parts in [
            &["git", "--version"][..],
            &["python", "-I", "-c", PY],
            &["python3", "-I", "-c", PY],
            &["py", "-I", "-c", PY],
        ] {
            let name = parts[0];
            programs.push(if needs_devices(name) && devices.git_refusal().is_some() {
                ProgramCheck { name: name.into(), state: "not_run".into(), detail: String::new() }
            } else {
                program_row(name, run_program(parts).await)
            });
        }
        gate_report(&GATE, programs)
    }
}

async fn status_handler(_owner: crate::principal::OwnerOnly) -> Json<DeviceReport> {
    Json(gate_report(status_gate(), Vec::new()))
}

/// "Check again".
async fn recheck_handler(_owner: crate::principal::OwnerOnly) -> Json<DeviceReport> {
    #[cfg(target_os = "windows")]
    return Json(real::full().await);
    #[cfg(not(target_os = "windows"))]
    Json(report(None, false, Vec::new()))
}

pub(crate) fn path_guard_self_check() -> serde_json::Value {
    use super::srt_policy::is_path_allowed_for_srt;

    const HOSTILE_CASES: &[&str] = &[
        // traversal
        "../etc/passwd",
        "a/../../b",
        // absolute
        "/etc/passwd",
        "\\Windows\\System32",
        // drive / ADS
        "C:\\foo",
        "note.txt:stream",
        // Win32 reserved DOS device stems
        "CON",
        "NUL.txt",
        "COM\u{00B9}",
        "LPT1.log",
        // hidden Unicode
        "a\u{200B}b",
        "\u{202E}txt",
        // control char
        "a\0b",
        // git metadata
        ".git/config",
        "sub/.GIT/hooks/pre-commit",
        // trailing dot / space
        "dir./file",
        "file ",
        // wildcard / quote
        "a*b",
        "\"../secret\"",
    ];
    const BENIGN_CASES: &[&str] = &[
        "src/main.rs",
        "docs/README.md",
        "web/src/App.tsx",
    ];

    let rejected_hostile_cases = HOSTILE_CASES
        .iter()
        .filter(|p| !is_path_allowed_for_srt(p))
        .count();
    let total_hostile_cases = HOSTILE_CASES.len();
    let allowed_benign_cases = BENIGN_CASES
        .iter()
        .filter(|p| is_path_allowed_for_srt(p))
        .count();
    let total_benign_cases = BENIGN_CASES.len();
    let path_guard_ok = rejected_hostile_cases == total_hostile_cases
        && allowed_benign_cases == total_benign_cases;

    serde_json::json!({
        "path_guard_ok": path_guard_ok,
        "rejected_hostile_cases": rejected_hostile_cases,
        "total_hostile_cases": total_hostile_cases,
        "allowed_benign_cases": allowed_benign_cases,
        "total_benign_cases": total_benign_cases,
    })
}

pub(crate) fn parity_for_tier(tier: &super::SandboxTierInfo) -> serde_json::Value {
    use super::srt_policy::{evaluate_parity, ParityCheck, SandboxBackend};
    use super::SandboxTier;

    let backend = match tier.tier {
        SandboxTier::WindowsAppContainer => SandboxBackend::WindowsAppContainer,
        SandboxTier::LinuxBubblewrap => SandboxBackend::LinuxBubblewrap,
        SandboxTier::MacosSeatbelt => SandboxBackend::MacosSeatbelt,
        SandboxTier::PolicyOnlyFallback => SandboxBackend::Unconfined,
    };
    let usable_os = tier.tier != SandboxTier::PolicyOnlyFallback
        && tier.filesystem_confined
        && (tier.tier != SandboxTier::LinuxBubblewrap || tier.verified_on_platform);
    let check = ParityCheck {
        backend,
        underlying_os_confined: usable_os,
        network_isolated: tier.network_isolated && usable_os,
        filesystem_confined: usable_os,
        env_scrubbed: true,
        hooks_blocked: usable_os,
        allow_unconfined_override: false,
    };
    let verdict = evaluate_parity(&check);
    serde_json::json!({
        "tier": tier,
        "check": check,
        "verdict": verdict,
        "note": "Reflects the active OS sandbox parity check for this host. Unconfined overrides are never enabled.",
        "path_guard_self_check": path_guard_self_check(),
    })
}

async fn parity_handler(_owner: crate::principal::OwnerOnly) -> Json<serde_json::Value> {
    Json(parity_for_tier(&super::active_sandbox_tier()))
}

/// Owner only.
pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/sandbox/device-check", get(status_handler).post(recheck_handler))
        .route("/sandbox/parity", get(parity_handler))
}

#[cfg(test)]
#[path = "tests/device_probe.rs"]
mod tests;
