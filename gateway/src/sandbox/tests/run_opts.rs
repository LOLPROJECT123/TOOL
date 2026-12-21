//! `RunOptions`: caller environment, gateway-owned home, cancellation,
//! output limits and the confinement requirement. The Windows tests run
//! real AppContainer processes on temporary folders only. Each guard has a
//! test that fails when the guard is removed (see the PR's mutation table).

use crate::sandbox::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn env_of(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn caller_env_names_are_checked() {
    assert!(validate_run_env(&env_of(&[("MY_VAR", "1"), ("PORT", "3000"), ("_x9", "")])).is_ok());
    for bad in [
        "PATH", "path", "Home", "USERPROFILE", "TEMP", "TMP", "TMPDIR", "LOCALAPPDATA", "SystemRoot", "ComSpec",
        "HF_HUB_OFFLINE", "DO_NOT_TRACK", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "A=B", "A\0B", "", "1ABC", "A-B",
        "OPENAI_API_KEY", "HARNESS_TOKEN", "MY_SECRET", "GITHUB_TOKEN", "DB_PASSWORD",
    ] {
        assert!(validate_run_env(&env_of(&[(bad, "v")])).is_err(), "{:?} accepted", bad);
    }
    assert!(validate_run_env(&env_of(&[("X", "a\0b")])).is_err());
    assert!(validate_run_env(&env_of(&[("X", "1"), ("x", "2")])).is_err());
    let many: Vec<(String, String)> = (0..=MAX_RUN_ENV).map(|i| (format!("V{}", i), String::new())).collect();
    assert!(validate_run_env(&many).is_err());
}

#[test]
fn capped_buffer_keeps_the_last_bytes() {
    let mut b = CappedBuf::new(8);
    b.push(b"0123");
    b.push(b"456789");
    b.push(b"ab");
    let s = String::from_utf8(b.contents()).unwrap();
    assert!(s.ends_with("456789ab"), "{s}");
    assert!(s.starts_with("[4 earlier bytes not kept]"), "{s}");
    let mut b = CappedBuf::new(4);
    b.push(b"abcdefgh");
    assert!(String::from_utf8(b.contents()).unwrap().ends_with("efgh"));
}

#[test]
fn home_must_be_a_gateway_owned_agent_home() {
    let data = tempdir().unwrap();
    let home = agent_home_dir(data.path(), "session-1").unwrap();
    assert_eq!(home, agent_home_dir(data.path(), "session-1").unwrap(), "stable per session");
    assert_ne!(home, agent_home_dir(data.path(), "session-2").unwrap());
    assert!(validate_home(&home).is_ok());

    let elsewhere = tempdir().unwrap();
    let stray = elsewhere.path().join("x");
    std::fs::create_dir_all(&stray).unwrap();
    let nested = home.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    let root = data.path().join(AGENT_HOMES_DIR);
    let mut refused: Vec<PathBuf> = vec![stray, nested, root, data.path().to_path_buf(), data.path().join("missing")];
    if let Some(profile) = dirs::home_dir() {
        refused.push(profile);
    }
    for p in refused {
        assert!(validate_home(&p).is_err(), "{} accepted as a home", p.display());
    }
}

fn shell_mkdir(target: &Path) -> Vec<String> {
    if cfg!(target_os = "windows") {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![format!(r"{}\System32\cmd.exe", root), "/C".into(), "mkdir".into(), target.to_string_lossy().into()]
    } else {
        vec!["/bin/mkdir".into(), target.to_string_lossy().into()]
    }
}

/// require_confinement: the policy-only fallback is refused and nothing
/// runs. The control run without the flag shows the command itself works.
#[tokio::test]
async fn unconfined_fallback_is_refused_when_confinement_is_required() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let marker = ws.join("ran_unconfined");
    let argv = shell_mkdir(&marker);
    let parts: Vec<&str> = argv.iter().map(String::as_str).collect();
    let mut o = RunOptions::new(Duration::from_secs(20));
    o.require_confinement = true;
    let r = run_isolated_opts(&SandboxTier::PolicyOnlyFallback, &SandboxMode::WorkspaceWrite, &ws, &parts, &o).await;
    assert!(r.is_err(), "fallback ran: {:?}", r);
    assert!(!marker.exists(), "the command ran without an OS sandbox");

    o.require_confinement = false;
    let r = run_isolated_opts(&SandboxTier::PolicyOnlyFallback, &SandboxMode::WorkspaceWrite, &ws, &parts, &o).await;
    assert!(r.is_ok(), "control: {:?}", r);
    assert!(marker.exists(), "control: the same command runs when confinement is not required");
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use crate::sandbox::win_appcontainer::{new_run_name, profile_exists, recover_stale_runs, AppContainer, RunScope};

    struct Fx {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        data: PathBuf,
        journal: PathBuf,
    }

    fn fx() -> Fx {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let ws = std::fs::canonicalize(&ws).map(|p| strip_verbatim_prefix(&p)).unwrap();
        let journal = dir.path().join("journal");
        Fx { _dir: dir, ws, data, journal }
    }

    fn cmd_exe() -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{}\System32\cmd.exe", root)
    }

    fn text(v: &[u8]) -> String {
        String::from_utf8_lossy(v).into_owned()
    }

    fn assert_cleaned(profile: &str, f: &Fx, home: &Path) {
        assert!(!profile_exists(profile), "profile {} left", profile);
        assert!(!f.journal.join(format!("{}.run", profile)).exists(), "journal entry left");
        let c = AppContainer::derive(profile).unwrap();
        assert!(!c.is_granted_on(&f.ws), "workspace ACE left");
        assert!(!c.is_granted_on(home), "home ACE left");
    }

    /// Number of live cmd.exe processes whose command line contains `marker`.
    fn count_cmd_with(marker: &str) -> usize {
        let script = format!(
            "@(Get-CimInstance Win32_Process -Filter \"Name='cmd.exe'\" | Where-Object {{ $_.CommandLine -like '*{}*' }}).Count",
            marker
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .expect("powershell");
        text(&out.stdout).trim().parse().unwrap_or(usize::MAX)
    }

    /// Caller variables reach the command; the gateway's own environment
    /// (here a secret-named variable) does not. Reserved names are refused
    /// before anything runs.
    #[test]
    fn env_is_visible_and_parent_secret_is_not() {
        let f = fx();
        std::env::set_var("HARNESS_RUNOPTS_PARENT_TOKEN", "parent-secret-value-8812");
        let p = new_run_name();
        let mut o = RunOptions::new(Duration::from_secs(30));
        o.env = env_of(&[("BG_VISIBLE", "visible-4471")]);
        let cmd = cmd_exe();
        let out = launch_in_appcontainer_opts(&f.journal, &p, &SandboxMode::ReadOnly, &f.ws, &[&cmd, "/C", "set"], &o)
            .expect("launch");
        let s = text(&out.stdout);
        assert!(s.contains("BG_VISIBLE=visible-4471"), "{s}");
        assert!(!s.contains("parent-secret-value-8812") && !s.contains("HARNESS_RUNOPTS_PARENT_TOKEN"), "{s}");
        assert!(!profile_exists(&p));

        let marker = f.ws.join("reserved_ran");
        for key in ["PATH", "USERPROFILE", "LD_PRELOAD", "GITHUB_TOKEN"] {
            o.env = env_of(&[(key, "x")]);
            let p = new_run_name();
            let m = marker.to_string_lossy().to_string();
            let r = launch_in_appcontainer_opts(&f.journal, &p, &SandboxMode::WorkspaceWrite, &f.ws, &[&cmd, "/C", "mkdir", &m], &o);
            assert!(r.is_err(), "{key} accepted");
            assert!(!marker.exists(), "{key}: the command ran");
            assert!(!profile_exists(&p));
        }
    }

    /// The home is writable by the command, HOME points at it, and its ACE
    /// is removed when the run ends.
    #[test]
    fn home_is_writable_and_revoked_after_the_run() {
        let f = fx();
        let home = agent_home_dir(&f.data, "home-test").unwrap();
        let p = new_run_name();
        let mut o = RunOptions::new(Duration::from_secs(30));
        o.home = Some(home.clone());
        let made = home.join("made");
        let cmd = cmd_exe();
        let line = format!("mkdir {} & echo HOME=%HOME%", made.display());
        let out = launch_in_appcontainer_opts(&f.journal, &p, &SandboxMode::WorkspaceWrite, &f.ws, &[&cmd, "/C", &line], &o)
            .expect("launch");
        assert_eq!(out.exit_code, Some(0), "{} {}", text(&out.stdout), text(&out.stderr));
        assert!(made.is_dir(), "the command could not write its home");
        assert!(
            text(&out.stdout).to_lowercase().contains(&format!("home={}", home.display()).to_lowercase()),
            "{}",
            text(&out.stdout)
        );
        assert_cleaned(&p, &f, &home);
    }

    /// Cancel ends the command and the grandchild it started, promptly,
    /// and the home ACE is removed afterwards.
    #[test]
    fn cancel_kills_the_whole_tree_and_revokes_the_home() {
        let f = fx();
        let home = agent_home_dir(&f.data, "cancel-test").unwrap();
        let n = 1_900_000_000u64 + (uuid::Uuid::new_v4().as_u128() % 90_000_000) as u64;
        let marker = format!("(1,1,{})", n);
        let line = format!("start /b cmd /C for /L %i in {m} do @rem & for /L %j in {m} do @rem", m = marker);
        let p = new_run_name();
        let mut o = RunOptions::new(Duration::from_secs(120));
        o.home = Some(home.clone());
        let cancel = o.cancel.clone();
        let m2 = marker.clone();
        let watcher = std::thread::spawn(move || {
            let t = Instant::now();
            let mut seen = 0;
            while t.elapsed() < Duration::from_secs(30) {
                seen = count_cmd_with(&m2);
                if seen >= 2 && seen != usize::MAX {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            cancel.store(true, Ordering::SeqCst);
            (seen, Instant::now())
        });
        let cmd = cmd_exe();
        let t0 = Instant::now();
        let out = launch_in_appcontainer_opts(&f.journal, &p, &SandboxMode::WorkspaceWrite, &f.ws, &[&cmd, "/C", &line], &o)
            .expect("launch");
        let returned = Instant::now();
        let (seen, cancelled_at) = watcher.join().unwrap();
        let elapsed = t0.elapsed();
        // The job is ended within one 50 ms wait slice plus the kill; 3 s is
        // generous. (Without the cancel path the 5 s post-kill wait alone
        // exceeds it.)
        assert!(returned.duration_since(cancelled_at) < Duration::from_secs(3), "returned {:?} after cancel", returned.duration_since(cancelled_at));
        assert!(seen >= 2 && seen != usize::MAX, "command and grandchild were not both running before cancel ({seen})");
        assert!(out.cancelled && !out.timed_out, "{:?}", out);
        assert!(elapsed < Duration::from_secs(60), "cancel took {:?}", elapsed);
        assert_eq!(count_cmd_with(&marker), 0, "a process of the cancelled run is still alive");
        assert_cleaned(&p, &f, &home);
    }

    /// The drop guard: dropping the run future (an aborted task) still
    /// stops the command, because `run_isolated_opts` sets the cancel flag.
    #[tokio::test]
    async fn dropping_the_run_cancels_it() {
        let f = fx();
        let n = 1_900_000_000u64 + (uuid::Uuid::new_v4().as_u128() % 90_000_000) as u64;
        let marker = format!("(1,1,{})", n);
        let line = format!("for /L %i in {} do @rem", marker);
        let o = RunOptions::new(Duration::from_secs(120));
        let cancel = o.cancel.clone();
        let cmd = cmd_exe();
        let ws = f.ws.clone();
        let task = tokio::spawn(async move {
            let parts = [cmd.as_str(), "/C", line.as_str()];
            run_isolated_opts(&SandboxTier::WindowsAppContainer, &SandboxMode::WorkspaceWrite, &ws, &parts, &o).await
        });
        let t = Instant::now();
        while count_cmd_with(&marker) == 0 && t.elapsed() < Duration::from_secs(30) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(count_cmd_with(&marker), 1, "the command did not start");
        task.abort();
        let _ = task.await;
        assert!(cancel.load(Ordering::SeqCst), "dropping the run did not set the cancel flag");
        let t = Instant::now();
        while count_cmd_with(&marker) != 0 && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(200));
        }
        assert_eq!(count_cmd_with(&marker), 0, "the command outlived its dropped run");
    }

    /// Output beyond the limit is dropped (oldest first) while the pipe keeps
    /// draining, so the command finishes instead of blocking.
    #[test]
    fn output_is_capped_and_the_command_does_not_block() {
        let f = fx();
        let p = new_run_name();
        let mut o = RunOptions::new(Duration::from_secs(60));
        o.max_output = 4096;
        let cmd = cmd_exe();
        let line = "for /L %i in (1,1,6000) do @echo 0123456789012345678901234567890123456789";
        let out = launch_in_appcontainer_opts(&f.journal, &p, &SandboxMode::ReadOnly, &f.ws, &[&cmd, "/C", line], &o)
            .expect("launch");
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.timed_out);
        assert!(out.stdout.len() <= 4096 + 64, "{} bytes kept", out.stdout.len());
        assert!(text(&out.stdout).contains("earlier bytes not kept"));
        assert!(!profile_exists(&p));
    }

    /// A run that dies mid-way (gateway crash) leaves its home ACE; the next
    /// start's recovery removes it, like the workspace's.
    #[test]
    fn crashed_run_home_ace_is_recovered() {
        let f = fx();
        let home = agent_home_dir(&f.data, "crash-test").unwrap();
        let p = new_run_name();
        let mut scope = RunScope::begin_with(&f.journal, &p, &f.ws, &[home.clone()]).unwrap();
        scope.grant(true).unwrap();
        let c = AppContainer::derive(&p).unwrap();
        assert!(c.is_granted_on(&home) && c.is_granted_on(&f.ws));
        scope.simulate_crash();
        assert!(c.is_granted_on(&home), "crash simulation cleaned up");
        let log = recover_stale_runs(&f.journal);
        assert!(!c.is_granted_on(&home), "home ACE survived recovery: {:?}", log);
        assert!(!c.is_granted_on(&f.ws));
        assert!(!profile_exists(&p));
    }
}

#[test]
fn bg_readonly_rule_excludes_git_and_env() {
    let cmd = |argv: &[&str], env: &[(&str, &str)]| {
        serde_json::to_string(&BgCommand {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            timeout_secs: 10,
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        })
        .unwrap()
    };
    assert!(bg_command_is_readonly(&cmd(&["echo", "hi"], &[])));
    assert!(bg_command_is_readonly(&cmd(&["ls"], &[])));
    for argv in [&["git", "status"][..], &["git", "log"], &["git", "diff"], &["GIT", "status"]] {
        assert!(!bg_command_is_readonly(&cmd(argv, &[])), "{argv:?}");
    }
    assert!(!bg_command_is_readonly(&cmd(&["echo", "hi"], &[("FOO", "1")])));
    assert!(!bg_command_is_readonly(&cmd(&["git", "status"], &[("GIT_CONFIG_COUNT", "1")])));
}
