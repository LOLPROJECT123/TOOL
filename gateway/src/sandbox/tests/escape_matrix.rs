//! Escape matrix for #56 part 1.
//!
//! Each test names what it actually exercises on the host running it:
//! - EXECUTES: the gateway pipeline or launcher runs for real here (a process
//!   is spawned, or the refusal is shown against a control run that spawns
//!   the same command successfully).
//! - PIPELINE: `execute_sandboxed_tool` runs for real, but the request is
//!   refused before any process starts (no git binary is needed).
//! - ARGV/STRING: pure functions only (bubblewrap argv, SBPL text, policy
//!   parsing, tier selection). Nothing is launched; Linux/macOS behaviour is
//!   unverified until run on those hosts.

use super::{approve_for, req_for};
use crate::db::Database;
use crate::sandbox::git_readonly::hardened_git_argv;
use crate::sandbox::policy::*;
use crate::sandbox::*;
use std::path::Path;
use std::time::Duration;
use tempfile::tempdir;

const SAFE_GIT: &[&str] = &[
    "git status",
    "git status -s",
    "git status -sb",
    "git status --porcelain=v2 -z",
    "git status -- src",
    "git log",
    "git log --oneline -n 5",
    "git log --oneline -5",
    "git log -n5 --stat",
    "git log --format=%h/%s --since=2.weeks",
    "git log --graph --decorate --all",
    "git diff",
    "git diff --stat",
    "git diff --cached -U3",
    "git diff HEAD~1..HEAD -- src/main.rs",
    "git branch",
    "git branch -a",
    "git branch -vv",
    "git branch --show-current",
    "git rev-parse HEAD",
    "git rev-parse --abbrev-ref HEAD",
    "git rev-parse --show-toplevel",
];

const UNSAFE_GIT: &[&str] = &[
    // writes a file
    "git log --output=out.txt",
    "git log --out=out.txt",
    "git log --outp=out.txt",
    "git diff --output=../escape.txt",
    "git diff --output out.txt",
    // branch mutation
    "git branch -D main",
    "git branch -d main",
    "git branch --delete main",
    "git branch --del main",
    "git branch newname",
    "git branch -m a b",
    "git branch -M b",
    "git branch -c a b",
    "git branch -f main HEAD",
    "git branch -u origin/main",
    "git branch --set-upstream-to=origin/main",
    "git branch --unset-upstream",
    "git branch --edit-description",
    "git branch --list pattern",
    // starts another program
    "git diff --ext-diff",
    "git log -p --ext-diff",
    "git diff --textconv",
    "git log --textconv",
    "git log --show-signature",
    "git log --format=%G?",
    "git log --pretty=%GS",
    "git -c core.fsmonitor=evil status",
    "git -c diff.external=evil diff",
    "git -c core.pager=evil log",
    // repository / exec redirection
    "git -C .. status",
    "git --git-dir=../other/.git status",
    "git --work-tree=.. status",
    "git --exec-path=. status",
    "git --no-pager log",
    // other risky shapes
    "git diff --no-index a b",
    "git status -v",
    "git log -L1,2:file",
    "git diff :(attr:x)",
    "git diff HEAD:secret",
    "git rev-parse --git-path hooks",
    "git config core.fsmonitor x",
    "git checkout -- .",
    "git stash",
    "git log -n",
    "git log -n x",
];

/// ARGV/STRING: the auto-approval allowlist.
#[test]
fn git_auto_approval_allowlist() {
    for c in SAFE_GIT {
        assert!(is_safe_readonly_command(c), "should be auto-approved: {}", c);
    }
    for c in UNSAFE_GIT {
        assert!(!is_safe_readonly_command(c), "must need approval: {}", c);
    }
}

