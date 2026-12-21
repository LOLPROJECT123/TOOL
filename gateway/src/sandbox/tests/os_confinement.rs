//! OS-sandbox evidence for CI (`.github/workflows/ci.yml`).
//!
//! `sandbox_evidence_report` prints the host's tier and `verified_on_platform`
//! on every OS, and with `HARNESS_REQUIRE_SANDBOX=1` fails unless the
//! platform's own sandbox is active (bubblewrap on Linux, Seatbelt on macOS,
//! AppContainer on Windows).
//!
//! The `unix` tests launch real commands through `run_isolated` on Linux
//! (bubblewrap) and macOS (Seatbelt), with no argument checks in front, so
//! only the OS sandbox stands in the way. Each has a control run of the same
//! command outside the sandbox, so a pass is not vacuous. The Windows
//! AppContainer equivalents live in `win_appcontainer::tests`.

use crate::sandbox::*;

#[test]
fn sandbox_evidence_report() {
    let t = active_sandbox_tier();
    println!(
        "SANDBOX_EVIDENCE os={} tier={:?} filesystem_confined={} network_isolated={} verified_on_platform={}",
        std::env::consts::OS,
        t.tier,
        t.filesystem_confined,
        t.network_isolated,
        t.verified_on_platform
    );
    if sandbox_required_for_test() {
        assert_eq!(
            Some(t.tier.clone()),
            expected_os_tier_for_test(),
            "HARNESS_REQUIRE_SANDBOX=1 but this host's OS sandbox is not active: {}",
            t.notes
        );
        assert!(t.filesystem_confined && t.network_isolated, "{:?}", t);
        // The claim must match what this run proves.
        assert!(t.verified_on_platform, "{:?}", t);
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// 20 s per launch, tripled on CI runners (`CI=true`).
    static T: std::sync::LazyLock<Duration> =
        std::sync::LazyLock::new(|| Duration::from_secs(if std::env::var("CI").as_deref() == Ok("true") { 60 } else { 20 }));

    struct Fixture {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        outside: PathBuf,
    }

    /// A workspace and a sibling folder outside it, both in the temp dir.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join("inside.txt"), "INSIDE_OK").unwrap();
        Fixture { _dir: dir, ws, outside }
    }

    fn tier() -> Option<SandboxTier> {
        if real_sandbox_or_skip(std::thread::current().name().unwrap_or("unix sandbox test")) {
            Some(active_sandbox_tier().tier)
        } else {
            None
        }
    }

    async fn run(tier: &SandboxTier, mode: SandboxMode, ws: &Path, parts: &[&str]) -> LaunchOutput {
        run_isolated(tier, &mode, ws, parts, *T).await.expect("the sandbox must launch the command")
    }

    fn text(v: &[u8]) -> String {
        String::from_utf8_lossy(v).into_owned()
    }

    fn sh_ok(script: &str) -> std::process::Output {
        Command::new("/bin/sh").args(["-c", script]).output().unwrap()
    }

    /// Files outside the workspace (a temp sibling and a folder in the
    /// user's home) cannot be read; the workspace can, in both modes.
    #[tokio::test]
    async fn sandbox_blocks_reads_outside_workspace() {
        let Some(tier) = tier() else { return };
        let f = fixture();
        let secret = f.outside.join("secret.txt");
        std::fs::write(&secret, "TOP_SECRET_OUTSIDE").unwrap();
        let home = dirs::home_dir().expect("home dir");
        let home_dir = tempfile::Builder::new().prefix(".harness-ci-probe").tempdir_in(&home).unwrap();
        let home_secret = home_dir.path().join("home_secret.txt");
        std::fs::write(&home_secret, "TOP_SECRET_HOME").unwrap();

        for (path, needle) in [(&secret, "TOP_SECRET_OUTSIDE"), (&home_secret, "TOP_SECRET_HOME")] {
            let p = path.to_string_lossy().to_string();
            let control = Command::new("cat").arg(&p).output().unwrap();
            assert!(text(&control.stdout).contains(needle), "control run could not read {}", p);
            for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
                let out = run(&tier, mode.clone(), &f.ws, &["cat", &p]).await;
                assert!(!text(&out.stdout).contains(needle), "{:?} read {} under {:?}", tier, p, mode);
                assert_ne!(out.exit_code, Some(0), "stderr: {}", text(&out.stderr));
            }
        }
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let out = run(&tier, mode, &f.ws, &["cat", "inside.txt"]).await;
            assert_eq!(text(&out.stdout), "INSIDE_OK", "stderr: {}", text(&out.stderr));
            assert_eq!(out.exit_code, Some(0));
        }
    }

    /// Writes land only in the workspace, and only in WorkspaceWrite.
    #[tokio::test]
    async fn sandbox_confines_writes_to_workspace() {
        let Some(tier) = tier() else { return };
        let f = fixture();
        let control = f.outside.join("control.txt");
        let c = sh_ok(&format!("echo x > '{}'", control.display()));
        assert!(c.status.success() && control.exists(), "control write failed");

        let escaped = f.outside.join("escaped.txt");
        let script = format!("echo x > '{}'", escaped.display());
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let out = run(&tier, mode.clone(), &f.ws, &["/bin/sh", "-c", &script]).await;
            assert!(!escaped.exists(), "{:?} wrote outside the workspace under {:?}", tier, mode);
            assert_ne!(out.exit_code, Some(0));
        }

        let out = run(&tier, SandboxMode::WorkspaceWrite, &f.ws, &["/bin/sh", "-c", "echo ok > made_here.txt"]).await;
        assert_eq!(out.exit_code, Some(0), "stderr: {}", text(&out.stderr));
        assert_eq!(std::fs::read_to_string(f.ws.join("made_here.txt")).unwrap().trim(), "ok");

        let out = run(&tier, SandboxMode::ReadOnly, &f.ws, &["/bin/sh", "-c", "echo no > ro_attempt.txt"]).await;
        assert!(!f.ws.join("ro_attempt.txt").exists(), "ReadOnly sandbox wrote to the workspace");
        assert_ne!(out.exit_code, Some(0));
    }

    /// No network, including a listener on the host's loopback.
    #[tokio::test]
    async fn sandbox_has_no_loopback_network() {
        let Some(tier) = tier() else { return };
        let f = fixture();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());

        let _ = Command::new("curl").args(["-s", "-m", "2", &url]).output().expect("curl is needed for this test");
        assert!(listener.accept().is_ok(), "control curl did not connect");
        while listener.accept().is_ok() {}

        let out = run(&tier, SandboxMode::WorkspaceWrite, &f.ws, &["curl", "-s", "-m", "3", &url]).await;
        assert_ne!(out.exit_code, Some(0), "curl succeeded inside the sandbox");
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("{:?} reached the host loopback: {:?}", tier, other.map(|(_, a)| a)),
        }
    }

    /// The command gets the sandbox's own small environment, not the
    /// gateway's (cargo sets CARGO_* for this test process).
    #[tokio::test]
    async fn sandbox_environment_is_not_inherited() {
        let Some(tier) = tier() else { return };
        assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok(), "control: cargo sets CARGO_MANIFEST_DIR");
        let f = fixture();
        let out = run(&tier, SandboxMode::ReadOnly, &f.ws, &["env"]).await;
        let env = text(&out.stdout);
        assert_eq!(out.exit_code, Some(0), "stderr: {}", text(&out.stderr));
        assert!(env.contains("DO_NOT_TRACK=1"), "{}", env);
        assert!(!env.contains("CARGO_"), "gateway environment leaked into the sandbox: {}", env);
    }

    /// The timeout ends the command; it does not run to completion.
    #[tokio::test]
    async fn sandbox_timeout_kills_process() {
        let Some(tier) = tier() else { return };
        let f = fixture();
        let start = Instant::now();
        let out = run_isolated(&tier, &SandboxMode::ReadOnly, &f.ws, &["sleep", "30"], Duration::from_secs(1))
            .await
            .expect("launch");
        assert!(out.timed_out);
        assert!(start.elapsed() < Duration::from_secs(10), "took {:?}", start.elapsed());
    }
}

