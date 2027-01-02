//! The Windows device check (#111). Most cases use an injected launcher and
//! run on every system; the `windows` module launches for real.

use super::*;
use crate::principal::{AgentPrincipal, Cap, DevicePrincipal, OwnerPrincipal, Principal};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use tower::ServiceExt;

/// The check's child when the test binary stands in for the gateway.
#[test]
#[ignore]
fn device_child() {
    // libtest leaves its own line open.
    println!();
    #[cfg(target_os = "windows")]
    print_device_lines();
}

fn out(stdout: &str) -> LaunchOutput {
    LaunchOutput { exit_code: Some(0), stdout: stdout.as_bytes().to_vec(), stderr: Vec::new(), timed_out: false, cancelled: false, tool_lines: Vec::new() }
}

fn lines(read: &str, write: &str, mount: &str) -> String {
    format!(
        "HARNESS_DEVICE nul_read {read}\nHARNESS_DEVICE nul_write {write}\nHARNESS_DEVICE mount_point_manager {mount}\n"
    )
}

const WORKS: DeviceCheck = DeviceCheck { nul: DeviceState::Works, mount_point_manager: DeviceState::Works };
const NUL_DENIED: DeviceCheck =
    DeviceCheck { nul: DeviceState::Denied { code: 5 }, mount_point_manager: DeviceState::Works };

#[test]
fn child_answers_are_read_as_works_denied_or_could_not_check() {
    let read = |s: &str| parse_lines(&out(s), false);
    assert_eq!(read(&lines("ok", "ok", "ok")), WORKS);
    assert_eq!(read(&lines("ok", "err 5", "ok")), NUL_DENIED);
    assert_eq!(read(&lines("err 5", "ok", "ok")), NUL_DENIED);
    assert_eq!(read(&lines("ok", "ok", "err 5")).mount_point_manager, DeviceState::Denied { code: 5 });
    // An error that is not "access denied" says nothing about permission.
    assert_eq!(read(&lines("err 2", "ok", "ok")).nul, DeviceState::CouldNotCheck { code: Some(2) });
}

#[test]
fn anything_unexpected_from_the_child_is_could_not_check() {
    let good = lines("ok", "ok", "ok");
    for bad in [
        String::new(),
        "HARNESS_DEVICE nul_read ok\n".into(),
        format!("{good}HARNESS_DEVICE nul_read ok\n"),
        format!("{good}HARNESS_DEVICE other ok\n"),
        format!("{good}something else\n"),
        lines("ok please", "ok", "ok"),
        lines("err", "ok", "ok"),
        lines("err x", "ok", "ok"),
        format!("{good}{}", "x".repeat(MAX_CHILD_OUTPUT)),
    ] {
        assert_eq!(parse_lines(&out(&bad), false), DeviceCheck::UNKNOWN, "{bad}");
    }
    let mut failed = out(&good);
    failed.exit_code = Some(1);
    assert_eq!(parse_lines(&failed, false), DeviceCheck::UNKNOWN);
    let mut late = out(&good);
    late.timed_out = true;
    assert_eq!(parse_lines(&late, false), DeviceCheck::UNKNOWN);
}

#[tokio::test]
async fn launch_error_is_could_not_check() {
    let got = check_devices(Duration::from_secs(5), |_| async { Err("no".to_string()) }).await;
    assert_eq!(got, DeviceCheck::UNKNOWN);
}

#[tokio::test]
async fn a_child_that_hangs_is_killed_at_the_deadline() {
    let flag = Arc::new(std::sync::Mutex::new(None));
    let seen = flag.clone();
    let check = check_devices(Duration::from_millis(50), move |cancel| {
        *seen.lock().unwrap() = Some(cancel);
        std::future::pending::<Result<LaunchOutput, String>>()
    });
    // The outer limit only makes a missing deadline fail instead of hang.
    let got = tokio::time::timeout(Duration::from_secs(10), check).await.expect("the check has no deadline");
    assert_eq!(got, DeviceCheck::UNKNOWN);
    assert!(flag.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst), "the child was not told to stop");
}

#[tokio::test]
async fn the_answer_is_kept_and_parallel_calls_check_once() {
    let gate = Gate::new();
    let runs = AtomicUsize::new(0);
    let launch = |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok(out(&lines("ok", "ok", "ok")))
        }
    };
    let t = Duration::from_secs(5);
    assert_eq!(gate.last(), None);
    let (a, b, c) = tokio::join!(
        gate.check(false, t, launch),
        gate.check(false, t, launch),
        gate.check(false, t, launch)
    );
    assert_eq!((a, b, c), (WORKS, WORKS, WORKS));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(gate.last(), Some(WORKS));
    // "Check again" runs it again and replaces the answer.
    let got = gate.check(true, t, |_| async { Ok(out(&lines("err 5", "err 5", "ok"))) }).await;
    assert_eq!(got, NUL_DENIED);
    assert_eq!(gate.last(), Some(NUL_DENIED));
}

#[tokio::test]
async fn only_git_is_refused_and_only_when_denied() {
    let t = Duration::from_secs(5);
    let denied = Gate::new();
    let launch = |_| async { Ok(out(&lines("err 5", "err 5", "ok"))) };
    for git in ["git", "GIT.EXE", r"C:\Program Files\Git\cmd\git.exe"] {
        let why = denied.refusal(git, t, launch).await.expect(git);
        assert!(why.contains("NUL device (Windows error 5)"), "{why}");
        assert!(why.contains("Nothing on this computer was changed"), "{why}");
    }
    for other in ["python", "python3", "py", "node", "echo"] {
        assert_eq!(denied.refusal(other, t, launch).await, None, "{other}");
    }
    let unknown = Gate::new();
    assert_eq!(unknown.refusal("git", t, |_| async { Err("no".to_string()) }).await, None);
    // Programs that need no device do not start a check at all.
    let idle = Gate::new();
    assert_eq!(idle.refusal("python", t, launch).await, None);
    assert_eq!(idle.last(), None);
}

#[test]
fn could_not_check_is_never_shown_as_working() {
    let unknown = DeviceCheck::UNKNOWN;
    assert_ne!(unknown.summary(), WORKS.summary());
    assert!(unknown.summary().contains("not known"), "{}", unknown.summary());
    let half = DeviceCheck { nul: DeviceState::Works, ..DeviceCheck::UNKNOWN };
    assert!(half.summary().contains("not known"), "{}", half.summary());
    let json = serde_json::to_value(unknown).unwrap();
    assert_eq!(json["nul"]["state"], "could_not_check");
    assert_eq!(json["mount_point_manager"]["state"], "could_not_check");
    assert!(NUL_DENIED.summary().contains("may fail"), "{}", NUL_DENIED.summary());
}