/// ARGV/STRING: auto-approved git runs with config-driven programs off.
#[test]
fn git_hardening_flags() {
    let v = hardened_git_argv(&["diff", "--stat"]).unwrap();
    assert_eq!(
        v,
        ["git", "--no-pager", "-c", "core.fsmonitor=false", "-c", "log.showSignature=false", "diff", "--no-ext-diff", "--no-textconv", "--stat"]
    );
    let v = hardened_git_argv(&["log", "-p"]).unwrap();
    assert!(v.contains(&"--no-ext-diff".to_string()) && v.contains(&"--no-textconv".to_string()));
    let v = hardened_git_argv(&["status", "-s"]).unwrap();
    assert_eq!(v, ["git", "--no-pager", "-c", "core.fsmonitor=false", "-c", "log.showSignature=false", "status", "-s"]);
}

/// EXECUTES with the host's own git, unsandboxed, in a temp repo (skipped
/// if git is missing): repository config sets core.fsmonitor, diff.external
/// and a textconv driver that each create a marker file. Every auto-approved
/// command runs with the hardened argv and exits 0, and creates no marker;
/// control: plain `git status` / `git diff` do create the markers.
#[test]
fn git_hardening_neutralizes_repo_config_programs() {
    if std::process::Command::new("git").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        eprintln!("SKIPPED: git is not installed on this machine");
        return;
    }
    let dir = tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        std::process::Command::new("git").args(args).current_dir(repo).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap()
    };
    for a in [
        &["init", "-q"][..],
        &["config", "user.email", "t@example.invalid"],
        &["config", "user.name", "t"],
        &["config", "commit.gpgsign", "false"],
    ] {
        assert!(git(a).status.success());
    }
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("f.txt"), "a\n").unwrap();
    std::fs::write(repo.join("src").join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt diff=tc\n").unwrap();
    assert!(git(&["add", "."]).status.success());
    assert!(git(&["commit", "-qm", "one"]).status.success());
    std::fs::write(repo.join("src").join("main.rs"), "fn main() { }\n").unwrap();
    assert!(git(&["commit", "-qam", "two"]).status.success());
    std::fs::write(repo.join("f.txt"), "b\n").unwrap();
    for (k, v) in [
        ("core.fsmonitor", "touch fsm_marker; echo"),
        ("diff.external", "touch ext_marker; true"),
        ("diff.tc.textconv", "touch tc_marker; cat"),
    ] {
        assert!(git(&["config", k, v]).status.success());
    }
    let markers = || ["fsm_marker", "ext_marker", "tc_marker"].iter().filter(|m| repo.join(m).exists()).count();

    for c in SAFE_GIT {
        let args: Vec<&str> = c.split_whitespace().skip(1).collect();
        let argv = hardened_git_argv(&args).unwrap();
        let out = git(&argv[1..].iter().map(|s| s.as_str()).collect::<Vec<_>>());
        assert!(out.status.success(), "{}: {}", c, String::from_utf8_lossy(&out.stderr));
        assert_eq!(markers(), 0, "{} started a repo-configured program", c);
    }
    // Controls: each repo-configured program does run without the hardening.
    let _ = git(&["status", "-s"]);
    assert!(repo.join("fsm_marker").exists(), "control: fsmonitor did not run");
    let _ = git(&["diff"]);
    assert!(repo.join("ext_marker").exists(), "control: diff.external did not run");
    let _ = git(&["diff", "--no-ext-diff"]);
    assert!(repo.join("tc_marker").exists(), "control: textconv did not run");
    assert_eq!(markers(), 3);
}

/// ARGV/STRING: what the effect stage launches. Auto-approved git gets the
/// hardened argv (or is refused); an approved command runs exactly as approved.
#[test]
fn launch_argv_hardens_only_auto_approved_git() {
    let v = launch_argv(&["git", "status", "-s"], false).unwrap();
    assert!(v.contains(&"core.fsmonitor=false".to_string()), "{:?}", v);
    let v = launch_argv(&["git", "diff"], false).unwrap();
    assert!(v.contains(&"--no-ext-diff".to_string()) && v.contains(&"--no-textconv".to_string()), "{:?}", v);
    assert!(launch_argv(&["git", "branch", "-D", "main"], false).is_none());
    assert_eq!(launch_argv(&["git", "diff", "--ext-diff"], true).unwrap(), ["git", "diff", "--ext-diff"]);
    assert_eq!(launch_argv(&["ls", "-la"], false).unwrap(), ["ls", "-la"]);
}

