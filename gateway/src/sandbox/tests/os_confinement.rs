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

/// The command's environment holds no cargo variable of the gateway's own.
/// The hook installer settings are added for the command: each is there once,
/// with exactly its value.
pub(super) fn assert_no_gateway_env(env: &str) {
    let mut lines: Vec<&str> = env.lines().collect();
    for (name, value) in crate::sandbox::git_map::HOOK_INSTALLER_ENV {
        let ours = format!("{name}={value}");
        assert_eq!(lines.iter().filter(|l| **l == ours).count(), 1, "{ours} is not there once: {env}");
        lines.retain(|l| *l != ours);
    }
    assert!(!lines.iter().any(|l| l.contains("CARGO_")), "gateway environment leaked into the sandbox: {env}");
}

#[test]
fn only_the_hook_installer_settings_are_let_through() {
    let ours: String = crate::sandbox::git_map::HOOK_INSTALLER_ENV.map(|(n, v)| format!("{n}={v}\n")).concat();
    let passes = |env: &str| std::panic::catch_unwind(|| assert_no_gateway_env(env)).is_ok();
    assert!(passes(&format!("DO_NOT_TRACK=1\n{ours}")));
    assert!(!passes(&format!("{ours}CARGO_MANIFEST_DIR=/x\n")), "a gateway variable");
    let other = ours.replace("DONT_INSTALL_HOOKS=true", "DONT_INSTALL_HOOKS=false");
    assert!(!passes(&other), "another value");
    assert!(!passes(&format!("{ours}{ours}")), "twice");
    assert!(!passes("DO_NOT_TRACK=1\n"), "missing");
}

/// The Seatbelt profile of a run, as text: the same on every system. The
/// folders are not there, so their paths are used as given.
fn seatbelt_profile(mode: SandboxMode) -> String {
    let git = GitKept { seatbelt: "(kept git items)".into(), ..Default::default() };
    let (ws, home) = (std::path::Path::new("/not-there/project"), std::path::Path::new("/not-there/home"));
    let cmd = build_isolated_command(&SandboxTier::MacosSeatbelt, &mode, ws, &["true"], &[], Some(home), &git, &[]).unwrap().unwrap();
    let mut args = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned());
    assert_eq!(args.next().as_deref(), Some("-p"));
    args.next().unwrap()
}

#[test]
fn second_names_follow_the_read_and_write_rules_in_the_profile() {
    let data = tempfile::tempdir().unwrap();
    register_protected_dir(data.path());
    const DENY: &str = "(deny file-read-data file-link (subpath \"/Users\") (subpath \"/Volumes\") (subpath \"/private/var/folders\") (subpath \"/private/tmp\") (subpath \"/private/var/root\"))";
    let allow = |folder: &str| format!("(allow file-write* file-link (subpath \"/not-there/{folder}\"))");

    let writing = seatbelt_profile(SandboxMode::WorkspaceWrite);
    let at = |rule: &str| writing.find(rule).unwrap_or_else(|| panic!("{rule} is not in {writing}"));
    // Later rules win: denied first, then allowed in the two folders.
    assert!(at(DENY) < at(&allow("project")) && at(DENY) < at(&allow("home")), "{writing}");
    assert_eq!(writing.matches("(allow file-write* file-link ").count(), 2, "{writing}");
    assert!(writing.ends_with("(kept git items)"), "{writing}");

    // Every protected folder has both rules, before the project is allowed.
    let protected: Vec<&str> = writing.split("(deny file-read-data file-write* (subpath \"").skip(1).collect();
    assert!(!protected.is_empty(), "{writing}");
    for rest in protected {
        let folder = rest.split('"').next().unwrap();
        assert!(at(&format!("(deny file-link (subpath \"{folder}\"))")) < at(&allow("project")), "{writing}");
    }

    // A run that may not write is allowed no second name anywhere.
    let reading = seatbelt_profile(SandboxMode::ReadOnly);
    assert!(reading.contains(DENY), "{reading}");
    assert!(!reading.contains("(allow file-write* ") && !reading.contains("(allow file-link"), "{reading}");
}