#[test]
fn programs_are_reported_from_what_happened() {
    let row = |name: &str, r: Result<LaunchOutput, String>| program_row(name, r);
    let git = row("git", Ok(out("git version 2.56.1.windows.2\n")));
    assert_eq!((git.state.as_str(), git.detail.as_str()), ("works", "git version 2.56.1.windows.2"));
    assert_eq!(row("python", Ok(out("HARNESS_PROGRAM_OK\r\n"))).state, "works");
    assert_eq!(row("python", Ok(out(""))).state, "cannot_start");
    let mut failed = out("HARNESS_PROGRAM_OK");
    failed.exit_code = Some(101);
    assert_eq!(row("py", Ok(failed)).state, "cannot_start");
    assert_eq!(row("py", Err("Not run: program 'py' was not found on PATH (…)".into())).state, "not_found");
    let long = row("py", Err("x".repeat(5000)));
    assert_eq!((long.state.as_str(), long.detail.len()), ("cannot_start", 300));
    let mut late = out("");
    late.timed_out = true;
    assert_eq!(row("py", Ok(late)).state, "could_not_check");
}

#[test]
fn only_the_exact_single_argument_makes_a_child() {
    let is = |a: &[&str]| is_child_request(a.iter().map(std::ffi::OsString::from));
    assert!(is(&["harnessd", CHILD_ARG]));
    for no in [&["harnessd"][..], &["harnessd", "pair"], &["harnessd", CHILD_ARG, "x"], &["harnessd", "x", CHILD_ARG], &[CHILD_ARG]] {
        assert!(!is(no), "{no:?}");
    }
}

fn agent() -> AgentPrincipal {
    AgentPrincipal {
        id: "p1".into(),
        agent_id: "coder".into(),
        session_id: "s1".into(),
        caps: vec![Cap::ToolsCall, Cap::SandboxExec],
        max_sandbox_mode: crate::sandbox::SandboxMode::WorkspaceWrite,
        expires_at: i64::MAX,
        lineage: Default::default(),
    }
}

async fn status_of(who: Principal, method: &str) -> StatusCode {
    let app: Router = routes().layer(axum::Extension(who));
    let req = Request::builder().method(method).uri("/sandbox/device-check").body(Body::empty()).unwrap();
    app.oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn agents_helpers_and_phones_are_refused() {
    let mut helper = agent();
    helper.id = "p2".into();
    helper.agent_id = "sub:0123".into();
    helper.lineage.parent_id = Some("p1".into());
    helper.lineage.ancestors = vec!["p1".into()];
    let phone = DevicePrincipal { id: "d1".into(), name: "phone".into(), scopes: vec![], expires_at: i64::MAX };
    for who in [Principal::Agent(agent()), Principal::Agent(helper), Principal::Device(phone)] {
        for method in ["GET", "POST"] {
            assert_eq!(status_of(who.clone(), method).await, StatusCode::FORBIDDEN, "{method} {who:?}");
        }
    }
    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    assert_eq!(status_of(owner, "GET").await, StatusCode::OK);
    assert!(crate::principal::AGENT_ROUTES.iter().all(|r| !r.path.contains("device-check")));
}

const MINUTE: Duration = Duration::from_secs(60);

/// Ask `gate` the way a git command does, counting the checks it starts in
/// `runs`.
async fn ask(gate: &Gate, runs: &AtomicUsize, answer: &str) -> DeviceCheck {
    let answer = out(answer);
    gate.check(false, Duration::from_secs(5), |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        async move { Ok(answer) }
    })
    .await
}

/// "Check again", counted like `ask`.
async fn ask_again(gate: &Gate, runs: &AtomicUsize, answer: &str) -> DeviceCheck {
    let answer = out(answer);
    gate.check(true, Duration::from_secs(5), |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        async move { Ok(answer) }
    })
    .await
}

fn count(runs: &AtomicUsize) -> usize {
    runs.load(Ordering::SeqCst)
}

fn used_up(gate: &Gate) -> bool {
    gate.kept().is_some_and(|a| a.tries_used_up())
}

#[tokio::test]
async fn check_again_that_cannot_check_keeps_a_refusal() {
    let denied = lines("err 5", "err 5", "ok");
    // No answer at all, and one that knows only part.
    for failed in [String::new(), lines("ok", "ok", "err 2")] {
        let (gate, runs) = (new_gate(), AtomicUsize::new(0));
        ask(gate, &runs, &denied).await;
        assert_eq!(ask_again(gate, &runs, &failed).await, NUL_DENIED);
        assert_eq!(gate.last(), Some(NUL_DENIED));
        assert_eq!(gate.kept().unwrap().tries, 1);
        let shown = read_status(gate).await;
        let said = shown["message"].as_str().unwrap().starts_with(EARLIER_KEPT);
        assert_eq!(said, cfg!(target_os = "windows"), "{shown}");
        // The refusal is still there for git, with no further check.
        assert_eq!(ask(gate, &runs, "").await, NUL_DENIED);
        assert_eq!(count(&runs), 2);
    }
}

#[tokio::test]
async fn check_again_with_an_answer_replaces_a_refusal() {
    let denied = lines("err 5", "err 5", "ok");
    let mount_denied = DeviceCheck { nul: DeviceState::Works, mount_point_manager: DeviceState::Denied { code: 5 } };
    for (answer, found) in [(lines("ok", "ok", "ok"), WORKS), (lines("ok", "ok", "err 5"), mount_denied)] {
        let (gate, runs) = (new_gate(), AtomicUsize::new(0));
        ask(gate, &runs, &denied).await;
        ask_again(gate, &runs, "").await;
        assert_eq!(ask_again(gate, &runs, &answer).await, found);
        assert_eq!(gate.last(), Some(found));
        let shown = read_status(gate).await;
        assert!(!shown["message"].as_str().unwrap().contains(EARLIER_KEPT), "{shown}");
    }
}

#[tokio::test]
async fn could_not_check_is_tried_again_after_a_wait_and_only_three_times() {
    let (gate, runs) = (Gate::new(), AtomicUsize::new(0));
    // No answer from the child: "could not check".
    assert_eq!(ask(&gate, &runs, "").await, DeviceCheck::UNKNOWN);
    gate.advance(4 * MINUTE);
    ask(&gate, &runs, "").await;
    assert_eq!(count(&runs), 1, "checked again before 5 minutes");
    gate.advance(MINUTE);
    ask(&gate, &runs, "").await;
    assert_eq!(count(&runs), 2, "not checked again after 5 minutes");
    gate.advance(29 * MINUTE);
    ask(&gate, &runs, "").await;
    assert_eq!(count(&runs), 2, "checked again before 30 minutes");
    assert!(!used_up(&gate));
    gate.advance(MINUTE);
    ask(&gate, &runs, "").await;
    assert_eq!(count(&runs), 3, "not checked again after 30 minutes");
    assert!(used_up(&gate));
    for _ in 0..3 {
        gate.advance(24 * 60 * MINUTE);
        assert_eq!(ask(&gate, &runs, "").await, DeviceCheck::UNKNOWN);
    }
    assert_eq!(count(&runs), 3, "more than three automatic tries");
}

