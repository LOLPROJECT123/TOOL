//! GateLog acceptance tests (#50): journal-before-effect, secret redaction
//! on every persisted/returned surface, and SHA-256 approval binding.

use super::{approve_for, req_for};
use crate::db::Database;
use crate::sandbox::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

const CRASH_CMD: &str = "out.txt\npayload-once";

/// Runs only as the child process of the crash test below.
#[tokio::test]
async fn journal_crash_child() {
    let Ok(db_path) = std::env::var("HARNESS_TEST_CHILD_DB") else { return };
    let ws = PathBuf::from(std::env::var("HARNESS_TEST_CHILD_WS").unwrap());
    let db = Database::open(Path::new(&db_path)).unwrap();
    let req = req_for("crash", "file_write", SandboxMode::WorkspaceWrite, CRASH_CMD, Some("CRASH1"));
    let step = EffectStep { run_id: "run-crash", step_index: 0 };
    let _ = execute_sandboxed_tool_at(&db, &ws, &req, Some(step)).await;
}

/// Acceptance 1: a real child process commits the intent, performs the
/// effect and is killed before `done`. Replay is indeterminate and the
/// effect is not performed again.
#[tokio::test]
async fn killed_after_effect_replays_indeterminate_and_never_reruns() {
    if std::env::var("HARNESS_TEST_CHILD_DB").is_ok() {
        return;
    }
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db_path = dir.path().join("gl.db");
    let marker = dir.path().join("effect.marker");
    {
        let db = Database::open(&db_path).unwrap();
        approve_for(&db, &ws, "crash", "file_write", SandboxMode::WorkspaceWrite, CRASH_CMD, "CRASH1");
    }

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["sandbox::tests::gatelog::journal_crash_child", "--exact", "--nocapture", "--test-threads=1"])
        .env("HARNESS_TEST_CHILD_DB", &db_path)
        .env("HARNESS_TEST_CHILD_WS", &ws)
        .env("HARNESS_TEST_HANG_BEFORE_DONE", &marker)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !marker.exists() {
        if let Some(st) = child.try_wait().unwrap() {
            panic!("child exited before performing the effect: {:?}", st);
        }
        assert!(start.elapsed() < Duration::from_secs(120), "child never reached the effect");
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();

    let db = Database::open(&db_path).unwrap();
    let entry = db.journal_get("run-crash", 0).unwrap().expect("intent committed before effect");
    assert_eq!(entry.state, "intent");
    assert!(entry.approval_id.is_some());
    // The effect happened once (by the killed child).
    assert_eq!(std::fs::read_to_string(ws.join("out.txt")).unwrap(), "payload-once");
    std::fs::write(ws.join("out.txt"), "tampered").unwrap();

    let step = EffectStep { run_id: "run-crash", step_index: 0 };
    for code in [Some("CRASH1"), None] {
        let req = req_for("crash", "file_write", SandboxMode::WorkspaceWrite, CRASH_CMD, code);
        let replay = execute_sandboxed_tool_at(&db, &ws, &req, Some(step)).await.unwrap();
        assert_eq!(replay.status, "indeterminate", "{}", replay.reason);
    }
    // Never re-run: the file still holds what we wrote after the crash.
    assert_eq!(std::fs::read_to_string(ws.join("out.txt")).unwrap(), "tampered");
    assert_eq!(db.list_journal().unwrap().len(), 1);
}