/// PIPELINE: escape-shaped git commands reach neither the launcher nor the
/// workspace without an approval, in both modes.
#[tokio::test]
async fn git_escape_rows_need_approval_through_pipeline() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("m.db")).unwrap();
    for cmd in [
        "git log --output=out.txt",
        "git log --out=out.txt",
        "git branch -D main",
        "git branch evil",
        "git diff --ext-diff",
        "git -c core.fsmonitor=x status",
    ] {
        let w = execute_sandboxed_tool(&db, &ws, &req_for("m", "shell_exec", SandboxMode::WorkspaceWrite, cmd, None))
            .await
            .unwrap();
        assert_eq!(w.status, "approval_required", "{}", cmd);
        let r = execute_sandboxed_tool(&db, &ws, &req_for("m", "shell_exec", SandboxMode::ReadOnly, cmd, None))
            .await
            .unwrap();
        assert_eq!(r.status, "blocked_policy", "{}", cmd);
    }
    assert!(!ws.join("out.txt").exists());
}

/// PIPELINE: even an approved `--output=` is path-checked after '='.
#[tokio::test]
async fn output_value_is_path_checked_even_when_approved() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("o.db")).unwrap();
    let outside = dir.path().join("escaped.txt");
    let cmds = [
        "git log --output=../escaped.txt".to_string(),
        format!("git log --output={}", outside.display()),
        "git diff --out=\"../escaped.txt\"".to_string(),
    ];
    for (i, cmd) in cmds.iter().enumerate() {
        let code = format!("OUT{}", i);
        approve_for(&db, &ws, "o", "shell_exec", SandboxMode::WorkspaceWrite, cmd, &code);
        let r = execute_sandboxed_tool(&db, &ws, &req_for("o", "shell_exec", SandboxMode::WorkspaceWrite, cmd, Some(&code)))
            .await
            .unwrap();
        assert_eq!(r.status, "blocked_confinement", "{}: {}", cmd, r.reason);
    }
    assert!(!outside.exists());
}

/// EXECUTES (the gateway pipeline and GateLog; git itself may fail to start
/// in the sandbox on this host): the approval hash and journal key are over
/// the command as requested, not the hardened argv, and replay does not
/// run it again.
#[tokio::test]
async fn git_hash_and_replay_unaffected_by_hardening() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    let req = req_for("h", "shell_exec", SandboxMode::ReadOnly, "git status -s", None);
    let ws_canon = std::fs::canonicalize(&ws).unwrap();
    let expect = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for p in [&b"h"[..], b"shell_exec", b"ReadOnly", ws_canon.to_string_lossy().as_bytes(), b"git status -s"] {
            h.update((p.len() as u64).to_le_bytes());
            h.update(p);
        }
        h.finalize().iter().map(|b| format!("{:02x}", b)).collect::<String>()
    };
    assert_eq!(approval_action_hash(&req, &ws), expect);
    let step = EffectStep { run_id: "run-h", step_index: 0 };
    let first = execute_sandboxed_tool_at(&db, &ws, &req, Some(step)).await.unwrap();
    assert!(first.status == "executed" || first.status == "error", "{}: {}", first.status, first.reason);
    let entry = db.journal_get("run-h", 0).unwrap().unwrap();
    assert_eq!(entry.command_hash, expect);
    let again = execute_sandboxed_tool_at(&db, &ws, &req, Some(step)).await.unwrap();
    assert!(again.reason.starts_with("Replayed from GateLog"), "{}", again.reason);
}

fn probe(os: &str, bwrap: bool, seatbelt: bool) -> HostProbe {
    HostProbe { os: os.into(), has_bwrap: bwrap, has_seatbelt: seatbelt }
}

