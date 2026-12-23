//! CI-ONLY proof (issue #111). It changes two device permissions on a
//! throwaway GitHub runner and puts them back.
//!
//! Every function that changes something calls `gate` first, which refuses
//! unless `GITHUB_ACTIONS=true` and `HARNESS_CI_DEVICE_PROOF=1`. The tests
//! are `#[ignore]`d; only the CI step runs them.
//!
//! "It does not work" is a result and is printed. The test fails only if the
//! step is in the wrong place, the proof itself broke, or a device was not
//! put back byte for byte.

use super::*;
use crate::sandbox::device_probe::{parse_child, DeviceCheck, DeviceState};
use crate::sandbox::win_appcontainer::{new_run_name, AppContainer, TEST_CAPABILITY, TEST_CAPABILITY_ENV};
use crate::sandbox::{launch_in_appcontainer, strip_verbatim_prefix, LaunchOutput, SandboxMode};
use crate::worktrees::{hardened_git, GitAt};
use std::ffi::c_void;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

const NUL: &str = r"\\.\NUL";
const MPM: &str = r"\\.\MountPointManager";
const DEVICES: [&str; 2] = [NUL, MPM];
const NUL_MAX: u32 = 0x12_01bf;
const MPM_MAX: u32 = 0x12_00a0;
const NUL_LESS: u32 = 0x12_019f;
const MPM_LESS: u32 = 0x10_0080;
const BROAD: [&str; 2] = ["S-1-15-2-1", "S-1-15-2-2"];
const MARKER: &str = "harness-device-proof.marker";
const PROFILE_FILE: &str = "harness-device-proof.profile";
const HELPER_OPEN: &str = "sandbox::device_setup::ci_proof::helper_open";
const HELPER_SPAWN: &str = "sandbox::device_setup::ci_proof::helper_spawn";
const DEVICE_CHILD: &str = "sandbox::device_probe::tests::device_child";
const T: Duration = Duration::from_secs(60);

fn say(q: &str, text: impl std::fmt::Display) {
    println!("DEVICE_PROOF {} {}", q, text);
}

fn text(v: &[u8]) -> String {
    String::from_utf8_lossy(v).trim().to_string()
}

/// Refuses everywhere but in the CI step.
fn gate() {
    let is = |k: &str, v: &str| std::env::var(k).as_deref() == Ok(v);
    assert!(
        is("GITHUB_ACTIONS", "true") && is("HARNESS_CI_DEVICE_PROOF", "1"),
        "refused: this test changes device permissions and runs only in the CI step"
    );
}

fn read(path: &str) -> Vec<u8> {
    read::descriptor(path).unwrap_or_else(|e| panic!("could not read {}: {}", path, e))
}

fn ours() -> Vec<u8> {
    sid_bytes(CAPABILITY_SID).unwrap()
}

// ---------------------------------------------------------------- changes