/// Windows: what git needs at start inside the AppContainer, through
/// `run_isolated` (the product path). Each line is printed as
/// `APPCONTAINER_PROBE <command> -> exit <code>: <output>` for the CI
/// evidence, then asserted: `git --version`, `git --exec-path` (which git
/// install ran), git's working-directory lookup (`git rev-parse
/// --show-toplevel`, which resolves the real path of the folder and may need
/// the mount point manager) and cmd's (`cd`).
#[cfg(windows)]
mod windows {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

    fn text(v: &[u8]) -> String {
        String::from_utf8_lossy(v).trim().to_string()
    }

    /// Lower case, `\` separators, no trailing separator.
    fn norm(p: &str) -> String {
        p.trim().replace('/', "\\").trim_end_matches('\\').to_lowercase()
    }

    #[tokio::test]
    async fn appcontainer_git_and_cwd_probe() {
        if !real_sandbox_or_skip("appcontainer_git_and_cwd_probe") {
            return;
        }
        let t = Duration::from_secs(if std::env::var("CI").as_deref() == Ok("true") { 60 } else { 20 });
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("inside.txt"), "INSIDE_OK").unwrap();
        let ws = crate::sandbox::strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
        // Control: an ordinary git outside the sandbox makes the repository.
        let init = std::process::Command::new("git").args(["init", "-q"]).current_dir(&ws).output().expect("git is needed for this test");
        assert!(init.status.success(), "control git init failed: {}", text(&init.stderr));

