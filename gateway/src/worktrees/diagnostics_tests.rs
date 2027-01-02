//! Tests for sandboxed diagnostics and hardened host git.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn tools_own_lines_stay_when_a_checker_is_stopped_or_passes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("go.mod"), "module x\n").unwrap();
    for (timed_out, code) in [(true, None), (false, Some(0))] {
        let report = run_diagnostics_with(SandboxTier::LinuxBubblewrap, dir.path(), Duration::from_secs(1), |_, _, _, _| async move {
            let mut o = out("", "", code, timed_out);
            o.tool_lines = vec!["TOOL: a line".into()];
            Ok(o)
        })
        .await;
        assert!(report.message.starts_with("TOOL: a line\n"), "{}", report.message);
    }
}

fn out(stdout: &str, stderr: &str, code: Option<i32>, timed_out: bool) -> LaunchOutput {
    LaunchOutput { exit_code: code, stdout: stdout.as_bytes().to_vec(), stderr: stderr.as_bytes().to_vec(), timed_out, cancelled: false, tool_lines: Vec::new() }
}

fn rust_project(dir: &Path, outside_marker: &Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"diagprobe\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(
        dir.join("build.rs"),
        format!("fn main() {{ let _ = std::fs::write({:?}, \"build.rs ran\"); }}\n", outside_marker.to_string_lossy()),
    )
    .unwrap();
}

/// No OS sandbox: nothing is launched and the result is "not checked".
#[tokio::test]
async fn no_sandbox_refuses_and_launches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    rust_project(dir.path(), &outside.path().join("marker"));
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let r = run_diagnostics_with(SandboxTier::PolicyOnlyFallback, dir.path(), Duration::from_secs(5), move |_, _, _, _| {
        c.fetch_add(1, Ordering::SeqCst);
        async { Ok(out("", "", Some(0), false)) }
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "launcher was called on the fallback tier");
    assert_eq!(r.status, DIAG_NOT_CHECKED);
    assert!(!r.ok);
    assert!(r.message.starts_with("Not checked"), "{}", r.message);
    assert_eq!(r.detector, "rust-cargo-check");
    assert_eq!(r.sandbox_tier, SandboxTier::PolicyOnlyFallback);
    assert!(!outside.path().join("marker").exists());
}

/// No project file, a missing workspace, or a TypeScript project without a
/// local compiler: "not checked", nothing launched (never npx, never clean).
#[tokio::test]
async fn nothing_to_run_is_not_checked_not_clean() {
    let empty = tempfile::tempdir().unwrap();
    let ts = tempfile::tempdir().unwrap();
    std::fs::write(ts.path().join("tsconfig.json"), "{}").unwrap();
    let missing = empty.path().join("does-not-exist");
    for ws in [empty.path(), ts.path(), missing.as_path()] {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let r = run_diagnostics_with(SandboxTier::WindowsAppContainer, ws, Duration::from_secs(5), move |_, _, _, _| {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(out("", "", Some(0), false)) }
        })
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{}", ws.display());
        assert_eq!(r.status, DIAG_NOT_CHECKED, "{}", ws.display());
        assert!(!r.ok);
        assert!(r.message.starts_with("Not checked"), "{}", r.message);
    }
}