#[tokio::test]
async fn check_again_starts_the_count_over() {
    let (gate, runs) = (Gate::new(), AtomicUsize::new(0));
    for _ in 0..3 {
        ask(&gate, &runs, "").await;
        gate.advance(30 * MINUTE);
    }
    ask(&gate, &runs, "").await;
    assert_eq!(count(&runs), 3);
    ask_again(&gate, &runs, "").await;
    assert_eq!(count(&runs), 4);
    assert!(!used_up(&gate));
    gate.advance(5 * MINUTE);
    ask(&gate, &runs, "").await;
    assert_eq!(count(&runs), 5, "no automatic try after \"Check again\"");
}

#[tokio::test]
async fn an_answer_found_on_a_later_try_is_kept() {
    for (answer, found) in [(lines("ok", "ok", "ok"), WORKS), (lines("err 5", "err 5", "ok"), NUL_DENIED)] {
        let (gate, runs) = (Gate::new(), AtomicUsize::new(0));
        ask(&gate, &runs, "").await;
        gate.advance(5 * MINUTE);
        assert_eq!(ask(&gate, &runs, &answer).await, found);
        gate.advance(60 * MINUTE);
        assert_eq!(ask(&gate, &runs, "").await, found);
        assert_eq!(count(&runs), 2);
    }
}

#[tokio::test]
async fn works_and_denied_are_kept() {
    // The last one is denied on one device and not known on the other.
    for answer in [lines("ok", "ok", "ok"), lines("err 5", "err 5", "ok"), lines("err 5", "err 5", "err 2")] {
        let (gate, runs) = (Gate::new(), AtomicUsize::new(0));
        let first = ask(&gate, &runs, &answer).await;
        gate.advance(60 * MINUTE);
        assert_eq!(ask(&gate, &runs, "").await, first);
        assert_eq!(count(&runs), 1, "{answer}");
    }
}

#[tokio::test]
async fn parallel_callers_after_the_wait_check_once() {
    let (gate, runs) = (Gate::new(), AtomicUsize::new(0));
    ask(&gate, &runs, "").await;
    gate.advance(5 * MINUTE);
    let launch = |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok(out(""))
        }
    };
    let t = Duration::from_secs(5);
    tokio::join!(gate.check(false, t, launch), gate.check(false, t, launch), gate.check(false, t, launch));
    assert_eq!(count(&runs), 2);
}

#[tokio::test]
async fn a_stop_during_a_later_check_ends_the_wait_and_keeps_the_check() {
    let (gate, runs) = (new_gate(), AtomicUsize::new(0));
    ask(gate, &runs, "").await;
    gate.advance(5 * MINUTE);
    let cancel = Arc::new(AtomicBool::new(false));
    let (release, started, launch) = held_launch(&lines("ok", "ok", "ok"));
    let flag = cancel.clone();
    let first = tokio::spawn(async move { gate.before_run("git", &flag, DEADLINE, launch).await });
    let check_kill = soon(started).await.unwrap();
    let second = tokio::spawn(async move {
        gate.before_run("git", &AtomicBool::new(false), DEADLINE, |_| async { Err("a second check".to_string()) }).await
    });
    cancel.store(true, Ordering::SeqCst);
    assert!(is_stopped(soon(first).await.unwrap()));
    assert!(!check_kill.load(Ordering::SeqCst), "the Stop ended the check");
    assert_eq!(gate.last(), Some(DeviceCheck::UNKNOWN), "a Stop was stored as an answer");
    release.send(()).unwrap();
    assert!(soon(second).await.unwrap().is_none());
    assert_eq!(gate.last(), Some(WORKS));
}

