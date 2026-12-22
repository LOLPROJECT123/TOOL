//! The Windows device check (#111). Most cases use an injected launcher and
//! run on every system; the `windows` module launches for real.

use super::*;
use crate::principal::{AgentPrincipal, Cap, DevicePrincipal, OwnerPrincipal, Principal};
use axum::body::Body;
use axum::http::{Request, StatusCode};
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
    LaunchOutput { exit_code: Some(0), stdout: stdout.as_bytes().to_vec(), stderr: Vec::new(), timed_out: false, cancelled: false }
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

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use crate::sandbox::{run_isolated, SandboxMode, SandboxTier};
    use std::path::Path;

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
            "the check's child gave no answer: {devices:?}"
        );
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
}