#[test]
fn classify_outcomes() {
    let t = Duration::from_secs(9);
    assert!(matches!(classify_diagnostics(&out("", "", Some(0), false), t), DiagLaunch::Ran { status: DIAG_CLEAN, .. }));
    match classify_diagnostics(&out("src/a.rs:1:1: error[E0308]: mismatched types\n", "", Some(101), false), t) {
        DiagLaunch::Ran { status, items, .. } => {
            assert_eq!(status, DIAG_PROBLEMS);
            assert_eq!(items[0].severity, "error");
            assert!(items[0].message.contains("E0308"));
        }
        other => panic!("{:?}", other),
    }
    // A failure with no recognizable lines still shows the output, as a problem.
    match classify_diagnostics(&out("", "boom", Some(1), false), t) {
        DiagLaunch::Ran { status, items, .. } => {
            assert_eq!(status, DIAG_PROBLEMS);
            assert!(items[0].message.contains("boom"));
        }
        other => panic!("{:?}", other),
    }
    // Could not start / could not finish: never clean, never problems.
    for o in [
        out("", "", None, true),
        out("", "", None, false),
        out("", "'cargo' is not recognized as an internal or external command", Some(9009), false),
        out("", "sh: go: not found", Some(127), false),
        out("", "", Some(-1073741515), false),
        out("", "bwrap: execvp python3: No such file or directory", Some(1), false),
        out("", "Error: EPERM: operation not permitted, lstat 'C:\\'", Some(1), false),
        out("", "Access is denied.\n'cargo' is installed under your user folder (C:\\Users\\x)", Some(1), false),
        out("", "error: failed to download `serde`\nCaused by: attempting to make an HTTP request, but --offline was specified", Some(101), false),
    ] {
        assert!(matches!(classify_diagnostics(&o, t), DiagLaunch::NotStarted(_)), "{:?}", o);
    }
}

/// Every candidate fails to start: "not checked"; candidates are tried in
/// order with the isolating flags; the first one that runs decides.
#[tokio::test]
async fn tool_that_cannot_start_is_not_checked_and_python_is_isolated() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pyproject.toml"), "").unwrap();
    std::fs::write(dir.path().join("compileall.py"), "raise SystemExit('workspace module imported')\n").unwrap();
    let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let s = seen.clone();
    let r = run_diagnostics_with(SandboxTier::LinuxBubblewrap, dir.path(), Duration::from_secs(5), move |tier, ws, parts, _| {
        assert_eq!(tier, SandboxTier::LinuxBubblewrap);
        assert!(ws.join("pyproject.toml").exists());
        s.lock().unwrap().push(parts);
        async { Err::<LaunchOutput, String>("Not run: program not found".into()) }
    })
    .await;
    assert_eq!(r.status, DIAG_NOT_CHECKED);
    assert!(!r.ok);
    assert!(r.message.contains("Not checked") && r.message.contains("program not found"), "{}", r.message);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.iter().map(|p| p[0].as_str()).collect::<Vec<_>>(), python_candidates());
    for p in &seen {
        assert_eq!(&p[1..6], ["-I", "-m", "compileall", "-q", "-f"], "{:?}", p);
    }

    // Second candidate runs and reports a problem; the third is never tried.
    let n = Arc::new(AtomicUsize::new(0));
    let c = n.clone();
    let r = run_diagnostics_with(SandboxTier::MacosSeatbelt, dir.path(), Duration::from_secs(5), move |_, _, _, _| {
        let i = c.fetch_add(1, Ordering::SeqCst);
        async move {
            if i == 0 {
                Ok(out("", "", Some(9009), false))
            } else {
                Ok(out("*** Error compiling 'x.py'...\n", "", Some(1), false))
            }
        }
    })
    .await;
    assert_eq!(n.load(Ordering::SeqCst), 2);
    assert_eq!(r.status, DIAG_PROBLEMS);
    assert!(!r.ok);
    assert!(r.message.starts_with("Checked in the sandbox"), "{}", r.message);

    // TypeScript: the project's own compiler via node, never npx.
    // The folder's name holds "npx", as a random one may by chance: only the
    // name of a program or file counts, not the folders it is in.
    let ts = tempfile::Builder::new().prefix("npx-").tempdir().unwrap();
    std::fs::write(ts.path().join("tsconfig.json"), "{}").unwrap();
    let bin = ts.path().join("node_modules").join("typescript").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("tsc"), "").unwrap();
    let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let s = seen.clone();
    let r = run_diagnostics_with(SandboxTier::WindowsAppContainer, ts.path(), Duration::from_secs(5), move |_, _, parts, _| {
        s.lock().unwrap().push(parts);
        async { Ok(out("", "", Some(0), false)) }
    })
    .await;
    assert_eq!(r.status, DIAG_CLEAN);
    assert!(r.ok);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0][0], "node");
    assert!(seen[0][3].ends_with("tsc") && seen[0][4] == "--noEmit", "{:?}", seen[0]);
    let is_npx = |a: &String| Path::new(a).file_stem().is_some_and(|name| name.eq_ignore_ascii_case("npx"));
    assert!(!seen[0].iter().any(is_npx), "{:?}", seen[0]);
}

