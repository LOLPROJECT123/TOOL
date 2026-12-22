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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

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
            "Not run: this Windows computer does not let sandboxed programs open {}. git needs that, so git is not started in the sandbox. Nothing on this computer was changed. Commands that do not need it still work.",
            denied.join(" or ")
        ))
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
    match tokio::time::timeout(deadline, launch(cancel)).await {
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

/// The answer, kept for the life of the process. Only one check runs at a
/// time.
pub(crate) struct Gate {
    lock: tokio::sync::Mutex<()>,
    last: RwLock<Option<DeviceCheck>>,
}

impl Gate {
    pub const fn new() -> Self {
        Self { lock: tokio::sync::Mutex::const_new(()), last: RwLock::new(None) }
    }

    pub fn last(&self) -> Option<DeviceCheck> {
        *self.last.read().unwrap_or_else(|e| e.into_inner())
    }

    /// The kept answer, or the result of running the check now.
    /// `again` runs it even when there is an answer.
    pub async fn check<F, Fut>(&self, again: bool, deadline: Duration, launch: F) -> DeviceCheck
    where
        F: FnOnce(Arc<AtomicBool>) -> Fut,
        Fut: Future<Output = Result<LaunchOutput, String>>,
    {
        let _one = self.lock.lock().await;
        if !again {
            if let Some(c) = self.last() {
                return c;
            }
        }
        let found = check_devices(deadline, launch).await;
        *self.last.write().unwrap_or_else(|e| e.into_inner()) = Some(found);
        found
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
}

static GATE: Gate = Gate::new();

#[cfg(test)]
thread_local! {
    /// Tests only: the answer this thread's runs see instead of a real one.
    pub(crate) static TEST_CHECK: std::cell::RefCell<Option<DeviceCheck>> = const { std::cell::RefCell::new(None) };
}

/// The last answer, without running anything.
pub fn last_check() -> Option<DeviceCheck> {
    GATE.last()
}

/// Called before a command is started in the AppContainer.
#[cfg(target_os = "windows")]
pub(crate) async fn refuse_run(program: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(c) = TEST_CHECK.with(|t| *t.borrow()) {
        return if needs_devices(program) { c.git_refusal() } else { None };
    }
    GATE.refusal(program, DEADLINE, real::probe).await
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
    /// Filled by "Check again".
    pub programs: Vec<ProgramCheck>,
}

fn report(devices: Option<DeviceCheck>, programs: Vec<ProgramCheck>) -> DeviceReport {
    let applies = cfg!(target_os = "windows");
    let message = match (applies, &devices) {
        (false, _) => "This check is not needed on this system.",
        (true, None) => "Not checked yet. It is checked before the first git command in the sandbox.",
        (true, Some(c)) => c.summary(),
    };
    DeviceReport { applies, devices: devices.filter(|_| applies), message: message.into(), programs }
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
            let dir = std::env::temp_dir().join(format!("harness-device-check-{}", uuid::Uuid::new_v4().simple()));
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
            let exe = dir.0.join("harness-device-check.exe");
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
        report(Some(devices), programs)
    }
}

async fn status_handler(_owner: crate::principal::OwnerOnly) -> Json<DeviceReport> {
    Json(report(last_check(), Vec::new()))
}

/// "Check again".
async fn recheck_handler(_owner: crate::principal::OwnerOnly) -> Json<DeviceReport> {
    #[cfg(target_os = "windows")]
    return Json(real::full().await);
    #[cfg(not(target_os = "windows"))]
    Json(report(None, Vec::new()))
}

/// Owner only.
pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new().route("/sandbox/device-check", get(status_handler).post(recheck_handler))
}

#[cfg(test)]
#[path = "tests/device_probe.rs"]
mod tests;