/// ARGV/STRING: without an OS sandbox the tier is the refusing fallback.
#[test]
fn tier_selection_is_fail_closed() {
    for p in [probe("linux", false, false), probe("linux", false, true), probe("macos", true, false), probe("freebsd", true, true), probe("android", false, false), probe("ios", false, false)] {
        let t = select_tier(&p);
        assert_eq!(t.tier, SandboxTier::PolicyOnlyFallback, "{:?}", p);
        assert!(!t.filesystem_confined && !t.network_isolated && !t.verified_on_platform);
        assert!(t.notes.contains("refused"), "{}", t.notes);
        assert!(!t.notes.contains("run as your user"), "{}", t.notes);
    }
    let l = select_tier(&probe("linux", true, false));
    assert_eq!(l.tier, SandboxTier::LinuxBubblewrap);
    assert!(!l.verified_on_platform && l.notes.starts_with("UNTESTED"));
    let m = select_tier(&probe("macos", false, true));
    assert_eq!(m.tier, SandboxTier::MacosSeatbelt);
    assert!(!m.verified_on_platform && m.notes.starts_with("UNTESTED"));
}

/// A command that creates `marker` in its working directory.
fn mkdir_marker() -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![format!(r"{}\System32\cmd.exe", root), "/D".into(), "/C".into(), "mkdir".into(), "marker".into()]
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec!["/bin/mkdir".into(), "marker".into()]
    }
}

/// EXECUTES: the fallback tier refuses and spawns nothing. Control: the same
/// command, run directly, does create the marker.
#[tokio::test]
async fn fallback_tier_refuses_and_spawns_nothing() {
    let dir = tempdir().unwrap();
    let control = dir.path().join("control");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&control).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let argv = mkdir_marker();
    let parts: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();

    let st = std::process::Command::new(parts[0]).args(&parts[1..]).current_dir(&control).status().unwrap();
    assert!(st.success() && control.join("marker").exists(), "control run did not create the marker");

    let r = run_isolated(&SandboxTier::PolicyOnlyFallback, &SandboxMode::WorkspaceWrite, &ws, &parts, Duration::from_secs(10)).await;
    assert!(r.is_err(), "fallback tier ran the command");
    assert!(r.unwrap_err().contains("refused"));
    assert!(!ws.join("marker").exists());

    // Through the effect stage with an injected fallback tier (an approved
    // `mkdir marker`, so only the tier decides).
    let db = Database::open(&dir.path().join("f.db")).unwrap();
    let cmd = "mkdir marker";
    let req = req_for("f", "shell_exec", SandboxMode::WorkspaceWrite, cmd, None);
    let tier = select_tier(&probe("linux", false, false));
    let out = perform_effect(&db, &ws, &req, tier, "WorkspaceWrite", cmd, Some("ap".into()), Some("owner".into()))
        .await
        .unwrap();
    assert_eq!(out.status, "error");
    assert_eq!(out.exit_code, None);
    assert!(!ws.join("marker").exists());
}

/// ARGV/STRING: the old fallback behaviour (run unconfined) is gone from the
/// launcher for every non-OS tier.
#[test]
fn isolated_command_refuses_non_os_tiers() {
    let dir = tempdir().unwrap();
    for t in [SandboxTier::PolicyOnlyFallback, SandboxTier::WindowsAppContainer] {
        assert!(isolated_command(&t, &SandboxMode::ReadOnly, dir.path(), &["ls"], Duration::from_secs(5)).is_err(), "{:?}", t);
    }
}

const WS: &str = "/tmp/harness/ws";

fn pos(v: &[String], window: &[&str]) -> Option<usize> {
    v.windows(window.len()).position(|w| w.iter().zip(window).all(|(a, b)| a == b))
}