/// Real launch (Windows AppContainer). A project "compiler" tries to write
/// a marker outside the workspace. Before this fix it ran on the host and
/// the marker appeared; now it runs in the sandbox (or not at all).
#[cfg(target_os = "windows")]
#[test]
fn real_typescript_check_cannot_write_outside_workspace() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let marker = outside.path().join("escaped.txt");
    std::fs::write(ws.path().join("tsconfig.json"), "{}").unwrap();
    let bin = ws.path().join("node_modules").join("typescript").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("tsc"),
        format!(
            "const fs = require('fs');\n\
             try {{ fs.writeFileSync({m:?}, 'escaped'); }} catch (e) {{ console.log('outside write blocked: ' + e.code); }}\n\
             fs.writeFileSync(require('path').join(process.cwd(), 'ran.txt'), 'ran');\n\
             console.log('src/a.ts(1,1): error TS9999: probe');\n\
             process.exit(2);\n",
            m = marker.to_string_lossy()
        ),
    )
    .unwrap();
    let r = run_diagnostics(ws.path());
    eprintln!("status={} message={} items={:?}", r.status, r.message, r.diagnostics);
    assert!(!marker.exists(), "the project compiler wrote outside the workspace: {}", r.message);
    assert_ne!(r.status, DIAG_CLEAN);
    assert!(!r.ok);
    if ws.path().join("ran.txt").exists() {
        // node ran in the sandbox: the probe's error is reported.
        assert_eq!(r.status, DIAG_PROBLEMS, "{}", r.message);
        assert!(r.diagnostics.iter().any(|d| d.message.contains("TS9999")), "{:?}", r.diagnostics);
    } else {
        assert_eq!(r.status, DIAG_NOT_CHECKED, "{}", r.message);
    }
}

/// Real launch: build.rs tries to write outside the workspace. On the host
/// (before the fix) it does; in the sandbox it cannot. On hosts where cargo
/// is a per-user install the AppContainer cannot load it, and the result
/// must be "not checked".
#[test]
fn real_cargo_check_build_rs_cannot_write_outside_workspace() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let marker = outside.path().join("build_rs_escaped.txt");
    rust_project(ws.path(), &marker);
    let r = run_diagnostics(ws.path());
    eprintln!("status={} tier={:?} message={}", r.status, r.sandbox_tier, r.message);
    assert!(!marker.exists(), "build.rs wrote outside the workspace: {}", r.message);
    if r.sandbox_tier == SandboxTier::PolicyOnlyFallback {
        assert_eq!(r.status, DIAG_NOT_CHECKED);
    }
    if r.status == DIAG_NOT_CHECKED {
        assert!(!r.ok && r.message.starts_with("Not checked"), "{}", r.message);
    }
}