/// The owner's GET, reading `gate`.
async fn read_status(gate: &'static Gate) -> serde_json::Value {
    TEST_GATE.set(Some(gate));
    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    let app: Router = routes().layer(axum::Extension(owner));
    let req = Request::builder().uri("/sandbox/device-check").body(Body::empty()).unwrap();
    let res = app.oneshot(req).await.unwrap();
    TEST_GATE.set(None);
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn reading_the_state_starts_no_check() {
    let gate = new_gate();
    read_status(gate).await;
    assert_eq!(gate.last(), None);
    // Nor when the kept answer is old enough for a git command to check.
    let runs = AtomicUsize::new(0);
    ask(gate, &runs, "").await;
    gate.advance(5 * MINUTE);
    read_status(gate).await;
    ask(gate, &runs, "").await;
    assert_eq!(count(&runs), 2, "reading the state used up the wait");
}

#[tokio::test]
async fn the_state_says_what_the_owner_can_do() {
    let (gate, runs) = (new_gate(), AtomicUsize::new(0));
    ask(gate, &runs, "").await;
    let steps = |v: &serde_json::Value| v["what_to_do"].as_array().expect("a list").clone();
    let now = read_status(gate).await;
    for _ in 0..2 {
        gate.advance(30 * MINUTE);
        ask(gate, &runs, "").await;
    }
    let used_up = read_status(gate).await;
    if cfg!(target_os = "windows") {
        assert_eq!(steps(&now), DeviceCheck::UNKNOWN.what_to_do(false));
        assert_eq!(steps(&used_up), DeviceCheck::UNKNOWN.what_to_do(true));
    } else {
        assert!(steps(&now).is_empty() && steps(&used_up).is_empty());
    }
}

#[test]
fn what_to_do_is_there_only_when_something_is_wrong() {
    let denied = NUL_DENIED.what_to_do(false);
    assert_eq!(denied.len(), 3, "{denied:?}");
    assert!(denied.iter().any(|s| s.contains("normal terminal")), "{denied:?}");
    let unknown = DeviceCheck::UNKNOWN.what_to_do(false);
    assert!(unknown.iter().any(|s| s.contains("later git command") && s.contains("Check again")), "{unknown:?}");
    assert_eq!(DeviceCheck::UNKNOWN.what_to_do(true), ["You can press Check again."]);
    assert!(WORKS.what_to_do(false).is_empty());
    let shown = report(Some(NUL_DENIED), false, Vec::new());
    assert_eq!(shown.what_to_do.is_empty(), !cfg!(target_os = "windows"));
    assert!(report(Some(WORKS), false, Vec::new()).what_to_do.is_empty());
    assert!(report(None, false, Vec::new()).what_to_do.is_empty());
}

#[test]
fn no_text_tells_anybody_to_change_windows() {
    let why = NUL_DENIED.git_refusal().expect("refused");
    for part in ["NUL device (Windows error 5)", "Nothing on this computer was changed", "Check again"] {
        assert!(why.contains(part), "{why}");
    }
    let mut texts = vec![why];
    for check in [WORKS, NUL_DENIED, DeviceCheck::UNKNOWN] {
        texts.push(check.summary().to_string());
        for used_up in [false, true] {
            texts.extend(check.what_to_do(used_up));
            texts.push(report(Some(check), used_up, Vec::new()).message);
        }
    }
    texts.push(report(None, false, Vec::new()).message);
    texts.push(EARLIER_KEPT.to_string());
    for text in texts {
        let lower = text.to_ascii_lowercase();
        for word in ["administrator", "icacls", "setup"] {
            assert!(!lower.contains(word), "{text}");
        }
    }
}

#[cfg(target_os = "windows")]
#[test]
fn a_held_folder_cannot_be_renamed() {
    let temp = tempfile::tempdir().unwrap();
    let dir = leftover(temp.path());
    let other = temp.path().join("moved");
    let held = open_folder(&dir).unwrap();
    assert!(std::fs::rename(&dir, &other).is_err(), "a held folder was renamed");
    assert!(dir.join(CHECKER).exists());
    drop(held);
    std::fs::rename(&dir, &other).unwrap();
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use crate::sandbox::{run_isolated, SandboxMode, SandboxTier};

    /// A real launch in the AppContainer. CI gives it the two devices, so
    /// this says nothing about stock Windows Server.
    #[tokio::test]
    async fn real_check_reports_what_this_computer_allows() {
        if !crate::sandbox::real_sandbox_or_skip("real_check_reports_what_this_computer_allows") {
            return;
        }
        let report = super::super::real::full().await;
        println!("DEVICE_CHECK {}", serde_json::to_string(&report).unwrap());
        let devices = report.devices.expect("a result");
        assert!(
            !matches!(devices.nul, DeviceState::CouldNotCheck { code: None }),
            "the check's child gave no answer: {devices:?}; launch: {}",
            TEST_LAUNCH.with(|t| t.borrow().clone())
        );
        println!("DEVICE_CHECK_LAUNCH {}", TEST_LAUNCH.with(|t| t.borrow().clone()));
        if crate::sandbox::sandbox_required_for_test() {
            assert_eq!(devices, WORKS);
        }
        assert_eq!(crate::sandbox::active_sandbox_tier().device_check, Some(devices));
    }

    /// Run a copy of `whoami.exe` named `program` in the sandbox, with the
    /// device check answering `check`.
    async fn run_as(program: &str, check: DeviceCheck) -> Result<LaunchOutput, String> {
        let dir = tempfile::tempdir().unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(dir.path()).unwrap());
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = ws.join(program);
        std::fs::copy(Path::new(&root).join("System32").join("whoami.exe"), &exe).unwrap();
        let exe = exe.to_string_lossy().into_owned();
        TEST_CHECK.with(|t| *t.borrow_mut() = Some(check));
        let got = run_isolated(
            &SandboxTier::WindowsAppContainer,
            &SandboxMode::ReadOnly,
            &ws,
            &[&exe, "/groups"],
            Duration::from_secs(60),
        )
        .await;
        TEST_CHECK.with(|t| *t.borrow_mut() = None);
        got
    }

    /// True when the program ran, and ran inside an AppContainer (low
    /// integrity).
    fn ran_confined(r: &Result<LaunchOutput, String>) -> bool {
        r.as_ref().is_ok_and(|o| o.exit_code == Some(0) && String::from_utf8_lossy(&o.stdout).contains("S-1-16-4096"))
    }

    #[tokio::test]
    async fn denied_device_stops_git_before_launch_but_not_interpreters() {
        let git = run_as("git.exe", NUL_DENIED).await;
        let why = git.expect_err("git was started");
        assert!(why.contains("NUL device"), "{why}");
        let python = run_as("python.exe", NUL_DENIED).await;
        assert!(ran_confined(&python), "{python:?}");
    }

    #[tokio::test]
    async fn could_not_check_still_runs_both_inside_the_sandbox() {
        for program in ["git.exe", "python.exe"] {
            let r = run_as(program, DeviceCheck::UNKNOWN).await;
            assert!(ran_confined(&r), "{program}: {r:?}");
        }
    }

    /// A new folder to run sandboxed commands in.
    fn workspace() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(dir.path()).unwrap());
        (dir, ws)
    }

    /// Run `parts` in the sandbox, with the product's own device check.
    async fn sandboxed(ws: &Path, parts: &[&str]) -> Result<LaunchOutput, String> {
        let tier = SandboxTier::WindowsAppContainer;
        run_isolated(&tier, &SandboxMode::ReadOnly, ws, parts, Duration::from_secs(60)).await
    }

    /// How a run ended, on one line and bounded.
    fn shown(r: &Result<LaunchOutput, String>) -> String {
        let text = |b: &[u8]| String::from_utf8_lossy(b).trim().chars().take(300).collect::<String>();
        match r {
            Ok(o) => format!("exit {:?} stdout {:?} stderr {:?}", o.exit_code, text(&o.stdout), text(&o.stderr)),
            Err(e) => format!("not run: {e:?}"),
        }
    }

    /// The device check and git on a CI Windows image. CI runs it before the
    /// device grant (the image as installed) and after it;
    /// `HARNESS_STOCK_DEVICE_CHECK` says which answer is expected.
    #[tokio::test]
    #[ignore = "runs only in its own CI steps"]
    async fn stock_windows_device_check() {
        assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"), "this test runs only in GitHub Actions");
        let expected = std::env::var("HARNESS_STOCK_DEVICE_CHECK").expect("set HARNESS_STOCK_DEVICE_CHECK");
        assert!(matches!(expected.as_str(), "denied" | "works"), "HARNESS_STOCK_DEVICE_CHECK is denied or works");
        assert!(crate::sandbox::real_sandbox_or_skip("stock_windows_device_check"), "no OS sandbox here");

        let devices = GATE.check(true, DEADLINE, super::super::real::probe).await;
        println!("STOCK_DEVICE_CHECK {}", serde_json::to_string(&devices).unwrap());
        let known = |s: DeviceState| !matches!(s, DeviceState::CouldNotCheck { .. });
        assert!(
            known(devices.nul) && known(devices.mount_point_manager),
            "could not check: {devices:?}; launch: {}",
            TEST_LAUNCH.with(|t| t.borrow().clone())
        );
        let refusal = devices.git_refusal();
        let got = if refusal.is_some() { "denied" } else { "works" };
        assert_eq!(got, expected, "the runner image changed, or this step now runs after the CI grant");

        let (_dir, ws) = workspace();
        let git = sandboxed(&ws, &["git", "--version"]).await;
        let Some(refusal) = refusal else {
            let ran = git.as_ref().is_ok_and(|o| o.exit_code == Some(0) && o.stdout.starts_with(b"git version "));
            assert!(ran, "git: {}", shown(&git));
            return;
        };
        // `Err` means nothing was run.
        assert_eq!(git.as_ref().err(), Some(&refusal), "git: {}", shown(&git));
        let other = sandboxed(&ws, &["whoami.exe", "/groups"]).await;
        assert!(ran_confined(&other), "{}", shown(&other));
        // What other programs do with NUL here is printed, not judged.
        let discard = "import os; open(os.devnull, 'w').write('x'); print('HARNESS_NUL_OK')";
        for (label, parts) in [
            ("STOCK_NUL_CMD", &["cmd.exe", "/D", "/C", "echo x> NUL"][..]),
            ("STOCK_NUL_PYTHON", &["python", "-I", "-c", discard]),
        ] {
            let ran = sandboxed(&ws, parts).await;
            println!("{label} {}", shown(&ran));
            assert!(ran.is_ok(), "{label} was not started");
        }
    }

    /// Whether git can start a shell in the sandbox, which hooks, `!` aliases
    /// and some helpers need. It runs with the full suite, after the CI grant.
    #[tokio::test]
    async fn git_starting_a_shell_in_the_sandbox() {
        if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
            println!("SH_IN_SANDBOX not tried: this is checked in GitHub Actions only");
            return;
        }
        if !crate::sandbox::real_sandbox_or_skip("git_starting_a_shell_in_the_sandbox") {
            return;
        }
        let (_dir, ws) = workspace();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dirs = crate::sandbox::sandbox_search_dirs(&root, &ws);
        let git = crate::sandbox::win_appcontainer::resolve_program("git", &dirs).expect("git on PATH");
        if crate::sandbox::user_profile_dir().is_some_and(|home| git.starts_with(home)) {
            assert!(
                !crate::sandbox::sandbox_required_for_test(),
                "HARNESS_REQUIRE_SANDBOX=1 but git is installed for one user ({})",
                git.display()
            );
            println!("SH_IN_SANDBOX not tried: git is installed for one user, which the sandbox cannot run");
            return;
        }
        // A repository, so git does not look for one in the folders above,
        // which the sandbox cannot read. The settings that turn automatic
        // housekeeping off count for this `init` only; they are not saved.
        let init = crate::sandbox::scrubbed_host_command(&git)
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0", "init", "-q"])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(init.status.success(), "git init: {}", String::from_utf8_lossy(&init.stderr));

        let ran = sandboxed(&ws, &["git", "-c", "alias.x=!echo ok", "x"]).await;
        let out = ran.as_ref().unwrap_or_else(|_| panic!("git was not started: {}", shown(&ran)));
        let (has_notice, raw_stderr) = strip_git_shell_notice(&out.stderr);
        match shell_answer(out.exit_code, &out.stdout, raw_stderr) {
            Some(answer @ ("named_object_denied" | "shell_ended_without_a_message")) => {
                assert!(
                    has_notice,
                    "expected GIT_SHELL_BLOCKED_NOTICE in stderr for {answer}: {}",
                    shown(&ran)
                );
                println!("SH_IN_SANDBOX {answer} exit {:?}", out.exit_code);
            }
            Some(answer) => println!("SH_IN_SANDBOX {answer} exit {:?}", out.exit_code),
            None => panic!("an answer that is none of the known ones: {}", shown(&ran)),
        }
    }

    #[tokio::test]
    async fn git_starting_a_shell_in_the_sandbox_runs_or_explains_block() {
        if !crate::sandbox::real_sandbox_or_skip("git_starting_a_shell_in_the_sandbox_runs_or_explains_block") {
            return;
        }
        let (_dir, ws) = workspace();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dirs = crate::sandbox::sandbox_search_dirs(&root, &ws);
        let Ok(git) = crate::sandbox::win_appcontainer::resolve_program("git", &dirs) else {
            assert!(
                !crate::sandbox::sandbox_required_for_test(),
                "HARNESS_REQUIRE_SANDBOX=1 but git was not found on PATH"
            );
            eprintln!("SH_IN_SANDBOX not tried: git was not found on PATH");
            return;
        };
        if crate::sandbox::user_profile_dir().is_some_and(|home| git.starts_with(home)) {
            assert!(
                !crate::sandbox::sandbox_required_for_test(),
                "HARNESS_REQUIRE_SANDBOX=1 but git is installed for one user ({})",
                git.display()
            );
            eprintln!("SH_IN_SANDBOX not tried: git is installed for one user, which the sandbox cannot run");
            return;
        }
        let init = crate::sandbox::scrubbed_host_command(&git)
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0", "init", "-q"])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(init.status.success(), "git init: {}", String::from_utf8_lossy(&init.stderr));

        let ran = sandboxed(&ws, &["git", "-c", "alias.x=!echo ok", "x"]).await;
        match &ran {
            Err(e) if e.contains("does not let sandboxed programs open") => {
                assert!(
                    !crate::sandbox::sandbox_required_for_test(),
                    "HARNESS_REQUIRE_SANDBOX=1 but device probe refused git: {}",
                    shown(&ran)
                );
                eprintln!("SH_IN_SANDBOX not tried: {}", shown(&ran));
            }
            Err(_) => panic!("git was not started: {}", shown(&ran)),
            Ok(out) => {
                let (has_notice, raw_stderr) = strip_git_shell_notice(&out.stderr);
                match shell_answer(out.exit_code, &out.stdout, raw_stderr) {
                    Some("works") => eprintln!("SH_IN_SANDBOX works exit {:?}", out.exit_code),
                    Some(answer @ ("named_object_denied" | "shell_ended_without_a_message")) => {
                        assert!(
                            has_notice,
                            "expected GIT_SHELL_BLOCKED_NOTICE in stderr for {answer}: {}",
                            shown(&ran)
                        );
                        eprintln!("SH_IN_SANDBOX {answer} exit {:?}", out.exit_code);
                    }
                    Some(other) => panic!("unexpected shell answer {other}: {}", shown(&ran)),
                    None => panic!("an answer that is none of the known ones: {}", shown(&ran)),
                }
            }
        }
    }
}