/// If GateLog cannot record a step's outcome after the effect, the caller is
/// told (reason), an audit row `gatelog_unrecorded` is written, the row stays
/// `intent` (so a replay is indeterminate), and nothing claims it was
/// recorded. Forced with a trigger on the real database file.
#[tokio::test]
async fn unrecorded_outcome_is_reported_to_the_caller() {
    if std::env::var("HARNESS_TEST_CHILD_DB").is_ok() {
        return;
    }
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db_path = dir.path().join("gl.db");
    let db = Database::open(&db_path).unwrap();
    let cmd = "out.txt\nwritten";
    approve_for(&db, &ws, "nf", "file_write", SandboxMode::WorkspaceWrite, cmd, "NOFIN1");
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute_batch("CREATE TRIGGER t_break BEFORE UPDATE ON effect_journal BEGIN SELECT RAISE(ABORT, 'forced test failure: disk full'); END;")
        .unwrap();
    let req = req_for("nf", "file_write", SandboxMode::WorkspaceWrite, cmd, Some("NOFIN1"));
    let step = EffectStep { run_id: "run-nofin", step_index: 0 };
    let r = execute_sandboxed_tool_at(&db, &ws, &req, Some(step)).await.unwrap();
    assert_eq!(r.status, "executed", "{}", r.reason);
    assert!(r.reason.contains(GATELOG_UNRECORDED_NOTE), "caller not told: {}", r.reason);
    assert!(r.reason.contains("forced test failure"), "{}", r.reason);
    assert_eq!(std::fs::read_to_string(ws.join("out.txt")).unwrap(), "written");
    assert_eq!(db.journal_get("run-nofin", 0).unwrap().unwrap().state, "intent");
    assert!(db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "gatelog_unrecorded"));
    // Replay never re-runs it.
    std::fs::write(ws.join("out.txt"), "after").unwrap();
    let again = execute_sandboxed_tool_at(&db, &ws, &req, Some(step)).await.unwrap();
    assert_eq!(again.status, "indeterminate", "{}", again.reason);
    assert_eq!(std::fs::read_to_string(ws.join("out.txt")).unwrap(), "after");
}

const SENT_KEY: &str = "sk-sentinelPROVIDERKEY0123456789abcdefXYZ";
const SENT_TOKEN: &str = "harness-sentinel-token-QQ9988776655";

fn assert_no_sentinel(what: &str, text: &str) {
    assert!(!text.contains(SENT_KEY), "provider key sentinel leaked into {}: {}", what, text);
    assert!(!text.contains(SENT_TOKEN), "HARNESS_TOKEN sentinel leaked into {}: {}", what, text);
}

/// Acceptance 2a: host helper processes (git, cargo diagnostics) get a
/// scrubbed environment, and the toolchains still work under it.
#[test]
fn host_helper_env_drops_secrets_and_toolchains_still_run() {
    let mut vars: Vec<(String, String)> = std::env::vars().collect();
    vars.push(("OPENAI_API_KEY".into(), SENT_KEY.into()));
    vars.push(("ANTHROPIC_API_KEY".into(), SENT_KEY.into()));
    vars.push(("HARNESS_TOKEN".into(), SENT_TOKEN.into()));
    let env = scrubbed_host_env(vars);
    assert!(env.iter().any(|(k, _)| k.eq_ignore_ascii_case("PATH")));
    assert_no_sentinel("scrubbed env", &format!("{:?}", env));

    // A real child built the same way prints no sentinel.
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/D", "/C", "set"]);
        c
    } else {
        std::process::Command::new("env")
    };
    let out = cmd.env_clear().envs(env).output().unwrap();
    assert!(out.status.success());
    assert_no_sentinel("child env", &String::from_utf8_lossy(&out.stdout));

    for tool in ["git", "cargo"] {
        let st = scrubbed_host_command(tool).arg("--version").output().unwrap();
        assert!(st.status.success(), "{} failed under scrubbed env: {}", tool, String::from_utf8_lossy(&st.stderr));
    }
}

