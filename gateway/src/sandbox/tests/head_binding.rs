//! Approval hash v3 (#27): approvals are bound to the workspace HEAD.
//! A commit after approval makes the approval not match and nothing runs;
//! an unreadable HEAD in a repository is refused; non-repositories and
//! unborn branches get their own explicit markers.

use crate::db::{ApprovalOutcome, Database};
use crate::sandbox::*;
use crate::worktrees::{workspace_head, HeadState};
use chrono::Utc;
use std::path::Path;
use tempfile::tempdir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = scrubbed_host_command("git").arg("-C").arg(dir).args(args).output().expect("git installed");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init(dir: &Path, commit: bool) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "test@local"]);
    git(dir, &["config", "user.name", "Test"]);
    if commit {
        // No upkeep in the background from setting up: it would still be at work
        // while a test writes under `.git` by hand.
        std::fs::write(dir.join("base.txt"), "base.txt").unwrap();
        git(dir, &["add", "base.txt"]);
        git(dir, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "base.txt"]);
    }
}

fn commit_file(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), name).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", name]);
}

fn agent_write(file: &str) -> ToolExecRequest {
    ToolExecRequest {
        session_id: "s1".into(),
        actor: "agent:coder".into(),
        tool_name: "file_write".into(),
        command: format!("{} hello", file),
        source_trust: "agent".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: ApprovalPolicy::Granular,
        approval_code: None,
        approver: None,
    }
}

/// Agent asks, owner approves by code: returns the approval id.
async fn asked_and_approved(db: &Database, ws: &Path, req: &ToolExecRequest) -> String {
    let r = execute_sandboxed_tool_granted(db, ws, req, None, None).await.unwrap();
    assert_eq!(r.status, "approval_required", "{}", r.reason);
    let id = r.approval.unwrap()["id"].as_str().unwrap().to_string();
    let row = db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id.as_str()).unwrap();
    let code = row["code"].as_str().unwrap().to_string();
    assert!(matches!(db.decide_approval(&code, "approved", "owner", None).unwrap(), ApprovalOutcome::Decided(_)));
    id
}

fn summary_of(db: &Database, id: &str) -> String {
    db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id).unwrap()["action_summary"].as_str().unwrap().to_string()
}

/// Guard: a commit between approval and use changes the hash, so the
/// approval does not match, is not used up, and nothing runs. Without the
/// commit the same flow runs once. The summary shows the short HEAD.
#[tokio::test]
async fn a_commit_after_approval_runs_nothing() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    init(&ws, true);
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    let head = git(&ws, &["rev-parse", "HEAD"]);

    let req = agent_write("a.txt");
    let id = asked_and_approved(&db, &ws, &req).await;
    let summary = summary_of(&db, &id);
    assert!(summary.ends_with(&format!(" @ HEAD {} (commit only; uncommitted edits not bound)", &head[..12])), "{summary}");

    commit_file(&ws, "later.txt");
    let r = execute_sandboxed_tool_granted(&db, &ws, &req, None, Some(&id)).await.unwrap();
    assert_eq!(r.status, "approval_required", "{}", r.reason);
    assert!(r.reason.contains("different action"), "{}", r.reason);
    assert!(!ws.join("a.txt").exists(), "ran after HEAD moved");
    let row = db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert!(row["consumed_at"].is_null(), "{row}");

    // By code too (owner-style redeem): mismatch, code not used up.
    let mut owner = agent_write("c.txt");
    owner.actor = "owner".into();
    let r = execute_sandboxed_tool_granted(&db, &ws, &owner, None, None).await.unwrap();
    let cid = r.approval.unwrap()["id"].as_str().unwrap().to_string();
    let code = db.list_approvals().unwrap().into_iter().find(|a| a["id"] == cid.as_str()).unwrap()["code"].as_str().unwrap().to_string();
    commit_file(&ws, "even-later.txt");
    owner.approval_code = Some(code);
    let r = execute_sandboxed_tool_granted(&db, &ws, &owner, None, None).await.unwrap();
    assert_eq!(r.status, "blocked_approval_mismatch", "{}", r.reason);
    assert!(!ws.join("c.txt").exists());

    // Control: no commit in between, it runs once.
    let req = agent_write("b.txt");
    let id = asked_and_approved(&db, &ws, &req).await;
    let r = execute_sandboxed_tool_granted(&db, &ws, &req, None, Some(&id)).await.unwrap();
    assert_eq!(r.status, "executed", "{}", r.reason);
    assert!(ws.join("b.txt").exists());
}