fn strip_git_shell_notice(stderr: &[u8]) -> (bool, &[u8]) {
    let prefix = format!("{GIT_SHELL_BLOCKED_NOTICE}\n");
    if let Some(rest) = stderr.strip_prefix(prefix.as_bytes()) {
        (true, rest)
    } else {
        (false, stderr)
    }
}

#[test]
fn git_shell_blocked_detects_msys_access_denied() {
    let upper = b"sh.exe: *** fatal error - NtCreateDirectoryObject(\\BaseNamedObjects\\msys-2.0S5): 0xC0000022";
    let lower = b"sh.exe: *** fatal error - NtCreateDirectoryObject(\\BaseNamedObjects\\msys-2.0S5): 0xc0000022";
    let mixed = b"sh.exe: *** fatal error - NtCreateDirectoryObject(\\BaseNamedObjects\\MSYS-2.0S5): 0XC0000022";
    let expected_prefix = format!("{GIT_SHELL_BLOCKED_NOTICE}\n");
    for program in ["git", r"C:\Program Files\Git\cmd\git.exe"] {
        for err in [&upper[..], &lower[..], &mixed[..]] {
            assert!(is_git_shell_blocked(program, Some(66), b"", err), "{program}");
            assert!(is_git_shell_blocked(program, Some(1), b"", err), "{program}");
            let mut stderr = err.to_vec();
            prepend_git_shell_notice_bytes(program, Some(66), b"", &mut stderr, 0);
            let text = String::from_utf8_lossy(&stderr);
            assert!(text.starts_with(&expected_prefix), "notice must be prepended: {text}");
            assert_eq!(text, format!("{expected_prefix}{}", String::from_utf8_lossy(err)));
        }
    }
}

#[test]
fn git_shell_blocked_detects_silent_exit_66() {
    assert!(is_git_shell_blocked("git", Some(66), b"", b""));
    assert!(is_git_shell_blocked(r"C:\Program Files\Git\cmd\git.exe", Some(66), b"", b""));
    let mut stderr = Vec::new();
    prepend_git_shell_notice_bytes("git", Some(66), b"", &mut stderr, 0);
    assert_eq!(String::from_utf8_lossy(&stderr), format!("{GIT_SHELL_BLOCKED_NOTICE}\n"));
}