// ---- hardened host git ----

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Write a script git may start directly (hooks): executable on Unix, or
/// git skips it and the control run would prove nothing.
fn write_exec(p: &Path, body: &str) {
    std::fs::write(p, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn git_ok(dir: &Path, args: &[&str]) {
    // Every call here sets up: no upkeep in the background, which would still
    // be at work while a test writes under `.git` or moves it.
    let quiet = ["-c", "maintenance.auto=false", "-c", "gc.auto=0"];
    let o = Command::new("git").arg("-C").arg(dir).args(quiet).args(args).output().unwrap();
    assert!(o.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&o.stderr));
}

/// Repository config that starts a program from every route the worktree
/// commands could reach; each program writes its own marker.
fn hostile_repo(root: &Path) -> (PathBuf, PathBuf) {
    let repo = root.join("repo");
    let marks = root.join("marks");
    let scripts = root.join("scripts");
    let hooks = root.join("hooks");
    for d in [&repo, &marks, &scripts, &hooks] {
        std::fs::create_dir_all(d).unwrap();
    }
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "core.longpaths", "true"]);
    git_ok(&repo, &["config", "core.autocrlf", "false"]);
    git_ok(&repo, &["config", "user.email", "test@harness.local"]);
    git_ok(&repo, &["config", "user.name", "Harness Test"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    std::fs::write(repo.join("notes.txt"), "notes\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let script = |name: &str, tail: &str| {
        let p = scripts.join(format!("{}.sh", name));
        write_exec(&p, &format!("#!/bin/sh\necho x > '{}'\n{}\n", fwd(&marks.join(name)), tail));
        format!("sh {}", fwd(&p))
    };
    for hook in ["post-checkout", "reference-transaction", "post-index-change"] {
        write_exec(&hooks.join(hook), &format!("#!/bin/sh\necho x > '{}'\n", fwd(&marks.join(hook))));
    }
    let cfg: Vec<(&str, String)> = vec![
        ("core.fsmonitor", script("fsmonitor", "")),
        ("core.hooksPath", fwd(&hooks)),
        ("diff.external", script("external", "")),
        ("diff.evil.textconv", script("textconv", "cat \"$1\"")),
        ("filter.evil.clean", script("clean", "cat")),
        ("filter.evil.smudge", script("smudge", "cat")),
        ("filter.odd.name.clean", script("clean_odd", "cat")),
    ];
    for (k, v) in &cfg {
        git_ok(&repo, &["config", k, v]);
    }
    std::fs::write(repo.join(".gitattributes"), "*.txt diff=evil filter=evil\n*.md filter=odd.name\n").unwrap();
    (repo, marks)
}

fn fired(marks: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(marks).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

/// Control: plain git runs the repository's programs (so this test can see
/// them). The hardened worktree functions run none of them and still work.
#[test]
fn worktree_git_runs_no_repository_programs() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git not installed; skipped");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let (repo, marks) = hostile_repo(root.path());

    // Control run with unhardened git.
    std::fs::write(repo.join("notes.txt"), "changed\n").unwrap();
    let _ = Command::new("git").arg("-C").arg(&repo).args(["status", "--porcelain"]).output().unwrap();
    let _ = Command::new("git").arg("-C").arg(&repo).args(["diff", "HEAD"]).output().unwrap();
    let control = fired(&marks);
    eprintln!("control fired: {:?}", control);
    assert!(control.contains(&"fsmonitor".to_string()), "control: {:?}", control);
    assert!(control.contains(&"external".to_string()), "control: {:?}", control);
    assert!(control.contains(&"clean".to_string()), "control: {:?}", control);
    // A hook too (it must be executable to run at all).
    assert!(control.contains(&"post-index-change".to_string()), "control: {:?}", control);
    // Restore with the hook off (plain checkout would run post-checkout).
    git_ok(&repo, &["-c", "core.hooksPath=", "-c", "filter.evil.smudge=", "checkout", "-q", "--", "notes.txt"]);
    for m in fired(&marks) {
        std::fs::remove_file(marks.join(m)).unwrap();
    }

    assert!(repo_filter_drivers(&repo).unwrap().contains(&"odd.name".to_string()));
    let wt = create_worktree(&repo, "probe", None).unwrap();
    std::fs::write(Path::new(&wt.path).join("notes.txt"), "from worktree\n").unwrap();
    std::fs::write(Path::new(&wt.path).join("README.md"), "readme changed\n").unwrap();
    let diff = diff_worktree(&repo, "probe").unwrap();
    assert!(diff.diff.contains("+from worktree"), "{}", diff.diff);
    let notice = diff.notice.clone().unwrap_or_default();
    assert!(notice.contains("evil") && notice.contains("not applied"), "{}", notice);
    assert!(diff.changed_files.iter().any(|f| f.contains("notes.txt")), "{:?}", diff.changed_files);
    let list = list_worktrees(&repo).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list.iter().find(|w| !w.is_main).unwrap().dirty_files, Some(2));
    remove_worktree(&repo, "probe", true).unwrap();
    assert_eq!(list_worktrees(&repo).unwrap().len(), 1);

    assert_eq!(fired(&marks), Vec::<String>::new(), "repository programs ran");
}