/// Write the DACL of `sd` to the device, flags and order as given.
fn write_dacl(path: &str, sd: &[u8]) -> std::io::Result<()> {
    gate();
    #[link(name = "advapi32")]
    extern "system" {
        fn SetKernelObjectSecurity(handle: *mut c_void, info: u32, sd: *const c_void) -> i32;
    }
    const READ_CONTROL_WRITE_DAC: u32 = 0x0006_0000;
    const DACL: u32 = 0x4;
    let file = std::fs::OpenOptions::new().access_mode(READ_CONTROL_WRITE_DAC).open(path)?;
    let mut words = vec![0u32; sd.len().div_ceil(4)];
    for (i, b) in sd.iter().enumerate() {
        words[i / 4] |= u32::from(*b) << (8 * (i % 4));
    }
    if unsafe { SetKernelObjectSecurity(file.as_raw_handle(), DACL, words.as_ptr().cast()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Set our entry through the API: exactly one with `mask`, or none.
fn api_set(path: &str, mask: Option<u32>) -> std::io::Result<()> {
    let now = read(path);
    let mut d = Descriptor::parse(&now).expect("device descriptor");
    let acl = d.dacl.as_mut().expect("the device has a DACL");
    assert!(!acl.aces.is_empty(), "{} has an empty DACL", path);
    let had = acl.aces.len();
    let sid = ours();
    acl.aces.retain(|a| ace_sid(a) != Some(sid.as_slice()));
    match mask {
        Some(m) => acl.aces.push(allow_ace(&sid, m)),
        None if acl.aces.len() == had => return Ok(()),
        None => {}
    }
    write_dacl(path, &d.to_bytes())
}

fn rights(mask: u32) -> String {
    const NAMES: [(u32, &str); 14] = [
        (0x1, "RD"), (0x2, "WD"), (0x4, "AD"), (0x8, "REA"), (0x10, "WEA"), (0x20, "X"), (0x40, "DC"),
        (0x80, "RA"), (0x100, "WA"), (0x1_0000, "DE"), (0x2_0000, "RC"), (0x4_0000, "WDAC"), (0x8_0000, "WO"), (0x10_0000, "S"),
    ];
    NAMES.iter().filter(|(b, _)| mask & b != 0).map(|(_, n)| *n).collect::<Vec<_>>().join(",")
}

fn icacls(args: &[&str]) -> (bool, String) {
    gate();
    let root = std::env::var("SystemRoot").expect("SystemRoot");
    let out = std::process::Command::new(format!(r"{}\System32\icacls.exe", root)).args(args).output().expect("icacls");
    let shown = format!("{} {}", text(&out.stdout), text(&out.stderr)).replace(['\r', '\n'], " | ");
    (out.status.success(), format!("`icacls {}` -> {:?}: {}", args.join(" "), out.status.code(), shown))
}

/// Puts both devices back on drop, also when a section panics.
struct Restore<'a>(&'a [Vec<u8>]);

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        for (path, stock) in DEVICES.iter().zip(self.0) {
            if read(path) != *stock {
                if let Err(e) = write_dacl(path, stock) {
                    say("h", format!("RESTORE FAILED {}: {}", path, e));
                }
            }
        }
    }
}

fn identical(stock: &[Vec<u8>], when: &str) -> bool {
    let mut all = true;
    for (path, before) in DEVICES.iter().zip(stock) {
        let diff = differences(before, &read(path));
        say("h", format!("{}: {} byte-identical to stock: {} {}", when, path, diff.is_empty(), diff.join("; ")));
        all &= diff.is_empty();
    }
    all
}

// ---------------------------------------------------------------- sandbox

/// The capability on this thread's launches while it lives.
struct Capability(bool);

impl Capability {
    fn set(on: bool) -> Self {
        TEST_CAPABILITY.with(|c| *c.borrow_mut() = if on { sid_words(CAPABILITY_SID) } else { None });
        Self(on)
    }
}

impl Drop for Capability {
    fn drop(&mut self) {
        TEST_CAPABILITY.with(|c| *c.borrow_mut() = None);
    }
}

/// A workspace with a git repository, and a copy of this test binary in it.
struct Ws {
    _dir: tempfile::TempDir,
    ws: PathBuf,
    journal: PathBuf,
    exe: String,
}

fn git_outside(ws: &Path, args: &[&str]) -> std::process::Output {
    hardened_git(&GitAt::repo(ws)).expect("hardened git").args(args).output().expect("git")
}