/// A run with a home of its own has its temporary files there; one without is
/// given no such folder.
#[test]
fn a_run_has_its_temporary_folder_in_its_home() {
    let folder = std::path::Path::new("/not-there/project");
    let home = std::path::Path::new("/not-there/home");
    for home in [Some(home), None] {
        let cmd = build_isolated_command(&SandboxTier::MacosSeatbelt, &SandboxMode::WorkspaceWrite, folder, &["true"], &[], home, &GitKept::default(), &[]).unwrap().unwrap();
        let set = cmd.as_std().get_envs().find(|(name, _)| *name == "TMPDIR").map(|(_, value)| value);
        assert_eq!(set, home.map(|h| Some(h.as_os_str())));
    }
    // A caller's own value does not take the place of the home.
    let env = [("TMPDIR".to_string(), "/not-there/elsewhere".to_string())];
    let cmd = build_isolated_command(&SandboxTier::MacosSeatbelt, &SandboxMode::WorkspaceWrite, folder, &["true"], &env, Some(home), &GitKept::default(), &[]).unwrap().unwrap();
    let set = cmd.as_std().get_envs().find(|(name, _)| *name == "TMPDIR").map(|(_, value)| value);
    assert_eq!(set, Some(Some(home.as_os_str())));
}

/// Real runs with Seatbelt.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::path::Path;

    async fn sh(ws: &Path, home: Option<&Path>, script: &str) -> String {
        let tier = expected_os_tier_for_test().unwrap();
        let mut opts = RunOptions::new(std::time::Duration::from_secs(60));
        opts.home = home.map(Path::to_path_buf);
        let out = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, ws, &["/bin/sh", "-c", script], &opts).await.expect("launch");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[tokio::test]
    async fn a_file_the_command_may_not_read_gets_no_second_name() {
        if !real_sandbox_or_skip("a_file_the_command_may_not_read_gets_no_second_name") {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let base = resolved(t.path()).unwrap();
        let (ws, beside) = (base.join("ws"), base.join("beside"));
        for dir in [&ws, &beside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Not under a folder the general rule names, so that only the rule of
        // a protected folder stands. Removed when the test ends.
        let elsewhere = tempfile::tempdir_in("/private/var/tmp").unwrap();
        let protected = resolved(elsewhere.path()).unwrap();
        register_protected_dir(&protected);
        std::fs::write(ws.join("own"), "own\n").unwrap();
        for folder in [beside, protected] {
            let file = folder.join("file");
            std::fs::write(&file, "NOT_FOR_THE_COMMAND\n").unwrap();
            let file = file.to_string_lossy();
            // The same file, by the path of the volume it is on.
            let data = format!("/System/Volumes/Data{file}");
            assert_eq!(std::fs::read_to_string(&data).unwrap(), "NOT_FOR_THE_COMMAND\n", "{data}");
            // The controls: the test itself makes a second name and a clone,
            // by either spelling, and takes them away again.
            for from in [&*file, data.as_str()] {
                let second = folder.join("control-second");
                std::fs::hard_link(from, &second).unwrap();
                std::fs::remove_file(&second).unwrap();
                let clone = folder.join("control-clone");
                let done = std::process::Command::new("/bin/cp").arg("-c").arg(from).arg(&clone).status().unwrap();
                if !done.success() {
                    println!("EVIDENCE a_file_the_command_may_not_read_gets_no_second_name, clone of {from}: not decided on this machine");
                }
                let _ = std::fs::remove_file(&clone);
            }
            let script = format!(
                "cat '{file}'; ln '{file}' second && echo linked; cat second; cp -c '{file}' cloned; cat cloned; \
                 cat '{data}'; ln '{data}' second-data && echo linked; cat second-data; cp -c '{data}' cloned-data; cat cloned-data; \
                 mv '{file}' moved; cat moved; echo end"
            );
            assert_eq!(sh(&ws, None, &script).await, "end\n", "{file}");
            for name in ["second", "cloned", "second-data", "cloned-data", "moved"] {
                assert!(!ws.join(name).exists(), "{name} from {file}");
            }
            assert_eq!(std::fs::read_to_string(&*file).unwrap(), "NOT_FOR_THE_COMMAND\n", "{file}");
        }
        // The control: the same command works on a file of the project.
        assert_eq!(sh(&ws, None, "ln own second && echo linked; cat second; echo end").await, "linked\nown\nend\n");
    }

    /// git, cargo, pnpm and uv make second names: inside the project, and into
    /// it from the home, where their caches are.
    #[tokio::test]
    async fn second_names_inside_the_project_and_the_home_still_work() {
        if !real_sandbox_or_skip("second_names_inside_the_project_and_the_home_still_work") {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let base = resolved(t.path()).unwrap();
        let (ws, data) = (base.join("ws"), base.join("data"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        register_protected_dir(&data);
        let home = agent_home_dir(&data, "second-names").unwrap();
        // The commit is in a repository in the home: a command does not write
        // to the project's git folders.
        let script = "echo a > a && ln a b && cat b && echo c > \"$HOME/cached\" && ln \"$HOME/cached\" from-home && cat from-home \
                      && ln a \"$HOME/from-project\" && cat \"$HOME/from-project\" && ln \"$HOME/cached\" \"$HOME/again\" && cat \"$HOME/again\" \
                      && git init -q \"$HOME/r\" && cd \"$HOME/r\" && echo f > f && git add f \
                      && git -c user.name=t -c user.email=t@example.invalid commit -q -m one && git log --format=%s";
        assert_eq!(sh(&ws, Some(&home), script).await, "a\nc\na\nc\none\n");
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
        assert_no_gateway_env(&env);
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
/// `run_isolated` (the product path). Each step is printed as an
/// `APPCONTAINER_PROBE ...` line for the CI evidence, then asserted:
/// `git --version`, `git --exec-path` (which git install ran), git's
/// working-directory lookup (`git rev-parse --show-toplevel`) and cmd's
/// (`cd`). The Win32 calls behind git's lookup are probed one by one by
/// `cwd_syscall_probe_helper`, run inside the same AppContainer.
#[cfg(windows)]
mod windows {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

    /// Present in the helper's working directory only when the probe test
    /// runs it inside the AppContainer.
    const MARKER: &str = "harness-cwd-probe.marker";
    const HELPER: &str = "sandbox::tests::os_confinement::windows::cwd_syscall_probe_helper";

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
        let launch = |parts: Vec<String>| {
            let tier = tier.clone();
            let ws = ws.clone();
            async move {
                let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                run_isolated(&tier, &SandboxMode::ReadOnly, &ws, &refs, t).await.expect("the sandbox must launch the command")
            }
        };
        let cmd = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut failures = Vec::new();
        let mut probe = |parts: &[String], out: &LaunchOutput| {
            let shown = if out.exit_code == Some(0) { text(&out.stdout) } else { format!("{} {}", text(&out.stdout), text(&out.stderr)) };
            let code = out.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "none".into());
            let line = format!("APPCONTAINER_PROBE {} -> exit {}: {}", parts.join(" "), code, shown.trim());
            println!("{}", line);
            if out.exit_code != Some(0) {
                failures.push(line);
            }
        };

        // The Win32 calls behind a working-directory lookup, one by one,
        // inside the AppContainer: this test binary, copied into the
        // workspace (which the container can read), runs the helper below.
        let exe = ws.join("cwdprobe.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        std::fs::write(ws.join(MARKER), "").unwrap();
        let helper = vec![
            exe.to_string_lossy().into_owned(),
            HELPER.into(),
            "--exact".into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ];
        let sys = launch(helper).await;
        let sys_out = text(&sys.stdout);
        for l in sys_out.lines().filter(|l| l.starts_with("CWD_PROBE ")) {
            println!("APPCONTAINER_PROBE {}", l.trim_start_matches("CWD_PROBE "));
        }
        assert_eq!(sys.exit_code, Some(0), "the probe helper did not run in the AppContainer: {} {}", sys_out, text(&sys.stderr));
        assert!(sys_out.contains("CWD_PROBE done"), "the probe helper printed nothing: {} {}", sys_out, text(&sys.stderr));

        // The git the sandbox will run (same lookup as `run_isolated`).
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let git = crate::sandbox::win_appcontainer::resolve_program("git", &crate::sandbox::sandbox_search_dirs(&root, &ws))
            .expect("git must be on PATH for this test");
        println!("APPCONTAINER_PROBE git resolved to {}", git.display());

        let ver = launch(cmd(&["git", "--version"])).await;
        let per_user = crate::sandbox::user_profile_dir().is_some_and(|home| git.starts_with(home));
        if per_user {
            // Per-user Git (as on the machine this was written on): it cannot
            // run in the AppContainer, by design, and must say why (the same
            // case `git_runs_inside_appcontainer` covers). CI installs Git
            // for all users, and its evidence script requires the git lines,
            // so this branch cannot stand in for them there.
            println!("APPCONTAINER_PROBE git is a per-user install; checked that it is refused with the reason");
            assert_ne!(ver.exit_code, Some(0), "per-user git unexpectedly ran: {}", text(&ver.stdout));
            assert!(text(&ver.stderr).contains("user folder"), "{}", text(&ver.stderr));
        } else {
            probe(&cmd(&["git", "--version"]), &ver);
            let p = cmd(&["git", "--exec-path"]);
            probe(&p, &launch(p.clone()).await);
        }
        let top_cmd = cmd(&["git", "rev-parse", "--show-toplevel"]);
        let top = if per_user { None } else { Some(launch(top_cmd.clone()).await) };
        if let Some(top) = &top {
            probe(&top_cmd, top);
        }
        let cd_cmd = cmd(&["cmd.exe", "/D", "/C", "cd"]);
        let cd = launch(cd_cmd.clone()).await;
        probe(&cd_cmd, &cd);

        assert!(failures.is_empty(), "inside the AppContainer: {:#?}", failures);
        let want = norm(&ws.to_string_lossy());
        if let Some(top) = &top {
            assert!(text(&ver.stdout).starts_with("git version "), "{}", text(&ver.stdout));
            assert_eq!(norm(&text(&top.stdout)), want, "git's working-directory lookup inside the AppContainer");
        }
        assert_eq!(norm(&text(&cd.stdout)), want, "cmd's working directory inside the AppContainer");
    }

    /// Run inside the AppContainer by `appcontainer_git_and_cwd_probe` (does
    /// nothing elsewhere). Prints the result of each Win32 call git for
    /// Windows makes to find its working directory: GetCurrentDirectoryW,
    /// then GetFinalPathNameByHandleW on the folder (which asks the mount
    /// point manager for the drive letter), then its fallback
    /// GetLongPathNameW (which lists every parent folder). Also tries to
    /// open the mount point manager itself.
    #[test]
    #[ignore = "helper; run inside the AppContainer by appcontainer_git_and_cwd_probe"]
    fn cwd_syscall_probe_helper() {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        if !Path::new(MARKER).exists() {
            return;
        }
        extern "system" {
            fn GetFinalPathNameByHandleW(h: *mut std::ffi::c_void, buf: *mut u16, len: u32, flags: u32) -> u32;
            fn GetLongPathNameW(short: *const u16, long: *mut u16, len: u32) -> u32;
        }
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let last = || std::io::Error::last_os_error();
        let cwd = std::env::current_dir();
        println!("CWD_PROBE GetCurrentDirectoryW -> {:?}", cwd);
        let cwd = cwd.unwrap();
        // As git's mingw_getcwd opens it: no access rights, backup semantics.
        let dir = std::fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(&cwd);
        println!("CWD_PROBE CreateFileW(cwd, access 0, backup semantics) -> {:?}", dir.as_ref().map(|_| "ok"));
        if let Ok(dir) = &dir {
            for (flag, name) in [(0u32, "VOLUME_NAME_DOS"), (1, "VOLUME_NAME_GUID"), (2, "VOLUME_NAME_NT")] {
                let mut buf = vec![0u16; 1024];
                let n = unsafe { GetFinalPathNameByHandleW(dir.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, flag) };
                if n == 0 || n as usize >= buf.len() {
                    println!("CWD_PROBE GetFinalPathNameByHandleW({}) -> Err({})", name, last());
                } else {
                    println!("CWD_PROBE GetFinalPathNameByHandleW({}) -> Ok({})", name, String::from_utf16_lossy(&buf[..n as usize]));
                }
            }
        }
        let w: Vec<u16> = cwd.as_os_str().encode_wide().chain([0]).collect();
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetLongPathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 || n as usize >= buf.len() {
            println!("CWD_PROBE GetLongPathNameW(cwd) -> Err({})", last());
        } else {
            println!("CWD_PROBE GetLongPathNameW(cwd) -> Ok({})", String::from_utf16_lossy(&buf[..n as usize]));
        }
        let mpm = std::fs::OpenOptions::new().access_mode(0).open(r"\\.\MountPointManager");
        println!(r"CWD_PROBE open \\.\MountPointManager (access 0) -> {:?}", mpm.map(|_| "ok"));
        println!("CWD_PROBE done");
    }
}