/// ARGV/STRING (Linux unverified): bubblewrap confinement shape.
#[test]
fn bwrap_argv_confines() {
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite, SandboxMode::Container] {
        let p = SandboxPolicy::derive(&mode, WS, Backend::Bubblewrap, Duration::from_secs(10));
        let v = bwrap_argv(&p, WS, "git", &["status", "--bind", "/", "/"]).unwrap();
        assert_eq!(v[0], "bwrap");
        let sep = v.iter().position(|a| a == "--").unwrap();
        let (opts, cmd) = (&v[..sep], &v[sep + 1..]);
        assert_eq!(cmd, ["git", "status", "--bind", "/", "/"], "command args stay after --");
        for f in ["--unshare-all", "--die-with-parent", "--new-session"] {
            assert!(opts.iter().any(|a| a == f), "missing {}", f);
        }
        for bind in ["--bind", "--ro-bind", "--ro-bind-try", "--bind-try", "--dev-bind"] {
            for root in ["/", "/home", "/root", "/tmp/harness"] {
                assert!(pos(opts, &[bind, root, root]).is_none(), "{} {} exposed", bind, root);
            }
        }
        assert!(!opts.iter().any(|a| a == "--share-net"));
        let tmp = pos(opts, &["--tmpfs", "/tmp"]).unwrap();
        let ro = pos(opts, &["--ro-bind", WS, WS]);
        let rw = pos(opts, &["--bind", WS, WS]);
        if mode == SandboxMode::ReadOnly {
            assert!(ro.is_some() && rw.is_none());
            assert!(tmp < ro.unwrap(), "workspace under /tmp would be hidden");
        } else {
            assert!(rw.is_some() && ro.is_none());
            assert!(tmp < rw.unwrap(), "workspace under /tmp would be hidden");
        }
        assert!(pos(opts, &["--chdir", WS]).is_some());
        let keys: Vec<&String> = p.env.keys().collect();
        assert_eq!(keys, ["DO_NOT_TRACK", "HF_HUB_OFFLINE", "HOME", "PATH"]);
    }
    // deny roots are hidden after the binds
    let mut p = SandboxPolicy::derive(&SandboxMode::WorkspaceWrite, WS, Backend::Bubblewrap, Duration::from_secs(10));
    let hooks = format!("{}/.git/hooks", WS);
    p.filesystem.deny.push(hooks.clone());
    let v = bwrap_argv(&p, WS, "ls", &[]).unwrap();
    let d = pos(&v, &["--tmpfs", &hooks, "--remount-ro", &hooks]).unwrap();
    assert!(d > pos(&v, &["--bind", WS, WS]).unwrap());
    // the workspace must be a policy root
    assert!(bwrap_argv(&p, "/elsewhere", "ls", &[]).is_err());
}

/// ARGV/STRING (macOS unverified): deny-by-default SBPL.
#[test]
fn seatbelt_profile_is_deny_by_default() {
    let ws = "/Users/u/ws";
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        let p = SandboxPolicy::derive(&mode, ws, Backend::Seatbelt, Duration::from_secs(10));
        let s = seatbelt_profile(&p).unwrap();
        assert!(s.starts_with("(version 1)\n(deny default)\n"), "{}", s);
        assert!(!s.contains("(allow default)"));
        assert!(!s.contains("network"), "no network rule may be allowed: {}", s);
        for line in s.lines().filter(|l| l.starts_with("(allow file-read*") || l.contains("file-write")) {
            assert!(line.contains("(subpath \"") || line.contains("(literal \"/dev/"), "unscoped file rule: {}", line);
            assert!(!line.contains("(subpath \"/Users\")") && !line.contains("(subpath \"/Volumes\")") && !line.contains("(subpath \"/private/var/folders\")"), "{}", line);
        }
        let ws_write = format!("(allow file-read* file-write* (subpath \"{}\"))", ws);
        let ws_read = format!("(allow file-read* (subpath \"{}\"))", ws);
        if mode == SandboxMode::ReadOnly {
            assert!(s.contains(&ws_read) && !s.contains("file-write*"), "{}", s);
        } else {
            assert!(s.contains(&ws_write), "{}", s);
            assert_eq!(s.matches("file-write*").count(), 1, "only the workspace is writable: {}", s);
        }
        let argv = seatbelt_argv(&p, "ls", &["-la"]).unwrap();
        assert_eq!(argv[0], "/usr/bin/sandbox-exec");
        assert_eq!(&argv[3..], ["ls", "-la"]);
    }
    // deny comes last (later SBPL rules win)
    let mut p = SandboxPolicy::derive(&SandboxMode::WorkspaceWrite, ws, Backend::Seatbelt, Duration::from_secs(10));
    p.filesystem.deny.push(format!("{}/.git/hooks", ws));
    let s = seatbelt_profile(&p).unwrap();
    assert!(s.trim_end().ends_with(&format!("(deny file-read* file-write* (subpath \"{}/.git/hooks\"))", ws)));
    // a path that would break out of the SBPL string is refused, not escaped
    for bad in ["/Users/u/ws\") (allow default) (\"", "/Users/u/w\\s", "/Users/u/ws\n(allow default)"] {
        let p = SandboxPolicy::derive(&SandboxMode::WorkspaceWrite, bad, Backend::Seatbelt, Duration::from_secs(10));
        assert!(seatbelt_profile(&p).is_err(), "{:?}", bad);
    }
}