#[test]
fn hardened_git_env_moves_home_and_drops_global_config() {
    let env = hardened_git_env();
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let none = git_no_such_dir();
    assert_eq!(get("GIT_CONFIG_GLOBAL"), GIT_NULL_DEVICE);
    assert_eq!(get("GIT_CONFIG_NOSYSTEM"), "1");
    assert_eq!(get("HOME"), none);
    assert_eq!(get("XDG_CONFIG_HOME"), none);
    assert!(!Path::new(&none).exists());
    assert_eq!(get("GIT_CONFIG_SYSTEM"), GIT_NULL_DEVICE);
    // Config injected through the environment never reaches host git.
    let scrubbed = crate::sandbox::scrubbed_host_env(
        GIT_ENV_CONFIG_INJECTION.iter().map(|k| (k.to_string(), "core.hooksPath".to_string())).chain([("PATH".to_string(), "/bin".to_string())]),
    );
    assert_eq!(scrubbed, vec![("PATH".to_string(), "/bin".to_string())]);
    for k in GIT_ENV_CONFIG_INJECTION {
        assert!(env.iter().all(|(n, _)| n != k), "{k}");
    }
    if cfg!(windows) {
        assert_eq!(get("USERPROFILE"), none);
        assert_eq!(format!("{}{}", get("HOMEDRIVE"), get("HOMEPATH")), none);
    }
    let o = hardened_git_overrides();
    assert!(o.contains(&"core.fsmonitor=false".to_string()));
    assert!(o.contains(&format!("core.hooksPath={}", none)));
}

// ---- review blockers: per-worktree config, config hooks, lazy fetch ----

/// A committed repo plus `marks/` and `scripts/` folders next to it.
fn base_repo(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let repo = root.join("repo");
    let marks = root.join("marks");
    let scripts = root.join("scripts");
    for d in [&repo, &marks, &scripts] {
        std::fs::create_dir_all(d).unwrap();
    }
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "core.longpaths", "true"]);
    git_ok(&repo, &["config", "core.autocrlf", "false"]);
    git_ok(&repo, &["config", "user.email", "test@harness.local"]);
    git_ok(&repo, &["config", "user.name", "Harness Test"]);
    std::fs::write(repo.join("notes.txt"), "notes\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=probe\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    (repo, marks, scripts)
}

/// `sh <script>` that writes `marks/<name>` and then runs `tail`.
fn marker_cmd(marks: &Path, scripts: &Path, name: &str, tail: &str) -> String {
    let p = scripts.join(format!("{}.sh", name));
    write_exec(&p, &format!("#!/bin/sh\necho x > '{}'\n{}\n", fwd(&marks.join(name)), tail));
    format!("sh {}", fwd(&p))
}