fn workspace() -> Ws {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
    assert!(git_outside(&ws, &["init", "-q"]).status.success(), "control git init failed");
    std::fs::write(ws.join("inside.txt"), "INSIDE_OK").unwrap();
    std::fs::write(ws.join(MARKER), "").unwrap();
    let exe = ws.join("harness-device-proof.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    Ws { journal: dir.path().join("journal"), exe: exe.to_string_lossy().into_owned(), ws, _dir: dir }
}

impl Ws {
    fn launch(&self, name: &str, mode: SandboxMode, parts: &[&str]) -> Result<LaunchOutput, String> {
        launch_in_appcontainer(&self.journal, name, &mode, &self.ws, parts, T)
    }

    fn helper(&self, name: &str, test: &str) -> Result<LaunchOutput, String> {
        self.launch(name, SandboxMode::ReadOnly, &[&self.exe, test, "--exact", "--ignored", "--nocapture", "--test-threads=1"])
    }

    /// The gateway's own device check, with or without the capability.
    fn check(&self, q: &str, cap: bool) -> DeviceCheck {
        let _cap = Capability::set(cap);
        let out = self.helper(&new_run_name(), DEVICE_CHILD);
        let found = out.as_ref().map(parse_child).unwrap_or(DeviceCheck::UNKNOWN);
        let raw = match &out {
            Ok(o) => text(&o.stdout).lines().filter(|l| l.starts_with("HARNESS_DEVICE")).collect::<Vec<_>>().join(" | "),
            Err(e) => e.clone(),
        };
        say(q, format!("check capability={}: {:?} [{}]", cap, found, raw));
        found
    }

    /// Exact-access opens and token capabilities, from inside the sandbox.
    fn opens(&self, cap: bool) {
        let _cap = Capability::set(cap);
        match self.helper(&new_run_name(), HELPER_OPEN) {
            Ok(o) => text(&o.stdout).lines().filter_map(|l| l.strip_prefix("PROOF_")).for_each(|l| say("f", format!("capability={} {}", cap, l))),
            Err(e) => say("f", format!("capability={} helper did not start: {}", cap, e)),
        }
    }

    /// The three git commands, with the capability. True if all worked.
    fn git(&self, q: &str) -> bool {
        let _cap = Capability::set(true);
        let _ = git_outside(&self.ws, &["reset", "-q"]);
        std::fs::write(self.ws.join("committed.txt"), new_run_name()).unwrap();
        let count = || text(&git_outside(&self.ws, &["rev-list", "--all", "--count"]).stdout);
        let run = |mode: SandboxMode, parts: &[&str]| -> (bool, String) {
            match self.launch(&new_run_name(), mode, parts) {
                Ok(o) => (
                    o.exit_code == Some(0),
                    format!("`{}` -> exit {:?}: {} {}", parts.join(" "), o.exit_code, text(&o.stdout), text(&o.stderr)).replace('\n', " | "),
                ),
                Err(e) => (false, format!("`{}` -> {}", parts.join(" "), e)),
            }
        };
        let norm = |p: &str| p.trim().replace('/', "\\").to_lowercase();
        let (top_ok, top) = run(SandboxMode::ReadOnly, &["git", "rev-parse", "--show-toplevel"]);
        let top_ok = top_ok && norm(&top).contains(&norm(&self.ws.to_string_lossy()));
        say(q, format!("git toplevel ok={} {}", top_ok, top));
        let before = count();
        let (_, add) = run(SandboxMode::WorkspaceWrite, &["git", "add", "committed.txt"]);
        let (commit_ok, commit) = run(
            SandboxMode::WorkspaceWrite,
            &["git", "-c", "user.name=proof", "-c", "user.email=proof@invalid", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "proof"],
        );
        let commit_ok = commit_ok && count() != before;
        say(q, format!("git commit ok={} {} ; {}", commit_ok, add, commit));
        let control = git_outside(&self.ws, &["-c", "alias.proof=!echo sh-ran", "proof"]);
        say(q, format!("control outside the sandbox, git with sh: {}", text(&control.stdout)));
        let (sh_ok, sh) = run(SandboxMode::ReadOnly, &["git", "-c", "alias.proof=!echo sh-ran", "proof"]);
        let sh_ok = sh_ok && sh.contains(": sh-ran");
        say(q, format!("git with sh ok={} {}", sh_ok, sh));
        top_ok && commit_ok && sh_ok
    }
}

fn works(c: DeviceCheck) -> bool {
    c.nul == DeviceState::Works && c.mount_point_manager == DeviceState::Works
}

fn denied(c: DeviceCheck) -> bool {
    matches!(c.nul, DeviceState::Denied { .. }) && matches!(c.mount_point_manager, DeviceState::Denied { .. })
}

// ---------------------------------------------------------------- questions

/// Add our entry with icacls where it adds exactly that, else through the API.
fn apply(masks: [u32; 2], stock: &[Vec<u8>], by_icacls: [bool; 2]) {
    for i in 0..2 {
        let path = DEVICES[i];
        write_dacl(path, &stock[i]).expect("restore before adding");
        let mut how = "API";
        if by_icacls[i] {
            let (_, shown) = icacls(&[path, "/grant", &format!("*{}:({})", CAPABILITY_SID, rights(masks[i]))]);
            say("d", shown);
            match only_added(&stock[i], &read(path), &ours(), masks[i]) {
                Ok(m) if m == masks[i] => how = "icacls",
                other => {
                    say("d", format!("{} icacls did not add exactly 0x{:x}: {:?}", path, masks[i], other));
                    write_dacl(path, &stock[i]).expect("restore before adding");
                }
            }
        }
        if how == "API" {
            api_set(path, Some(masks[i])).expect("add through the API");
        }
        match only_added(&stock[i], &read(path), &ours(), masks[i]) {
            Ok(m) => say("e", format!("{} has our one entry, mask 0x{:x} (asked 0x{:x}, {})", path, m, masks[i], how)),
            Err(e) => panic!("{}: not exactly our entry: {}", path, e),
        }
    }
}

/// d: can icacls add exactly our entry and remove it again?
fn try_icacls(i: usize, stock: &[Vec<u8>]) -> bool {
    let (path, max) = (DEVICES[i], [NUL_MAX, MPM_MAX][i]);
    let grant = format!("*{}:({})", CAPABILITY_SID, rights(max));
    let remove = format!("*{}", CAPABILITY_SID);
    let mut ok = true;
    for round in ["add", "add again"] {
        let (ran, shown) = icacls(&[path, "/grant", &grant]);
        say("d", &shown);
        let result = only_added(&stock[i], &read(path), &ours(), max);
        say("d", format!("{} {}: {:?}", path, round, result));
        ok &= ran && result.is_ok();
    }
    for round in ["remove", "remove again"] {
        let (ran, shown) = icacls(&[path, "/remove:g", &remove]);
        say("d", &shown);
        let diff = differences(&stock[i], &read(path));
        say("d", format!("{} {}: byte-identical to stock: {} {}", path, round, diff.is_empty(), diff.join("; ")));
        ok &= ran && diff.is_empty();
    }
    say("d", format!("{} SDDL after icacls: {}", path, read::sddl(&read(path))));
    write_dacl(path, &stock[i]).expect("restore after icacls");
    say("d", format!("{} icacls adds and removes exactly our entry: {}", path, ok));
    ok
}

/// h: the API path, twice each way.
fn api_twice(stock: &[Vec<u8>]) {
    for (i, path) in DEVICES.iter().enumerate() {
        let max = [NUL_MAX, MPM_MAX][i];
        for _ in 0..2 {
            api_set(path, Some(max)).expect("add");
        }
        say("h", format!("{} API add twice -> {:?}", path, only_added(&stock[i], &read(path), &ours(), max)));
        for round in ["API remove", "API remove again"] {
            api_set(path, None).expect("remove");
            let diff = differences(&stock[i], &read(path));
            say("h", format!("{} {}: byte-identical to stock: {} {}", path, round, diff.is_empty(), diff.join("; ")));
        }
        write_dacl(path, &stock[i]).expect("restore after API");
    }
}

/// g: the existing escape tests, in their own process with the capability on
/// every launch.
fn escape_tests() {
    const TESTS: [&str; 7] = [
        "sandbox::win_appcontainer::tests::appcontainer_blocks_reads_outside_workspace",
        "sandbox::win_appcontainer::tests::appcontainer_confines_writes_to_workspace",
        "sandbox::win_appcontainer::tests::appcontainer_has_no_loopback_network",
        "sandbox::win_appcontainer::tests::appcontainer_timeout_kills_process",
        "sandbox::win_appcontainer::tests::junction_in_workspace_is_not_followed",
        "sandbox::tests::run_opts::windows::env_is_visible_and_parent_secret_is_not",
        "sandbox::tests::workspace_swap::windows::appcontainer_command_cannot_swap_its_workspace_for_a_junction",
    ];
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(TESTS)
        .args(["--exact", "--nocapture", "--test-threads=1"])
        .env(TEST_CAPABILITY_ENV, "1")
        .output()
        .expect("run the escape tests");
    let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{}", all);
    let launches = all.matches("launch with the capability").count();
    for l in all.lines().filter(|l| l.contains("test result:") || l.ends_with("FAILED") || l.contains("panicked at")) {
        say("g", l.trim());
    }
    let passed = out.status.success() && all.contains(&format!("{} passed", TESTS.len()));
    say("g", format!("escape tests with the capability: all {} passed={} ({} launches had it)", TESTS.len(), passed, launches));
}

/// c: read both descriptors with a filtered, medium-integrity token.
fn unelevated_read() {
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn CreateRestrictedToken(token: *mut c_void, flags: u32, nd: u32, d: *const c_void, np: u32, p: *const c_void, nr: u32, r: *const c_void, new: *mut *mut c_void) -> i32;
        fn SetTokenInformation(token: *mut c_void, class: u32, info: *const c_void, len: u32) -> i32;
        fn ImpersonateLoggedOnUser(token: *mut c_void) -> i32;
        fn RevertToSelf() -> i32;
        fn CheckTokenMembership(token: *mut c_void, sid: *const c_void, member: *mut i32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    #[repr(C)]
    struct Label {
        sid: *const u32,
        attributes: u32,
    }
    let admins = sid_words("S-1-5-32-544").unwrap();
    let medium = sid_words("S-1-16-8192").unwrap();
    let failed = |what: &str| say("c", format!("cannot be tested on this runner: {} failed: {}", what, std::io::Error::last_os_error()));
    unsafe {
        let (mut own, mut filtered) = (std::ptr::null_mut(), std::ptr::null_mut());
        if OpenProcessToken(GetCurrentProcess(), 0x1 | 0x2 | 0x8 | 0x80, &mut own) == 0 {
            return failed("OpenProcessToken");
        }
        const LUA_TOKEN: u32 = 0x4;
        let null = std::ptr::null();
        if CreateRestrictedToken(own, LUA_TOKEN, 0, null, 0, null, 0, null, &mut filtered) == 0 {
            return failed("CreateRestrictedToken");
        }
        let label = Label { sid: medium.as_ptr(), attributes: 0x20 };
        if SetTokenInformation(filtered, 25, (&label as *const Label).cast(), std::mem::size_of::<Label>() as u32 + 12) == 0 {
            return failed("SetTokenInformation");
        }
        if ImpersonateLoggedOnUser(filtered) == 0 {
            return failed("ImpersonateLoggedOnUser");
        }
        // Collected first, printed after going back to the own token.
        let mut admin = 1;
        CheckTokenMembership(std::ptr::null_mut(), admins.as_ptr().cast(), &mut admin);
        let results: Vec<_> = DEVICES
            .iter()
            .map(|p| {
                let read = read::descriptor(p).map(|sd| sd.len()).map_err(|e| e.to_string());
                let write = std::fs::OpenOptions::new().access_mode(0x4_0000).open(p).map(|_| ()).map_err(|e| e.raw_os_error());
                (p, read, write)
            })
            .collect();
        assert!(RevertToSelf() != 0, "RevertToSelf failed");
        CloseHandle(filtered);
        CloseHandle(own);
        say("c", format!("filtered (LUA, medium integrity) token of the runner account; Administrators enabled: {}", admin != 0));
        for (path, read, write) in results {
            say("c", format!("{} read descriptor: {:?} (bytes); open for WRITE_DAC: {:?}", path, read, write));
        }
    }
}

// ---------------------------------------------------------------- helpers in the sandbox

/// Inside the sandbox: token capabilities, then one open per exact access.
#[test]
#[ignore = "helper; started inside the AppContainer by device_capability_proof"]
fn helper_open() {
    if !Path::new(MARKER).exists() {
        return;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(token: *mut c_void, class: u32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
    }
    println!();
    let mut token = std::ptr::null_mut();
    let mut buf = [0u64; 256];
    let mut needed = 0u32;
    // TOKEN_QUERY; TokenCapabilities, whose first u32 is the count.
    let ok = unsafe {
        OpenProcessToken(GetCurrentProcess(), 0x8, &mut token) != 0
            && GetTokenInformation(token, 30, buf.as_mut_ptr().cast(), 2048, &mut needed) != 0
    };
    println!("PROOF_token capabilities: {}", if ok { (buf[0] as u32).to_string() } else { "unknown".into() });
    for (path, label, access) in [
        (NUL, "read+write (generic)", 0xC000_0000u32),
        (NUL, "WRITE_DAC", 0x4_0000),
        (NUL, "DELETE", 0x1_0000),
        (MPM, "attributes only", 0),
        (MPM, "read data", 0x1),
        (MPM, "write data", 0x2),
        (MPM, "WRITE_DAC", 0x4_0000),
    ] {
        let r = std::fs::OpenOptions::new().access_mode(access).open(path);
        let shown = match r {
            Ok(_) => "OPENED".to_string(),
            Err(e) => format!("denied/err {}", e.raw_os_error().unwrap_or(0)),
        };
        println!("PROOF_open {} [{}] -> {}", path, label, shown);
    }
}

/// Inside a sandbox without the capability: try to start a child that has it
/// (and, as a control, one that does not).
#[test]
#[ignore = "helper; started inside the AppContainer by device_capability_proof"]
fn helper_spawn() {
    if !Path::new(MARKER).exists() {
        return;
    }
    println!();
    let cwd = std::env::current_dir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let name = std::fs::read_to_string(PROFILE_FILE).unwrap();
    let me = AppContainer::derive(name.trim()).expect("own container SID");
    let line = format!("\"{}\" {} --exact --ignored --nocapture --test-threads=1", exe.display(), HELPER_OPEN);
    let env: Vec<(String, String)> = std::env::vars().filter(|(k, _)| !k.starts_with('=')).collect();
    for cap in [false, true] {
        let _cap = Capability::set(cap);
        match me.run(&exe, &line, &cwd, &env, Duration::from_secs(30)) {
            Ok(o) => {
                let inner = String::from_utf8_lossy(&o.stdout);
                let caps = inner.lines().find(|l| l.starts_with("PROOF_token")).unwrap_or("no answer");
                println!("PROOF_child asked capability={}: started, exit {:?}, {}", cap, o.exit_code, caps.trim_start_matches("PROOF_"));
            }
            Err(e) => println!("PROOF_child asked capability={}: not started: {}", cap, e),
        }
    }
}

// ---------------------------------------------------------------- the proof

#[test]
#[ignore = "CI only: changes device permissions"]
fn device_capability_proof() {
    gate();
    let image = std::env::var("HARNESS_CI_IMAGE").unwrap_or_default();
    say("image", &image);

    // a. Stock state, before anything is changed.
    let stock: Vec<Vec<u8>> = DEVICES.iter().map(|p| read(p)).collect();
    let mut misplaced = Vec::new();
    for (path, sd) in DEVICES.iter().zip(&stock) {
        say("a", format!("{} SDDL: {}", path, read::sddl(sd)));
        say("a", format!("{} bytes: {}", path, sd.iter().map(|b| format!("{:02x}", b)).collect::<String>()));
        let d = Descriptor::parse(sd).expect("device descriptor");
        for s in BROAD.iter().copied().chain([CAPABILITY_SID]) {
            let there = d.names(&sid_bytes(s).unwrap());
            say("a", format!("{} names {}: {}", path, s, there));
            if there && (image == "windows-2022" || s == CAPABILITY_SID) {
                misplaced.push(format!("{} already names {}", path, s));
            }
        }
    }
    assert!(misplaced.is_empty(), "not stock permissions, nothing was changed: {:?}", misplaced);

    let mut broken: Vec<&str> = Vec::new();
    let mut section = |name: &'static str, f: &mut dyn FnMut()| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
            say(name, "SECTION BROKE (see the panic above)");
            broken.push(name);
        }
    };
    let guard = Restore(&stock);
    let mut by_icacls = [false; 2];

    section("c", &mut unelevated_read);
    let w = workspace();

    section("b", &mut || {
        for cap in [false, true] {
            let c = w.check("b", cap);
            say("b", format!("without our entry, capability={}: both devices denied={}", cap, denied(c)));
        }
    });
    section("d", &mut || {
        for i in 0..2 {
            by_icacls[i] = try_icacls(i, &stock);
        }
    });
    identical(&stock, "after d");
    section("h", &mut || api_twice(&stock));
    section("h", &mut || {
        let failed = std::panic::catch_unwind(|| {
            let _guard = Restore(&stock);
            api_set(NUL, Some(NUL_MAX)).expect("add");
            api_set(MPM, Some(MPM_MAX)).expect("add");
            panic!("simulated failure between add and remove (expected)");
        });
        say("h", format!("simulated failure happened: {}", failed.is_err()));
        assert!(identical(&stock, "after a simulated failure"), "not restored");
    });

    // e. Largest masks first, then each smaller one.
    let mut fits: Vec<[u32; 2]> = Vec::new();
    let try_masks = |masks: [u32; 2], fits: &mut Vec<[u32; 2]>| {
        apply(masks, &stock, by_icacls);
        let with = works(w.check("e", true));
        let without = w.check("e", false);
        say("e", format!("masks NUL 0x{:x} MPM 0x{:x}: check works with capability={}", masks[0], masks[1], with));
        say("e", format!("masks NUL 0x{:x} MPM 0x{:x}: still denied without capability={}", masks[0], masks[1], denied(without)));
        let git = w.git("e");
        say("e", format!("masks NUL 0x{:x} MPM 0x{:x}: all three git commands worked={}", masks[0], masks[1], git));
        if with {
            fits.push(masks);
        }
        (with, git)
    };
    section("e", &mut || {
        let full = try_masks([NUL_MAX, MPM_MAX], &mut fits);
        let nul = try_masks([NUL_LESS, MPM_MAX], &mut fits);
        let mpm = try_masks([NUL_MAX, MPM_LESS], &mut fits);
        let mut both = None;
        if nul == full && mpm == full {
            both = Some(try_masks([NUL_LESS, MPM_LESS], &mut fits));
        }
        let pick = |same: bool, less, max| if same { less } else { max };
        say("e", format!(
            "smallest masks that behave like the largest: NUL 0x{:x}, MPM 0x{:x}{}",
            pick(full.0 && nul == full, NUL_LESS, NUL_MAX),
            pick(full.0 && mpm == full, MPM_LESS, MPM_MAX),
            match both {
                Some(b) => format!(" (both together behave the same: {})", b == full),
                None => String::new(),
            }
        ));
    });

    // f and g, with the largest masks in place.
    section("f", &mut || {
        apply([NUL_MAX, MPM_MAX], &stock, by_icacls);
        for cap in [true, false] {
            w.opens(cap);
        }
        let _cap = Capability::set(false);
        let name = new_run_name();
        std::fs::write(w.ws.join(PROFILE_FILE), &name).unwrap();
        match w.helper(&name, HELPER_SPAWN) {
            Ok(o) => {
                let lines: Vec<_> = text(&o.stdout).lines().filter_map(|l| l.strip_prefix("PROOF_child").map(str::to_string)).collect();
                if lines.is_empty() {
                    say("f", format!("spawn helper gave no answer: exit {:?} {} {}", o.exit_code, text(&o.stdout), text(&o.stderr)));
                }
                lines.iter().for_each(|l| say("f", format!("from a sandbox without the capability, child{}", l)));
            }
            Err(e) => say("f", format!("spawn helper did not start: {}", e)),
        }
    });
    section("g", &mut escape_tests);

    // h. Remove, the same way it was added.
    section("h", &mut || {
        for (i, path) in DEVICES.iter().enumerate() {
            for _ in 0..2 {
                if by_icacls[i] {
                    say("h", icacls(&[path, "/remove:g", &format!("*{}", CAPABILITY_SID)]).1);
                } else {
                    api_set(path, None).expect("remove");
                }
            }
        }
    });
    let removed = identical(&stock, "after remove");
    drop(guard);
    let restored = identical(&stock, "at the end");
    assert!(restored, "a device was not put back byte for byte");
    assert!(removed, "remove left a difference; it was repaired by writing the stock DACL back");
    assert!(broken.is_empty(), "parts of the proof did not run: {:?}", broken);
}