/// Acceptance 2b: sentinel secrets (inside a file_write payload and a shell
/// argument) never reach the audit log, approvals, journal, or returned output.
#[tokio::test]
async fn secrets_absent_from_audit_approvals_journal_and_output() {
    register_secret_value(SENT_KEY);
    register_secret_value(SENT_TOKEN);
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("s.db")).unwrap();
    let cmd = format!("cfg.env\nOPENAI_API_KEY={}\nHARNESS_TOKEN={}", SENT_KEY, SENT_TOKEN);

    let first = execute_sandboxed_tool(&db, &ws, &req_for("sec", "file_write", SandboxMode::WorkspaceWrite, &cmd, None))
        .await
        .unwrap();
    assert_eq!(first.status, "approval_required");
    let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();
    let wrote = execute_sandboxed_tool(&db, &ws, &req_for("sec", "file_write", SandboxMode::WorkspaceWrite, &cmd, Some(&code)))
        .await
        .unwrap();
    assert_eq!(wrote.status, "executed", "{}", wrote.reason);
    let read = execute_sandboxed_tool(&db, &ws, &req_for("sec", "file_read", SandboxMode::ReadOnly, "cfg.env", None))
        .await
        .unwrap();
    assert_eq!(read.status, "executed");
    let echo_cmd = format!("echo {}", SENT_TOKEN);
    let echo = execute_sandboxed_tool(&db, &ws, &req_for("sec", "shell_exec", SandboxMode::WorkspaceWrite, &echo_cmd, None))
        .await
        .unwrap();

    for r in [&first, &wrote, &read, &echo] {
        assert_no_sentinel("tool result", &format!("{} {} {}", r.stdout, r.stderr, r.reason));
    }
    assert_no_sentinel("audit log", &serde_json::to_string(&db.list_audit_log().unwrap()).unwrap());
    assert_no_sentinel("approvals", &serde_json::to_string(&db.list_approvals().unwrap()).unwrap());
    assert_no_sentinel("journal", &serde_json::to_string(&db.list_journal().unwrap()).unwrap());
}

/// Acceptance 3: an approval for A cannot redeem B, or A in another
/// session, mode or workspace; it stays pending and no intent is written.
/// A then runs exactly once; a replay of the done step returns the stored
/// result without running again.
#[tokio::test]
async fn approval_hash_binds_session_tool_mode_workspace_and_command() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    let ws_other = dir.path().join("ws2");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&ws_other).unwrap();
    let db = Database::open(&dir.path().join("b.db")).unwrap();
    let a = "a.txt\nA";
    let mode = SandboxMode::WorkspaceWrite;

    let pending = execute_sandboxed_tool(&db, &ws, &req_for("s1", "file_write", mode.clone(), a, None)).await.unwrap();
    assert_eq!(pending.status, "approval_required");
    let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();

    let attempts: Vec<(&Path, ToolExecRequest)> = vec![
        (&ws, req_for("s1", "file_write", mode.clone(), "b.txt\nB", Some(&code))),
        (&ws, req_for("s2", "file_write", mode.clone(), a, Some(&code))),
        (&ws, req_for("s1", "file_write", SandboxMode::Container, a, Some(&code))),
        (&ws_other, req_for("s1", "file_write", mode.clone(), a, Some(&code))),
    ];
    for (w, req) in &attempts {
        let r = execute_sandboxed_tool(&db, w, req).await.unwrap();
        assert_eq!(r.status, "blocked_approval_mismatch", "{:?} {:?}", req.session_id, req.sandbox_mode);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending");
        assert!(db.list_journal().unwrap().is_empty(), "mismatch wrote a journal intent");
    }
    assert!(!ws.join("b.txt").exists() && !ws_other.join("a.txt").exists());

    let step = EffectStep { run_id: "run-a", step_index: 0 };
    let ok = execute_sandboxed_tool_at(&db, &ws, &req_for("s1", "file_write", mode.clone(), a, Some(&code)), Some(step))
        .await
        .unwrap();
    assert_eq!(ok.status, "executed", "{}", ok.reason);
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "A");
    std::fs::write(ws.join("a.txt"), "changed").unwrap();

    let replay = execute_sandboxed_tool_at(&db, &ws, &req_for("s1", "file_write", mode.clone(), a, None), Some(step))
        .await
        .unwrap();
    assert_eq!(replay.status, "executed");
    assert!(replay.reason.starts_with("Replayed"), "{}", replay.reason);
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "changed");

    let again = execute_sandboxed_tool(&db, &ws, &req_for("s1", "file_write", mode, a, Some(&code))).await.unwrap();
    assert_eq!(again.status, "approval_required", "a used code must not run A twice");
    let journal = db.list_journal().unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0]["state"], "done");
}
