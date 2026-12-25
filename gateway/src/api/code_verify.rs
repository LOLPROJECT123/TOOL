//! Verifier for model-written Python used by `/cascade/solve`.
//!
//! The code is run only inside the host's OS sandbox (`sandbox::run_isolated`:
//! AppContainer + kill-on-close Job Object on Windows, bubblewrap on Linux,
//! Seatbelt on macOS) with no network, writes limited to a fresh temporary
//! folder that is deleted afterwards, an environment built by the sandbox
//! (no inherited variables, so no API keys) and a timeout.
//!
//! When there is no OS sandbox (`PolicyOnlyFallback`) the code is never run,
//! and when no interpreter can be started inside the sandbox the result is
//! reported as "not verified", never as passed or failed.

use crate::sandbox::{active_sandbox_tier, run_isolated, LaunchOutput, SandboxMode, SandboxTier};
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

/// Wall-clock limit for one verifier run; the sandbox kills the process
/// tree when it is reached.
pub(crate) const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

const MAX_MESSAGE_CHARS: usize = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The code ran in the sandbox and the tests passed.
    Passed,
    /// The code ran in the sandbox and the tests failed (or it timed out).
    Failed,
    /// The code was not run, so nothing is known about it.
    NotVerified,
}

impl Verdict {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Verdict::Passed => "passed",
            Verdict::Failed => "failed",
            Verdict::NotVerified => "not_verified",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Verification {
    pub verdict: Verdict,
    /// Plain-language explanation, or the failing output for `Failed`.
    pub message: String,
    pub sandbox_tier: SandboxTier,
}

impl Verification {
    pub(crate) fn passed(&self) -> bool {
        self.verdict == Verdict::Passed
    }
}

/// Verify `code` against `test_code` on this host's OS sandbox.
pub(crate) async fn verify_python_code(code: &str, test_code: &str) -> Verification {
    verify_python_code_with(
        active_sandbox_tier().tier,
        interpreter_candidates(),
        code,
        test_code,
        VERIFY_TIMEOUT,
        sandbox_launcher,
    )
    .await
}

fn interpreter_candidates() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    }
}

/// The only production launcher: the OS sandbox, write access limited to
/// the fresh temporary workspace.
async fn sandbox_launcher(
    tier: SandboxTier,
    ws: PathBuf,
    parts: Vec<String>,
    timeout: Duration,
) -> Result<LaunchOutput, String> {
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    run_isolated(&tier, &SandboxMode::WorkspaceWrite, &ws, &refs, timeout).await
}

/// Removes the temporary workspace on every exit path.
struct TempWorkspace(PathBuf);

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn not_verified(tier: SandboxTier, message: String) -> Verification {
    Verification { verdict: Verdict::NotVerified, message, sandbox_tier: tier }
}

fn truncate(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() <= MAX_MESSAGE_CHARS {
        t.to_string()
    } else {
        let mut out: String = t.chars().take(MAX_MESSAGE_CHARS).collect();
        out.push_str(" ...");
        out
    }
}

/// Runner script: prints `start` before the model code is even compiled, so
/// a missing `start` line proves the interpreter never ran our script (a
/// syntax error in the model code still shows up as a failure after it).
fn runner_script(start: &str, pass: &str) -> String {
    format!(
        "import os, sys\n\
         print('{start}', flush=True)\n\
         _p = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'solution.py')\n\
         with open(_p, encoding='utf-8') as _f:\n    _src = _f.read()\n\
         exec(compile(_src, 'solution.py', 'exec'), {{'__name__': '__main__'}})\n\
         print('{pass}', flush=True)\n"
    )
}

/// What one launch tells us.
#[derive(Debug, PartialEq, Eq)]
enum Launch {
    /// The interpreter did not run the script; try the next candidate.
    NotStarted(String),
    Done(Verdict, String),
}

fn classify(out: &LaunchOutput, start: &str, pass: &str, timeout: Duration) -> Launch {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let has_line = |marker: &str| stdout.lines().any(|l| l.trim() == marker);
    if out.timed_out {
        return Launch::Done(
            Verdict::Failed,
            format!("The code did not finish within {} seconds and was stopped.", timeout.as_secs()),
        );
    }
    if !has_line(start) {
        return Launch::NotStarted(truncate(&format!("{}\n{}", stderr, stdout)));
    }
    if out.exit_code == Some(0) && has_line(pass) {
        return Launch::Done(Verdict::Passed, "PASS".to_string());
    }
    let shown: String = stdout
        .lines()
        .filter(|l| l.trim() != start && l.trim() != pass)
        .collect::<Vec<_>>()
        .join("\n");
    let mut msg = format!("{}\n{}", stderr, shown);
    if msg.trim().is_empty() {
        msg = format!("The tests did not pass (exit code {:?}).", out.exit_code);
    }
    Launch::Done(Verdict::Failed, truncate(&msg))
}