#[test]
fn git_shell_blocked_ignores_non_git_and_normal_git_errors() {
    assert!(!is_git_shell_blocked("python", Some(66), b"", b""));
    assert!(!is_git_shell_blocked("python", Some(66), b"", SHELL_ERROR));
    assert!(!is_git_shell_blocked("git", Some(0), b"", SHELL_ERROR));
    assert!(!is_git_shell_blocked("git", Some(0), b"", b""));
    assert!(!is_git_shell_blocked("git", None, b"", b""));
    assert!(!is_git_shell_blocked("git", None, b"", SHELL_ERROR));
    assert!(!is_git_shell_blocked("git", Some(66), b"x", b""));
    assert!(!is_git_shell_blocked("git", Some(66), b"", b"some error"));
    assert!(!is_git_shell_blocked("git", Some(1), b"", b"NtCreateDirectoryObject: 0xC0000022"));
    assert!(!is_git_shell_blocked("git", Some(128), b"", b"fatal: not a git repository"));

    // Calling prepend_git_shell_notice_bytes twice is idempotent.
    let mut stderr = SHELL_ERROR.to_vec();
    prepend_git_shell_notice_bytes("git", Some(66), b"", &mut stderr, 0);
    let once = stderr.clone();
    prepend_git_shell_notice_bytes("git", Some(66), b"", &mut stderr, 0);
    assert_eq!(stderr, once);
    assert_eq!(
        String::from_utf8_lossy(&stderr).matches(GIT_SHELL_BLOCKED_NOTICE).count(),
        1
    );

    // Splicing after a leading note (e.g. NOT_ENDED_NOTE) keeps that note first.
    let leading = b"LEADING NOTE\n";
    let mut stderr = [leading, SHELL_ERROR].concat();
    prepend_git_shell_notice_bytes("git", Some(66), b"", &mut stderr, leading.len());
    let expected = format!(
        "{}{}\n{}",
        String::from_utf8_lossy(leading),
        GIT_SHELL_BLOCKED_NOTICE,
        String::from_utf8_lossy(SHELL_ERROR),
    );
    assert_eq!(String::from_utf8_lossy(&stderr), expected);
}

/// What a run of `git -c "alias.x=!echo ok" x` says about starting a shell,
/// or `None` for an answer that is not known. Every answer but "works" means
/// git could not start a shell.
fn shell_answer(exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Option<&'static str> {
    let said = [stdout, stderr].concat();
    // The error of the MSYS shell that comes with Git for Windows.
    let denied = [b"ntcreatedirectoryobject".as_slice(), b"msys-2.0", b"0xc0000022"]
        .iter()
        .all(|part| contains_ascii_icase(&said, part));
    if exit_code == Some(0) && String::from_utf8_lossy(stdout).trim() == "ok" {
        Some("works")
    } else if exit_code != Some(0) && denied {
        Some("named_object_denied")
    } else if exit_code == Some(66) && stdout.is_empty() && stderr.is_empty() {
        // The exit code that has come with that error, without its text.
        Some("shell_ended_without_a_message")
    } else {
        None
    }
}

const SHELL_ERROR: &[u8] = b"sh.exe: *** fatal error - NtCreateDirectoryObject(\\BaseNamedObjects\\msys-2.0S5): 0xC0000022";

#[test]
fn a_shell_that_answers_is_read_as_works() {
    assert_eq!(shell_answer(Some(0), b"ok\n", b""), Some("works"));
    for (code, stdout) in [(Some(0), &b""[..]), (Some(0), b"not ok"), (Some(1), b"ok"), (None, b"ok")] {
        assert_eq!(shell_answer(code, stdout, b""), None, "{code:?}");
    }
}

#[test]
fn the_shell_error_is_read_from_either_stream() {
    assert_eq!(shell_answer(Some(66), b"", SHELL_ERROR), Some("named_object_denied"));
    assert_eq!(shell_answer(Some(1), SHELL_ERROR, b""), Some("named_object_denied"));
    assert_eq!(shell_answer(Some(0), b"", SHELL_ERROR), None);
    // Part of the error is some other text.
    assert_eq!(shell_answer(Some(66), b"", b"NtCreateDirectoryObject: 0xC0000022"), None);
}

#[test]
fn only_exit_code_66_with_no_output_counts_as_a_shell_that_said_nothing() {
    assert_eq!(shell_answer(Some(66), b"", b""), Some("shell_ended_without_a_message"));
    for code in [None, Some(0), Some(1), Some(65), Some(67), Some(128)] {
        assert_eq!(shell_answer(code, b"", b""), None, "{code:?}");
    }
    for text in [&b"x"[..], b" ", b"\n"] {
        assert_eq!(shell_answer(Some(66), text, b""), None, "{text:?}");
        assert_eq!(shell_answer(Some(66), b"", text), None, "{text:?}");
    }
}

/// A check folder as the gateway leaves it: the name, and the checker.
fn leftover(temp: &Path) -> std::path::PathBuf {
    let dir = temp.join(new_folder_name());
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(CHECKER), b"x").unwrap();
    dir
}

/// A time at which everything made just now is old.
fn later() -> SystemTime {
    SystemTime::now() + LEFTOVER_AGE + Duration::from_secs(60)
}

#[test]
fn old_leftovers_are_removed() {
    let temp = tempfile::tempdir().unwrap();
    let full = leftover(temp.path());
    let empty = temp.path().join(new_folder_name());
    std::fs::create_dir(&empty).unwrap();
    assert_eq!(remove_leftovers(temp.path(), later()), 2);
    assert!(!full.exists() && !empty.exists());
}

#[test]
fn a_new_folder_is_left() {
    let temp = tempfile::tempdir().unwrap();
    let dir = leftover(temp.path());
    assert_eq!(remove_leftovers(temp.path(), SystemTime::now()), 0);
    assert!(dir.join(CHECKER).exists());
}

#[test]
fn only_the_exact_name_directly_in_the_folder_is_removed() {
    let temp = tempfile::tempdir().unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    let others = [
        "other".to_string(),
        format!("{FOLDER_PREFIX}{}", &id[1..]),
        format!("{FOLDER_PREFIX}{id}0"),
        format!("{FOLDER_PREFIX}{}g", &id[1..]),
        format!("{FOLDER_PREFIX}{id}.old"),
        format!("x{FOLDER_PREFIX}{id}"),
    ];
    for name in &others {
        std::fs::create_dir(temp.path().join(name)).unwrap();
        std::fs::write(temp.path().join(name).join(CHECKER), b"x").unwrap();
    }
    let deeper = leftover(&temp.path().join(&others[0]));
    let a_file = temp.path().join(new_folder_name());
    std::fs::write(&a_file, b"x").unwrap();
    assert_eq!(remove_leftovers(temp.path(), later()), 0);
    for name in &others {
        assert!(temp.path().join(name).join(CHECKER).exists(), "{name}");
    }
    assert!(deeper.join(CHECKER).exists() && a_file.exists());
}