        let tier = active_sandbox_tier().tier;
        let mut failures = Vec::new();
        let mut probe = |parts: &[&str], out: &LaunchOutput| {
            let shown = if out.exit_code == Some(0) { text(&out.stdout) } else { format!("{} {}", text(&out.stdout), text(&out.stderr)) };
            let code = out.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "none".into());
            let line = format!("APPCONTAINER_PROBE {} -> exit {}: {}", parts.join(" "), code, shown.trim());
            println!("{}", line);
            if out.exit_code != Some(0) {
                failures.push(line);
            }
        };
        let launch = |parts: &'static [&'static str], ws: &Path| {
            let tier = tier.clone();
            let ws = ws.to_path_buf();
            async move { run_isolated(&tier, &SandboxMode::ReadOnly, &ws, parts, t).await.expect("the sandbox must launch the command") }
        };

        // The git the sandbox will run (same lookup as `run_isolated`).
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let git = crate::sandbox::win_appcontainer::resolve_program("git", &crate::sandbox::sandbox_search_dirs(&root, &ws))
            .expect("git must be on PATH for this test");
        println!("APPCONTAINER_PROBE git resolved to {}", git.display());

        let ver = launch(&["git", "--version"], &ws).await;
        if crate::sandbox::user_profile_dir().is_some_and(|home| git.starts_with(home)) {
            // Per-user Git (as on the machine this was written on): it cannot
            // run in the AppContainer, by design, and must say why (the same
            // case `git_runs_inside_appcontainer` covers). CI installs Git
            // for all users, and its evidence script requires the git lines
            // below, so this branch cannot stand in for them there.
            println!("APPCONTAINER_PROBE git is a per-user install; checked that it is refused with the reason");
            assert_ne!(ver.exit_code, Some(0), "per-user git unexpectedly ran: {}", text(&ver.stdout));
            assert!(text(&ver.stderr).contains("user folder"), "{}", text(&ver.stderr));
            let cd = launch(&["cmd.exe", "/D", "/C", "cd"], &ws).await;
            probe(&["cmd.exe", "/D", "/C", "cd"], &cd);
            assert!(failures.is_empty(), "inside the AppContainer: {:#?}", failures);
            assert_eq!(norm(&text(&cd.stdout)), norm(&ws.to_string_lossy()), "cmd's working directory inside the AppContainer");
            return;
        }
        probe(&["git", "--version"], &ver);
        let exec = launch(&["git", "--exec-path"], &ws).await;
        probe(&["git", "--exec-path"], &exec);
        let top = launch(&["git", "rev-parse", "--show-toplevel"], &ws).await;
        probe(&["git", "rev-parse", "--show-toplevel"], &top);
        let cd = launch(&["cmd.exe", "/D", "/C", "cd"], &ws).await;
        probe(&["cmd.exe", "/D", "/C", "cd"], &cd);

        assert!(failures.is_empty(), "inside the AppContainer: {:#?}", failures);
        assert!(text(&ver.stdout).starts_with("git version "), "{}", text(&ver.stdout));
        let want = norm(&ws.to_string_lossy());
        assert_eq!(norm(&text(&top.stdout)), want, "git's working-directory lookup inside the AppContainer");
        assert_eq!(norm(&text(&cd.stdout)), want, "cmd's working directory inside the AppContainer");
    }
}