/// `verify_python_code` with the tier, interpreters, timeout and launcher
/// injected (tests use a fake launcher to prove nothing is launched).
pub(crate) async fn verify_python_code_with<F, Fut>(
    tier: SandboxTier,
    interpreters: &[&str],
    code: &str,
    test_code: &str,
    timeout: Duration,
    mut launch: F,
) -> Verification
where
    F: FnMut(SandboxTier, PathBuf, Vec<String>, Duration) -> Fut,
    Fut: Future<Output = Result<LaunchOutput, String>>,
{
    // The fallback tier runs commands as the user with no OS confinement.
    // Model-written code is never run there.
    if tier == SandboxTier::PolicyOnlyFallback {
        return not_verified(
            tier,
            "Not verified: the code was not run. This computer has no OS sandbox available for running code \
             (on Linux install bubblewrap, `bwrap`; macOS needs /usr/bin/sandbox-exec), and model-written code \
             is never run outside one. Review and test the code yourself before using it."
                .to_string(),
        );
    }

    let ws_path = std::env::temp_dir().join(format!("harness-verify-{}", Uuid::new_v4().simple()));
    if let Err(e) = std::fs::create_dir(&ws_path) {
        return not_verified(tier, format!("Not verified: the code was not run because a temporary folder could not be created ({}).", e));
    }
    let ws = TempWorkspace(ws_path);
    let nonce = Uuid::new_v4().simple().to_string();
    let start = format!("HARNESS_VERIFY_START_{}", nonce);
    let pass = format!("HARNESS_VERIFY_PASS_{}", nonce);
    let run_py = ws.0.join("run.py");
    let written = std::fs::write(ws.0.join("solution.py"), format!("{}\n\n{}\n", code, test_code))
        .and_then(|_| std::fs::write(&run_py, runner_script(&start, &pass)));
    if let Err(e) = written {
        return not_verified(tier, format!("Not verified: the code was not run because it could not be saved to a temporary folder ({}).", e));
    }
    let run_py_s = run_py.to_string_lossy().to_string();

    let mut reasons: Vec<String> = Vec::new();
    for interp in interpreters {
        // -I: ignore PYTHON* variables and user site-packages; -B: no .pyc files.
        let parts = vec![interp.to_string(), "-I".into(), "-B".into(), run_py_s.clone()];
        match launch(tier.clone(), ws.0.clone(), parts, timeout).await {
            Err(e) => reasons.push(format!("{}: {}", interp, e.trim())),
            Ok(out) => match classify(&out, &start, &pass, timeout) {
                Launch::NotStarted(detail) => reasons.push(format!("{}: {}", interp, detail)),
                Launch::Done(verdict, message) => {
                    return Verification { verdict, message, sandbox_tier: tier };
                }
            },
        }
    }
    not_verified(
        tier,
        truncate(&format!(
            "Not verified: the code was not run because no Python interpreter could be started inside the sandbox. Details: {}",
            reasons.join(" | ")
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn out(stdout: &str, code: Option<i32>, timed_out: bool) -> LaunchOutput {
        LaunchOutput { exit_code: code, stdout: stdout.as_bytes().to_vec(), stderr: b"err".to_vec(), timed_out, cancelled: false, tool_lines: Vec::new() }
    }

    const T: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn no_os_sandbox_refuses_and_launches_nothing() {
        let calls = Arc::new(Mutex::new(0usize));
        let c = calls.clone();
        let v = verify_python_code_with(
            SandboxTier::PolicyOnlyFallback,
            &["python3"],
            "def f():\n    return 1",
            "assert f() == 1",
            T,
            move |_, _, _, _| {
                *c.lock().unwrap() += 1;
                async { Ok(out("anything", Some(0), false)) }
            },
        )
        .await;
        assert_eq!(*calls.lock().unwrap(), 0, "nothing may be launched without an OS sandbox");
        assert_eq!(v.verdict, Verdict::NotVerified);
        assert!(!v.passed());
        assert!(v.message.starts_with("Not verified"), "{}", v.message);
        assert_eq!(Verdict::NotVerified.as_str(), "not_verified");
    }

    #[test]
    fn classify_outcomes() {
        let (s, p) = ("S1", "P1");
        assert_eq!(classify(&out("S1\nP1\n", Some(0), false), s, p, T), Launch::Done(Verdict::Passed, "PASS".into()));
        // Pass marker but non-zero exit is a failure.
        assert!(matches!(classify(&out("S1\nP1\n", Some(1), false), s, p, T), Launch::Done(Verdict::Failed, _)));
        // Started, no pass marker (assertion failed).
        match classify(&out("S1\nboom\n", Some(1), false), s, p, T) {
            Launch::Done(Verdict::Failed, m) => assert!(m.contains("boom") && !m.contains("S1"), "{}", m),
            o => panic!("{:?}", o),
        }
        // Exit 0 without the pass marker (e.g. sys.exit(0) in model code).
        assert!(matches!(classify(&out("S1\n", Some(0), false), s, p, T), Launch::Done(Verdict::Failed, _)));
        // Interpreter never ran the script: not a test failure.
        assert!(matches!(classify(&out("P1\n", Some(0), false), s, p, T), Launch::NotStarted(_)));
        assert!(matches!(classify(&out("", Some(9009), false), s, p, T), Launch::NotStarted(_)));
        // Marker must be a whole line.
        assert!(matches!(classify(&out("xS1\nP1\n", Some(0), false), s, p, T), Launch::NotStarted(_)));
        // Timeout is a failure, never a pass.
        assert!(matches!(classify(&out("S1\nP1\n", Some(0), true), s, p, T), Launch::Done(Verdict::Failed, _)));
    }

    /// Fake launcher: interpreter "missing" fails to launch, "stub" starts
    /// but never runs the script, "ok" reports a pass using the markers
    /// found in the runner script. Also checks the workspace layout and that
    /// it is deleted afterwards.
    #[tokio::test]
    async fn tries_interpreters_in_order_and_cleans_up() {
        let seen: Arc<Mutex<Vec<(String, PathBuf)>>> = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let launcher = move |tier: SandboxTier, ws: PathBuf, parts: Vec<String>, _t: Duration| {
            assert_eq!(tier, SandboxTier::WindowsAppContainer);
            s2.lock().unwrap().push((parts[0].clone(), ws.clone()));
            let runner = std::fs::read_to_string(ws.join("run.py")).unwrap();
            let solution = std::fs::read_to_string(ws.join("solution.py")).unwrap();
            assert!(solution.contains("def f") && solution.contains("assert f() == 1"));
            assert_eq!(parts[1..3], ["-I".to_string(), "-B".to_string()]);
            let markers: Vec<String> = runner
                .lines()
                .filter_map(|l| l.strip_prefix("print('").and_then(|r| r.split('\'').next()).map(String::from))
                .collect();
            let interp = parts[0].clone();
            async move {
                match interp.as_str() {
                    "missing" => Err("not found".to_string()),
                    "stub" => Ok(out("Python was not found", Some(9009), false)),
                    _ => Ok(out(&format!("{}\n{}\n", markers[0], markers[1]), Some(0), false)),
                }
            }
        };
        let v = verify_python_code_with(
            SandboxTier::WindowsAppContainer,
            &["missing", "stub", "ok"],
            "def f():\n    return 1",
            "assert f() == 1",
            T,
            launcher,
        )
        .await;
        assert_eq!(v.verdict, Verdict::Passed, "{}", v.message);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["missing", "stub", "ok"]);
        assert!(!seen[0].1.exists(), "temporary workspace must be removed");

        // All interpreters unavailable: not verified, never failed.
        let v = verify_python_code_with(
            SandboxTier::LinuxBubblewrap,
            &["missing"],
            "x = 1",
            "",
            T,
            |_, _, _, _| async { Err::<LaunchOutput, String>("Not run: no such program".into()) },
        )
        .await;
        assert_eq!(v.verdict, Verdict::NotVerified);
        assert!(v.message.contains("no Python interpreter could be started"), "{}", v.message);
    }

    /// Real AppContainer launch on Windows of a program that starts but is
    /// not Python: must be "not verified", not "failed".
    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn windows_real_launch_of_non_python_is_not_verified() {
        let v = verify_python_code_with(
            SandboxTier::WindowsAppContainer,
            &["whoami"],
            "x = 1",
            "assert x == 1",
            T,
            sandbox_launcher,
        )
        .await;
        assert_eq!(v.verdict, Verdict::NotVerified, "{}", v.message);
    }

    /// Real run through the host sandbox with escape attempts (write outside
    /// the temp workspace, connect to a localhost listener). If no Python can
    /// be started in the sandbox here, the result must be "not verified".
    #[tokio::test]
    async fn real_run_escape_attempts_are_contained_or_not_verified() {
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("escaped.txt");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let code = format!(
            "import socket\n\
             try:\n    open(r'{}', 'w').write('x')\nexcept Exception:\n    pass\n\
             try:\n    socket.create_connection(('127.0.0.1', {}), timeout=3).close()\n    net = True\n\
             except Exception:\n    net = False\n",
            outside.display(),
            port
        );
        let v = verify_python_code(&code, "assert net is False").await;
        eprintln!("real run verdict: {:?} on {:?}: {}", v.verdict, v.sandbox_tier, v.message);
        assert!(!outside.exists(), "sandboxed code wrote outside its workspace");
        // CI (HARNESS_REQUIRE_SANDBOX=1) on Linux/macOS: the system python3
        // must actually run in bubblewrap/Seatbelt, so "not verified" (the
        // escape attempts never ran) is a failure there, not a skip.
        if cfg!(unix) && crate::sandbox::sandbox_required_for_test() {
            assert!(crate::sandbox::real_sandbox_or_skip("real_run_escape_attempts_are_contained_or_not_verified"));
            assert_eq!(v.verdict, Verdict::Passed, "python3 did not run the escape attempts in the sandbox: {}", v.message);
        }
        match active_sandbox_tier().tier {
            SandboxTier::PolicyOnlyFallback => assert_eq!(v.verdict, Verdict::NotVerified),
            _ => assert!(
                matches!(v.verdict, Verdict::Passed | Verdict::NotVerified),
                "network or write escape, or unexpected failure: {:?} {}",
                v.verdict,
                v.message
            ),
        }
    }
}