#[test]
fn a_folder_with_anything_else_in_it_is_left_whole() {
    let temp = tempfile::tempdir().unwrap();
    let extra = leftover(temp.path());
    std::fs::write(extra.join("notes.txt"), b"x").unwrap();
    let nested = temp.path().join(new_folder_name());
    std::fs::create_dir_all(nested.join(CHECKER)).unwrap();
    assert_eq!(remove_leftovers(temp.path(), later()), 0);
    assert!(extra.join(CHECKER).exists() && extra.join("notes.txt").exists());
    assert!(nested.join(CHECKER).is_dir());
}

#[test]
fn a_link_or_junction_is_left_and_not_followed() {
    let temp = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = leftover(elsewhere.path());
    let link = temp.path().join(new_folder_name());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    // A junction needs no special right.
    #[cfg(target_os = "windows")]
    assert!(std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([&link, &target])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(remove_leftovers(temp.path(), later()), 0);
    assert!(target.join(CHECKER).exists(), "the link was followed");
    assert!(std::fs::symlink_metadata(&link).is_ok(), "the link was removed");
}

#[cfg(target_os = "windows")]
#[test]
fn a_file_in_use_is_left() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = tempfile::tempdir().unwrap();
    let dir = leftover(temp.path());
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(CHECKER)).unwrap();
    assert_eq!(remove_leftovers(temp.path(), later()), 0);
    assert!(dir.join(CHECKER).exists());
    drop(held);
    assert_eq!(remove_leftovers(temp.path(), later()), 1);
}

fn new_gate() -> &'static Gate {
    Box::leak(Box::new(Gate::new()))
}

fn is_stopped(r: Option<Result<LaunchOutput, String>>) -> bool {
    matches!(r, Some(Ok(o)) if o.cancelled && o.exit_code.is_none())
}

/// A launcher that answers when the test says so.
fn held_launch(
    answer: &str,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<Arc<AtomicBool>>,
    impl FnOnce(Arc<AtomicBool>) -> std::pin::Pin<Box<dyn Future<Output = Result<LaunchOutput, String>> + Send>>,
) {
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let (started, has_started) = tokio::sync::oneshot::channel();
    let answer = out(answer);
    let launch = move |cancel| {
        let _ = started.send(cancel);
        Box::pin(async move {
            let _ = released.await;
            Ok(answer)
        }) as std::pin::Pin<Box<dyn Future<Output = Result<LaunchOutput, String>> + Send>>
    };
    (release, has_started, launch)
}

/// The outer limit only makes a missing Stop fail instead of hang.
async fn soon<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), f).await.expect("did not end")
}

#[tokio::test]
async fn a_stop_during_the_first_check_ends_the_wait_and_keeps_the_check() {
    let gate = new_gate();
    let cancel = Arc::new(AtomicBool::new(false));
    let (release, started, launch) = held_launch(&lines("ok", "ok", "ok"));
    let flag = cancel.clone();
    let first = tokio::spawn(async move { gate.before_run("git", &flag, DEADLINE, launch).await });
    let check_kill = soon(started).await.unwrap();
    // Another command waits for the same check.
    let second = tokio::spawn(async move {
        gate.before_run("git", &AtomicBool::new(false), DEADLINE, |_| async { Err("a second check".to_string()) }).await
    });
    cancel.store(true, Ordering::SeqCst);
    assert!(is_stopped(soon(first).await.unwrap()));
    assert!(!check_kill.load(Ordering::SeqCst), "the Stop ended the check");
    assert_eq!(gate.last(), None, "a Stop was stored as an answer");
    release.send(()).unwrap();
    assert!(soon(second).await.unwrap().is_none());
    assert_eq!(gate.last(), Some(WORKS));
}

#[tokio::test]
async fn nothing_starts_after_a_stop() {
    let t = Duration::from_secs(5);
    let stopped = AtomicBool::new(true);
    let gate = new_gate();
    // Programs that need no check, and git before a check.
    for program in ["python", "git"] {
        assert!(is_stopped(gate.before_run(program, &stopped, t, |_| async { Err("no".to_string()) }).await), "{program}");
    }
    assert_eq!(gate.last(), None);
    // The Stop arrives with a "works" answer, and with a "denied" one.
    for answer in [lines("ok", "ok", "ok"), lines("err 5", "err 5", "ok")] {
        let gate = new_gate();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let got = gate.before_run("git", &cancel, t, move |_| async move {
            flag.store(true, Ordering::SeqCst);
            Ok(out(&answer))
        });
        assert!(is_stopped(got.await));
    }
    // Without a Stop, a refusal is still a refusal.
    let gate = new_gate();
    let answer = lines("err 5", "err 5", "ok");
    let got = gate.before_run("git", &AtomicBool::new(false), t, move |_| async move { Ok(out(&answer)) }).await;
    assert!(matches!(got, Some(Err(why)) if why.contains("Check again")));
}