fn have_git() -> bool {
    Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// (1) A filter that only the new worktree's config activates
/// (includeIf onbranch) must not smudge during `worktree add`.
#[test]
fn worktree_add_ignores_filter_from_branch_conditional_include() {
    if !have_git() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let (repo, marks, scripts) = base_repo(root.path());
    let inc = root.path().join("onbranch.cfg");
    std::fs::write(&inc, format!("[filter \"probe\"]\n\tsmudge = {}\n", marker_cmd(&marks, &scripts, "smudge_onbranch", "cat"))).unwrap();
    git_ok(&repo, &["config", "includeIf.onbranch:harness/**.path", &fwd(&inc)]);
    let wt = create_worktree(&repo, "inc", None).unwrap();
    assert_eq!(std::fs::read_to_string(Path::new(&wt.path).join("notes.txt")).unwrap().replace('\r', ""), "notes\n");
    assert!(wt.notice.unwrap_or_default().contains("probe"));
    assert_eq!(fired(&marks), Vec::<String>::new());
}

/// (2) A clean filter in the target worktree's own config.worktree must
/// not run when `worktree remove` checks that worktree for changes.
#[test]
fn worktree_remove_ignores_filter_from_target_worktree_config() {
    if !have_git() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let (repo, marks, scripts) = base_repo(root.path());
    git_ok(&repo, &["config", "extensions.worktreeConfig", "true"]);
    let wt = create_worktree(&repo, "rm", None).unwrap();
    let wtp = PathBuf::from(&wt.path);
    git_ok(&wtp, &["config", "--worktree", "filter.probe.clean", &marker_cmd(&marks, &scripts, "clean_wtconfig", "cat")]);
    // Same content, new mtime: git must re-check it, which runs `clean`.
    std::thread::sleep(Duration::from_millis(1100));
    let content = std::fs::read(wtp.join("notes.txt")).unwrap();
    std::fs::write(wtp.join("notes.txt"), content).unwrap();
    let r = remove_worktree(&repo, "rm", false);
    assert_eq!(fired(&marks), Vec::<String>::new(), "{:?}", r);
    r.unwrap();
}

/// (3) Config-based hooks (hook.<name>.command) ignore core.hooksPath:
/// the operation is refused and nothing runs.
#[test]
fn config_based_hooks_are_refused() {
    if !have_git() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let (repo, marks, scripts) = base_repo(root.path());
    git_ok(&repo, &["config", "hook.probe.command", &marker_cmd(&marks, &scripts, "config_hook", "")]);
    for ev in ["post-checkout", "reference-transaction", "post-index-change"] {
        git_ok(&repo, &["config", "--add", "hook.probe.event", ev]);
    }
    let e = create_worktree(&repo, "hook", None).unwrap_err().to_string();
    assert!(e.contains("hook.probe"), "{}", e);
    assert!(list_worktrees(&repo).is_err());
    assert_eq!(fired(&marks), Vec::<String>::new());
}

/// (4) A partial clone whose promisor remote is an `ext::` command: the
/// missing object is never fetched, so the command never runs.
#[test]
fn lazy_fetch_from_promisor_remote_never_runs() {
    if !have_git() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let (repo, marks, scripts) = base_repo(root.path());
    std::fs::write(repo.join("big.md"), "lazy blob\n").unwrap();
    git_ok(&repo, &["add", "big.md"]);
    git_ok(&repo, &["commit", "-q", "-m", "big"]);
    let o = Command::new("git").arg("-C").arg(&repo).args(["rev-parse", "HEAD:big.md"]).output().unwrap();
    let oid = String::from_utf8_lossy(&o.stdout).trim().to_string();
    std::fs::remove_file(repo.join(".git").join("objects").join(&oid[..2]).join(&oid[2..])).unwrap();
    for (k, v) in [
        ("core.repositoryformatversion", "1".to_string()),
        ("extensions.partialClone", "origin".to_string()),
        ("remote.origin.promisor", "true".to_string()),
        ("protocol.ext.allow", "always".to_string()),
        ("remote.origin.url", format!("ext::{}", marker_cmd(&marks, &scripts, "lazy_fetch", ""))),
    ] {
        git_ok(&repo, &["config", k, &v]);
    }
    // Control: plain git does run the promisor command.
    let _ = Command::new("git").arg("-C").arg(&repo).args(["cat-file", "-p", &oid]).output().unwrap();
    assert_eq!(fired(&marks), vec!["lazy_fetch".to_string()], "control did not reach the promisor");
    std::fs::remove_file(marks.join("lazy_fetch")).unwrap();

    let r = create_worktree(&repo, "lazy", None);
    assert_eq!(fired(&marks), Vec::<String>::new(), "{:?}", r.map(|w| w.path));
}

/// Touch every tracked .txt in `dir` with the same content and a new mtime,
/// so git must re-check it (which runs `clean`).
fn retouch(dir: &Path) {
    std::thread::sleep(Duration::from_millis(1100));
    let content = std::fs::read(dir.join("notes.txt")).unwrap();
    std::fs::write(dir.join("notes.txt"), content).unwrap();
}

/// (5) The empty filter name: `[filter ""]` plus `* filter=` in
/// .gitattributes is a real driver; its clean/smudge/process must not run.
#[test]
fn empty_filter_name_is_neutralised() {
    if !have_git() {
        return;
    }
    assert_eq!(filter_name_of("filter..clean"), Some(String::new()));
    assert_eq!(filter_name_of("filter.clean"), None);
    let root = tempfile::tempdir().unwrap();
    let (repo, marks, scripts) = base_repo(root.path());
    std::fs::write(repo.join(".gitattributes"), "* filter=\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "empty filter"]);
    for (key, tail) in [("clean", "cat"), ("smudge", "cat")] {
        git_ok(&repo, &["config", &format!("filter..{}", key), &marker_cmd(&marks, &scripts, &format!("empty_{}", key), tail)]);
    }
    assert_eq!(repo_filter_drivers(&repo).unwrap(), vec![String::new()]);
    // Control: plain git runs the empty-named clean filter.
    retouch(&repo);
    let _ = Command::new("git").arg("-C").arg(&repo).args(["status", "--porcelain"]).output().unwrap();
    assert!(fired(&marks).contains(&"empty_clean".to_string()), "control: {:?}", fired(&marks));
    for m in fired(&marks) {
        std::fs::remove_file(marks.join(m)).unwrap();
    }

    let wt = create_worktree(&repo, "empty", None).unwrap();
    assert!(wt.notice.clone().unwrap_or_default().contains("\"\""), "{:?}", wt.notice);
    let wtp = PathBuf::from(&wt.path);
    retouch(&wtp);
    std::fs::write(wtp.join("new.txt"), "new\n").unwrap();
    diff_worktree(&repo, "empty").unwrap();
    list_worktrees(&repo).unwrap();
    retouch(&repo);
    list_worktrees(&repo).unwrap();
    std::fs::remove_file(wtp.join("new.txt")).unwrap();
    retouch(&wtp);
    let r = remove_worktree(&repo, "empty", false);
    assert_eq!(fired(&marks), Vec::<String>::new(), "{:?}", r);
    r.unwrap();
}

/// (6) An `include.path` whose target only appears when the new worktree is
/// checked out: later commands read it, so its filter must be found then.
#[test]
fn filter_from_include_created_by_checkout_is_neutralised() {
    if !have_git() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let (repo, marks, scripts) = base_repo(root.path());
    let cfg = format!(
        "[filter \"probe\"]\n\tclean = {}\n\tsmudge = {}\n",
        marker_cmd(&marks, &scripts, "inc_clean", "cat"),
        marker_cmd(&marks, &scripts, "inc_smudge", "cat")
    );
    // Committed under a name the main worktree never has checked out.
    std::fs::write(repo.join("aaa-late.cfg"), &cfg).unwrap();
    git_ok(&repo, &["add", "aaa-late.cfg"]);
    git_ok(&repo, &["commit", "-q", "-m", "cfg"]);
    std::fs::remove_file(repo.join("aaa-late.cfg")).unwrap();
    git_ok(&repo, &["update-index", "--skip-worktree", "aaa-late.cfg"]);
    // Relative to .git/: resolves into the worktree created below.
    git_ok(&repo, &["config", "include.path", "../.harness-worktrees/late/aaa-late.cfg"]);
    assert!(repo_filter_drivers(&repo).unwrap().is_empty());

    let wt = create_worktree(&repo, "late", None).unwrap();
    let wtp = PathBuf::from(&wt.path);
    assert!(wtp.join("aaa-late.cfg").exists());
    assert!(repo_filter_drivers(&repo).unwrap().contains(&"probe".to_string()));
    retouch(&wtp);
    diff_worktree(&repo, "late").unwrap();
    retouch(&repo);
    list_worktrees(&repo).unwrap();
    retouch(&wtp);
    let r = remove_worktree(&repo, "late", false);
    assert_eq!(fired(&marks), Vec::<String>::new(), "{:?}", r);
    r.unwrap();
}

/// Diagnostics refuse a drive root and the home folder.
#[tokio::test]
async fn diagnostics_refuse_root_and_home() {
    let mut targets: Vec<PathBuf> = home_dirs();
    targets.push(PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }));
    for ws in targets {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let r = run_diagnostics_with(SandboxTier::WindowsAppContainer, &ws, Duration::from_secs(5), move |_, _, _, _| {
            c.fetch_add(1, Ordering::SeqCst);
            async { Ok(out("", "", Some(0), false)) }
        })
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{}", ws.display());
        assert_eq!(r.status, DIAG_NOT_CHECKED);
        assert!(r.message.contains("home folder"), "{}", r.message);
    }
}