/// Non-repository and unborn-branch workspaces get explicit, distinct
/// markers; the first commit in an unborn repository also invalidates an
/// approval given before it.
#[tokio::test]
async fn non_repo_and_unborn_have_explicit_markers() {
    let dir = tempdir().unwrap();
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert_eq!(workspace_head(&plain).unwrap(), HeadState::NotARepo);
    let fresh = dir.path().join("fresh");
    init(&fresh, false);
    let h = workspace_head(&fresh).unwrap();
    assert!(matches!(&h, HeadState::Unborn(r) if r.starts_with("refs/heads/")), "{h:?}");

    let req = agent_write("a.txt");
    let markers = ["no-git".to_string(), h.hash_marker(), "git:0123456789abcdef0123456789abcdef01234567".to_string()];
    let hashes: Vec<String> = markers.iter().map(|m| approval_action_hash_at(&req, &plain, m)).collect();
    assert!(hashes[0] != hashes[1] && hashes[1] != hashes[2] && hashes[0] != hashes[2]);

    let db = Database::open(&dir.path().join("h.db")).unwrap();
    let id = asked_and_approved(&db, &plain, &req).await;
    assert!(!summary_of(&db, &id).contains("@ HEAD"), "non-repo summary claims a HEAD");
    let id = asked_and_approved(&db, &fresh, &req).await;
    assert!(
        summary_of(&db, &id).ends_with(" @ HEAD (no commits yet) (commit only; uncommitted edits not bound)"),
        "{}",
        summary_of(&db, &id)
    );
    commit_file(&fresh, "first.txt");
    let r = execute_sandboxed_tool_granted(&db, &fresh, &req, None, Some(&id)).await.unwrap();
    assert_eq!(r.status, "approval_required", "{}", r.reason);
    assert!(!fresh.join("a.txt").exists());
}

/// Guard: a repository whose HEAD cannot be read is refused before any
/// approval or effect; so is a `.git` file this gateway did not make.
/// A broken `.git` never makes git read a parent folder's repository.
#[tokio::test]
async fn unreadable_head_is_refused() {
    let dir = tempdir().unwrap();
    // A parent repository with a commit, to catch a fallback to it.
    init(dir.path(), true);
    let ws = dir.path().join("ws");
    init(&ws, true);
    std::fs::write(ws.join(".git").join("HEAD"), "this is not a ref\n").unwrap();
    assert!(workspace_head(&ws).is_err(), "{:?}", workspace_head(&ws));
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    let r = execute_sandboxed_tool_granted(&db, &ws, &agent_write("x.txt"), None, None).await.unwrap();
    assert_eq!(r.status, "blocked_workspace_state", "{}", r.reason);
    assert!(db.list_approvals().unwrap().is_empty(), "an approval was created for an unreadable HEAD");
    assert!(!ws.join("x.txt").exists());

    // HEAD names a missing object (not unborn: the ref file exists but is garbage).
    let ws2 = dir.path().join("ws2");
    init(&ws2, true);
    let branch = git(&ws2, &["symbolic-ref", "HEAD"]);
    std::fs::write(ws2.join(".git").join(branch.replace('/', std::path::MAIN_SEPARATOR_STR)), "0000000000000000000000000000000000000001\n").unwrap();
    assert!(workspace_head(&ws2).is_err(), "{:?}", workspace_head(&ws2));

    let foreign = dir.path().join("foreign");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join(".git"), "gitdir: ../ws/.git\n").unwrap();
    let r = execute_sandboxed_tool_granted(&db, &foreign, &agent_write("y.txt"), None, None).await.unwrap();
    assert_eq!(r.status, "blocked_workspace_state", "{}", r.reason);
    assert!(!foreign.join("y.txt").exists());
}

/// Guard: sandbox approvals pending from before v3 are expired on upgrade
/// (they could never match again); approvals with other hashes stay.
#[test]
fn pending_v2_approvals_expire_on_upgrade() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("up.db");
    let exp = (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    let (sandbox, egress, unbound) = {
        let db = Database::open(&path).unwrap();
        let (a, _) = db.create_pending_requested_approval("s1", "file_write (WorkspaceWrite): a.txt [5 bytes]", Some("h-v2"), "medium", &exp, "owner").unwrap();
        let (b, _) = db.create_pending_requested_approval("egress-manifest", "Egress key use 'x'", Some("h-egress"), "high", &exp, "owner").unwrap();
        let (c, _) = db.create_pending_approval("s1", "shell_exec: echo legacy", "low", &exp).unwrap();
        db.with_conn(|c| {
            c.execute_batch("ALTER TABLE approvals DROP COLUMN workspace_head;")?;
            Ok(())
        })
        .unwrap();
        (a["id"].as_str().unwrap().to_string(), b["id"].as_str().unwrap().to_string(), c["id"].as_str().unwrap().to_string())
    };
    let db = Database::open(&path).unwrap();
    let status = |id: &str| db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id).unwrap()["status"].as_str().unwrap().to_string();
    assert_eq!(status(&sandbox), "expired");
    assert_eq!(status(&egress), "pending");
    assert_eq!(status(&unbound), "pending");
}