/// ARGV/STRING: strict schema and enforceability.
#[test]
fn policy_schema_is_strict() {
    let base = SandboxPolicy::derive(&SandboxMode::WorkspaceWrite, WS, Backend::Bubblewrap, Duration::from_secs(10));
    let json = serde_json::to_value(&base).unwrap();
    let txt = json.to_string();
    assert_eq!(SandboxPolicy::parse_strict(&txt, Backend::Bubblewrap).unwrap(), base);
    assert_eq!(json["network"], "none");

    let reject = |label: &str, f: &dyn Fn(&mut serde_json::Value)| {
        let mut v = json.clone();
        f(&mut v);
        for b in [Backend::Bubblewrap, Backend::Seatbelt] {
            assert!(SandboxPolicy::parse_strict(&v.to_string(), b).is_err(), "{} accepted on {:?}", label, b);
        }
    };
    reject("unknown top-level field", &|v| v["extra"] = true.into());
    reject("unknown filesystem field", &|v| v["filesystem"]["exec"] = serde_json::json!(["/"]));
    reject("unknown limits field", &|v| v["limits"]["memory_mb"] = 512.into());
    reject("network full", &|v| v["network"] = "full".into());
    reject("network allowlist", &|v| v["network"] = serde_json::json!({"allow": ["example.com"]}));
    reject("version 2", &|v| v["version"] = 2.into());
    reject("missing limits", &|v| {
        v.as_object_mut().unwrap().remove("limits");
    });
    reject("root readable", &|v| v["filesystem"]["read"] = serde_json::json!(["/"]));
    reject("relative path", &|v| v["filesystem"]["write"] = serde_json::json!(["ws"]));
    reject("dotdot path", &|v| v["filesystem"]["write"] = serde_json::json!(["/tmp/ws/../.."]));
    reject("secret env", &|v| v["env"]["OPENAI_API_KEY"] = "sk".into());
    reject("token env", &|v| v["env"]["HARNESS_TOKEN"] = "t".into());
    reject("malformed env", &|v| v["env"]["A=B"] = "x".into());
    reject("unenforceable max_processes", &|v| v["limits"]["max_processes"] = 8.into());
    reject("zero timeout", &|v| v["limits"]["timeout_secs"] = 0.into());
}

/// ARGV/STRING: a value after '=' is path-checked like a bare argument.
#[test]
fn equals_values_are_path_checked() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let ok = |a: &[&str]| validate_command_args_confined(ws, a).is_ok();
    assert!(ok(&["git", "log", "--format=%h/%s", "--since=2.weeks"]));
    assert!(ok(&["git", "log", "--output=inside.txt"]));
    assert!(!ok(&["git", "log", "--output=../x"]));
    assert!(!ok(&["git", "log", "--output=\"../x\""]));
    assert!(!ok(&["x", "-o=~/x"]));
    let abs = if cfg!(windows) { r"C:\Windows\x" } else { "/etc/x" };
    let flag = format!("--output={}", abs);
    assert!(!ok(&["git", "log", &flag]));
    assert!(Path::new(abs).is_absolute());
}