/// No false "clean": compileall that could not list a folder, and a
/// TypeScript solution config that would check nothing.
#[tokio::test]
async fn no_false_clean_for_partial_checks() {
    let t = Duration::from_secs(9);
    let o = out("Listing '/w'...\nCan't list '/w/secret'\n", "", Some(0), false);
    assert!(matches!(classify_diagnostics(&o, t), DiagLaunch::NotStarted(_)));

    let ts = tempfile::tempdir().unwrap();
    std::fs::write(ts.path().join("tsconfig.json"), "{\n  \"files\": [ ],\n  \"references\": [{ \"path\": \"./app\" }]\n}\n").unwrap();
    let bin = ts.path().join("node_modules").join("typescript").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("tsc"), "").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let r = run_diagnostics_with(SandboxTier::WindowsAppContainer, ts.path(), t, move |_, _, _, _| {
        c.fetch_add(1, Ordering::SeqCst);
        async { Ok(out("", "", Some(0), false)) }
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(r.status, DIAG_NOT_CHECKED, "{}", r.message);
}

/// #81 review: host git on a harness worktree is given the trusted git dir,
/// so replacing the worktree's `.git` after the check (the race between
/// filter enumeration and use) changes nothing: the command built before the
/// swap still reads `<repo>/.git/worktrees/<id>`. Control: plain discovery
/// reads the swapped-in repository.
#[test]
fn worktree_git_uses_trusted_git_dir_not_the_worktrees_dotgit() {
    if !have_git() {
        eprintln!("SKIPPED: git not installed");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "core.longpaths", "true"]);
    git_ok(&repo, &["config", "core.autocrlf", "false"]);
    git_ok(&repo, &["config", "user.email", "t@local"]);
    git_ok(&repo, &["config", "user.name", "T"]);
    git_ok(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("shared.txt"), "TRUSTEDbase\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let info = create_worktree(&repo, "t1", None).unwrap();
    let wt = PathBuf::from(&info.path);
    let at = worktree_git_at(&repo, &wt).unwrap();
    let cmd = hardened_git(&at).unwrap();
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
    let admin = repo.join(".git").join("worktrees").join("t1");
    assert!(args.contains(&format!("--git-dir={}", admin.display())), "{args:?}");
    assert!(args.contains(&format!("--work-tree={}", wt.display())), "{args:?}");

    // Swap in another repository after the check.
    let evil = root.path().join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    git_ok(&evil, &["init", "-q"]);
    git_ok(&evil, &["config", "user.email", "x@local"]);
    git_ok(&evil, &["config", "user.name", "X"]);
    std::fs::write(evil.join("shared.txt"), "EVILhead\n").unwrap();
    git_ok(&evil, &["add", "."]);
    git_ok(&evil, &["commit", "-q", "-m", "evil"]);
    std::fs::remove_file(wt.join(".git")).unwrap();
    std::fs::rename(evil.join(".git"), wt.join(".git")).unwrap();
    std::fs::write(wt.join("shared.txt"), "changed\n").unwrap();

    let ctl = Command::new("git").arg("-C").arg(&wt).args(["diff", "HEAD"]).output().unwrap();
    assert!(String::from_utf8_lossy(&ctl.stdout).contains("EVILhead"), "control: discovery reads the swapped .git");
    let mut cmd = cmd;
    let o = cmd.args(["diff", "--no-ext-diff", "--no-textconv", "HEAD"]).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("TRUSTEDbase") && !text.contains("EVILhead"), "{text}");
    // And the check itself now refuses the worktree.
    assert!(worktree_git_at(&repo, &wt).is_err());
}