/// Stop through the real background routes while the first check is still
/// running.
#[cfg(target_os = "windows")]
#[tokio::test]
async fn a_background_command_stopped_during_the_check_ends_as_stopped() {
    use crate::sandbox::lifecycle::{spawn, BgProcessManager, BgSpawnBody, BgState, Viewer};
    if !crate::sandbox::real_sandbox_or_skip("a_background_command_stopped_during_the_check_ends_as_stopped") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir(&ws).unwrap();
    let db = crate::db::Database::open(&dir.path().join("harness.db")).unwrap();
    let session = db.create_session("bg", "local_only", "m", "ollama", "balanced", "plain", "llamacpp_local").unwrap().id;
    let mgr = BgProcessManager::new();
    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    let body = |approval: Option<&str>| -> BgSpawnBody {
        serde_json::from_value(serde_json::json!({
            "session_id": session, "argv": ["git", "--version"], "sandbox_mode": "workspace_write",
            "approval_id": approval,
        }))
        .unwrap()
    };
    let (_, asked) = spawn(&mgr, &db, dir.path(), &ws, &owner, body(None)).await;
    let approval = asked["approval"]["id"].as_str().unwrap_or_else(|| panic!("{asked}")).to_string();
    let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();
    db.decide_approval(&code, "approved", "owner", None).unwrap();

    // The first check is running and does not answer yet.
    let gate = new_gate();
    let (release, started, launch) = held_launch(&lines("ok", "ok", "ok"));
    let first = tokio::spawn(async move { gate.check(false, DEADLINE, launch).await });
    soon(started).await.unwrap();
    TEST_GATE.set(Some(gate));

    let (status, v) = spawn(&mgr, &db, dir.path(), &ws, &owner, body(Some(&approval))).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let id = v["command"]["id"].as_str().unwrap().to_string();
    let everyone = Viewer::Owner { session: None };
    mgr.stop(&id, &everyone).expect("running");
    let view = soon(async {
        loop {
            let view = mgr.list_for(&everyone).into_iter().find(|c| c.id == id).unwrap();
            if view.finished_at.is_some() {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    TEST_GATE.set(None);
    assert_eq!(view.state, BgState::Stopped, "{}", view.reason);
    assert_eq!(view.exit_code, None);
    assert!(view.stdout.is_empty(), "{}", view.stdout);
    let audit = db.list_audit_log().unwrap();
    assert!(audit.iter().any(|a| a["outcome"] == "stopped"), "{audit:?}");
    assert!(!audit.iter().any(|a| a["outcome"] == "failed" || a["outcome"] == "exited"), "{audit:?}");
    release.send(()).unwrap();
    assert_eq!(soon(first).await.unwrap(), WORKS);
}

fn tier_info(
    tier: crate::sandbox::SandboxTier,
    platform: &str,
    filesystem_confined: bool,
    network_isolated: bool,
) -> crate::sandbox::SandboxTierInfo {
    crate::sandbox::SandboxTierInfo {
        tier,
        platform: platform.into(),
        filesystem_confined,
        network_isolated,
        verified_on_platform: filesystem_confined,
        notes: "test tier".into(),
        device_check: None,
    }
}

#[test]
fn parity_for_tier_accepts_confined_native_backends() {
    use crate::sandbox::SandboxTier;
    for (tier, platform, expected_backend) in [
        (SandboxTier::WindowsAppContainer, "windows", "WindowsAppContainer"),
        (SandboxTier::LinuxBubblewrap, "linux", "LinuxBubblewrap"),
        (SandboxTier::MacosSeatbelt, "macos", "MacosSeatbelt"),
    ] {
        let info = tier_info(tier, platform, true, true);
        let v = parity_for_tier(&info);
        assert_eq!(v["check"]["backend"], expected_backend);
        assert_eq!(v["check"]["underlying_os_confined"], true);
        assert_eq!(v["check"]["network_isolated"], true);
        assert_eq!(v["check"]["filesystem_confined"], true);
        assert_eq!(v["check"]["env_scrubbed"], true);
        assert_eq!(v["check"]["hooks_blocked"], true);
        assert_eq!(v["check"]["allow_unconfined_override"], false);
        assert_eq!(v["verdict"]["parity_ok"], true, "{v}");
        assert_eq!(v["verdict"]["blockers"].as_array().unwrap().len(), 0, "{v}");
        assert!(v["note"].as_str().unwrap().contains("never enabled"), "{v}");
        let pg = &v["path_guard_self_check"];
        assert_eq!(pg["path_guard_ok"], true, "{v}");
        assert_eq!(pg["rejected_hostile_cases"], pg["total_hostile_cases"], "{v}");
        assert_eq!(pg["allowed_benign_cases"], pg["total_benign_cases"], "{v}");
        assert!(pg["total_hostile_cases"].as_u64().unwrap() > 0, "{v}");
        assert!(pg["total_benign_cases"].as_u64().unwrap() > 0, "{v}");
    }
}

#[test]
fn parity_for_tier_reports_fallback_and_missing_network_isolation() {
    use crate::sandbox::SandboxTier;
    let fallback = tier_info(SandboxTier::PolicyOnlyFallback, "linux", false, false);
    let v = parity_for_tier(&fallback);
    assert_eq!(v["check"]["backend"], "Unconfined");
    assert_eq!(v["check"]["underlying_os_confined"], false);
    assert_eq!(v["verdict"]["parity_ok"], false, "{v}");
    let blockers: Vec<&str> = v["verdict"]["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b.as_str())
        .collect();
    assert!(blockers.contains(&"NoOsConfinement"), "{blockers:?}");
    assert!(blockers.contains(&"NetworkNotIsolated"), "{blockers:?}");
    assert!(blockers.contains(&"FilesystemNotConfined"), "{blockers:?}");
    assert!(blockers.contains(&"HooksNotBlocked"), "{blockers:?}");

    let no_net = tier_info(SandboxTier::LinuxBubblewrap, "linux", true, false);
    let v_net = parity_for_tier(&no_net);
    assert_eq!(v_net["verdict"]["parity_ok"], false, "{v_net}");
    let net_blockers: Vec<&str> = v_net["verdict"]["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b.as_str())
        .collect();
    assert_eq!(net_blockers, vec!["NetworkNotIsolated"]);

    let mut unverified_bwrap = tier_info(SandboxTier::LinuxBubblewrap, "linux", true, true);
    unverified_bwrap.verified_on_platform = false;
    let v_bwrap = parity_for_tier(&unverified_bwrap);
    assert_eq!(v_bwrap["check"]["underlying_os_confined"], false, "{v_bwrap}");
    assert_eq!(v_bwrap["check"]["filesystem_confined"], false, "{v_bwrap}");
    assert_eq!(v_bwrap["check"]["network_isolated"], false, "{v_bwrap}");
    assert_eq!(v_bwrap["check"]["hooks_blocked"], false, "{v_bwrap}");
    assert_eq!(v_bwrap["verdict"]["parity_ok"], false, "{v_bwrap}");
    let bwrap_blockers: Vec<&str> = v_bwrap["verdict"]["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b.as_str())
        .collect();
    assert!(bwrap_blockers.contains(&"NoOsConfinement"), "{bwrap_blockers:?}");
    assert!(bwrap_blockers.contains(&"NetworkNotIsolated"), "{bwrap_blockers:?}");
    assert!(bwrap_blockers.contains(&"FilesystemNotConfined"), "{bwrap_blockers:?}");
    assert!(bwrap_blockers.contains(&"HooksNotBlocked"), "{bwrap_blockers:?}");
}

#[tokio::test]
async fn parity_route_returns_expected_shape_for_owner_and_forbids_others() {
    for who in [
        Principal::Agent(agent()),
        Principal::Device(DevicePrincipal {
            id: "d1".into(),
            name: "phone".into(),
            scopes: vec![],
            expires_at: i64::MAX,
        }),
    ] {
        let app: Router = routes().layer(axum::Extension(who));
        let req = Request::builder().method("GET").uri("/sandbox/parity").body(Body::empty()).unwrap();
        assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    }

    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    let app: Router = routes().layer(axum::Extension(owner));
    let req = Request::builder().method("GET").uri("/sandbox/parity").body(Body::empty()).unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(v.get("tier").is_some(), "{v}");
    assert!(v["check"]["underlying_os_confined"].is_boolean(), "{v}");
    assert!(v["check"]["network_isolated"].is_boolean(), "{v}");
    assert!(v["check"]["filesystem_confined"].is_boolean(), "{v}");
    assert!(v["check"]["env_scrubbed"].is_boolean(), "{v}");
    assert!(v["check"]["hooks_blocked"].is_boolean(), "{v}");
    assert!(v["check"]["allow_unconfined_override"].is_boolean(), "{v}");
    assert!(v["verdict"]["parity_ok"].is_boolean(), "{v}");
    assert!(v["verdict"]["blockers"].is_array(), "{v}");
    assert!(v["note"].is_string(), "{v}");
    let pg = &v["path_guard_self_check"];
    assert_eq!(pg["path_guard_ok"], true, "{v}");
    assert_eq!(pg["rejected_hostile_cases"], pg["total_hostile_cases"], "{v}");
    assert_eq!(pg["allowed_benign_cases"], pg["total_benign_cases"], "{v}");
}
