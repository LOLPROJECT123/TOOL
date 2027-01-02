//! Another agent's claim on a file (#33) at the file tools: before the owner
//! is asked, and at the write.

use super::*;
use crate::agents::file_claims;
use crate::db::Database;
use crate::sandbox::*;
use tempfile::{tempdir, TempDir};

struct Env {
    ws: PathBuf,
    db: Database,
    _dir: TempDir,
}

fn env() -> Env {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    Env { _dir: dir, ws, db }
}

fn request(session: &str, actor: &str, tool: &str, command: &str) -> ToolExecRequest {
    ToolExecRequest {
        session_id: session.into(),
        actor: actor.into(),
        tool_name: tool.into(),
        command: command.into(),
        source_trust: "agent".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: ApprovalPolicy::Granular,
        approval_code: None,
        approver: None,
    }
}

fn writes(actor: &str, path: &str) -> ToolExecRequest {
    request("s1", actor, "file_write", &format!("{path}\nmine\n"))
}

fn edits(actor: &str, path: &str) -> ToolExecRequest {
    let command = serde_json::json!({ "path": path, "old_string": "base", "new_string": "mine", "replace_all": false });
    request("s1", actor, "file_edit", &command.to_string())
}

impl Env {
    fn put(&self, name: &str, text: &str) {
        let path = self.ws.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn get(&self, name: &str) -> String {
        std::fs::read_to_string(self.ws.join(name)).unwrap()
    }

    /// `agent:holder` of `session` claims the file, `ago` minutes in the past.
    fn claim(&self, session: &str, path: &str, ago: i64) {
        let (file, shown) = claimable(&self.ws, path).unwrap();
        file_claims::hold_for_test(&self.db, session, "holder", file, shown, chrono::Utc::now() - chrono::Duration::minutes(ago));
    }

    async fn run(&self, req: &ToolExecRequest) -> ToolExecResult {
        execute_sandboxed_tool_granted(&self.db, &self.ws, req, None, None).await.unwrap()
    }

    /// At the write: the effect of an approved request.
    async fn effect(&self, req: &ToolExecRequest) -> ToolExecResult {
        perform_effect(&self.db, &self.ws, req, active_sandbox_tier(), "WorkspaceWrite", &persisted_command(req), None, None)
            .await
            .unwrap()
    }

    async fn read(&self, actor: &str, path: &str) {
        let r = self.run(&request("s1", actor, "file_read", path)).await;
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
    }
}

fn refused(r: &ToolExecResult) {
    assert_eq!(r.status, "blocked_file_claimed", "{}", r.reason);
    assert!(r.reason.ends_with(" UTC. Nothing was changed."), "{}", r.reason);
}

#[tokio::test]
async fn another_agents_claim_stops_a_write_and_an_edit_before_the_owner_is_asked() {
    let e = env();
    e.put("src/a.txt", "base\n");
    e.claim("s1", "src/a.txt", 0);
    e.read("agent:other", "src/a.txt").await;
    for req in [writes("agent:other", "src/a.txt"), writes("agent:other", "./src/a.txt"), edits("agent:other", "src/a.txt")] {
        let r = e.run(&req).await;
        refused(&r);
        assert!(r.reason.starts_with("src/a.txt is claimed by another agent (holder) until "), "{}", r.reason);
    }
    assert!(e.db.list_approvals().unwrap().is_empty(), "the owner was asked");
    assert_eq!(e.get("src/a.txt"), "base\n");
}

#[tokio::test]
async fn another_agents_claim_stops_a_write_and_an_edit_at_the_write() {
    let e = env();
    e.put("a.txt", "base\n");
    e.read("agent:other", "a.txt").await;
    e.claim("s1", "a.txt", 0);
    for req in [writes("agent:other", "a.txt"), edits("agent:other", "a.txt")] {
        refused(&e.effect(&req).await);
    }
    assert_eq!(e.get("a.txt"), "base\n");
}

/// The claim arrives between an edit's read and its write.
#[tokio::test]
async fn a_claim_made_while_an_edit_is_worked_out_stops_it() {
    let e = env();
    e.put("a.txt", "base\n");
    let (file, shown) = claimable(&e.ws, "a.txt").unwrap();
    let db = e.db.clone();
    let mut left = Some((file, shown));
    let _hook = project_files::at_step(move |step, _| {
        if step == project_files::Step::Checked {
            if let Some((file, shown)) = left.take() {
                file_claims::hold_for_test(&db, "s1", "holder", file, shown, chrono::Utc::now());
            }
        }
    });
    refused(&e.effect(&edits("agent:other", "a.txt")).await);
    assert_eq!(e.get("a.txt"), "base\n");
}

#[tokio::test]
async fn a_claimed_file_that_is_not_there_is_not_made_nor_its_folders() {
    let e = env();
    e.claim("s1", "new/deep/b.txt", 0);
    let req = writes("agent:other", "new/deep/b.txt");
    refused(&e.run(&req).await);
    refused(&e.effect(&req).await);
    assert!(!e.ws.join("new").exists());
}

#[tokio::test]
async fn the_holder_the_owner_and_an_old_claim_are_not_held_back() {
    let e = env();
    for name in ["a.txt", "b.txt"] {
        e.put(name, "base\n");
    }
    e.claim("s1", "a.txt", 0);
    e.claim("s1", "b.txt", 60);
    e.read("agent:holder", "a.txt").await;
    let r = e.effect(&writes("agent:holder", "a.txt")).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
    e.put("a.txt", "base\n");
    let r = e.effect(&edits("owner:web", "a.txt")).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
    e.read("agent:other", "b.txt").await;
    let r = e.effect(&writes("agent:other", "b.txt")).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
}

#[tokio::test]
async fn another_chat_is_told_no_name() {
    let e = env();
    e.put("a.txt", "base\n");
    e.claim("elsewhere", "a.txt", 0);
    let r = e.run(&edits("agent:other", "a.txt")).await;
    refused(&r);
    assert!(r.reason.starts_with("a.txt is claimed by another agent until "), "{}", r.reason);
    assert!(!r.reason.contains("holder") && !r.reason.contains("elsewhere"), "{}", r.reason);
}

#[test]
fn one_file_is_claimed_under_one_name_and_only_a_file() {
    let e = env();
    e.put("src/a.txt", "x");
    let one = claimable(&e.ws, "src/a.txt").unwrap();
    assert_eq!(one.1, "src/a.txt");
    for other in ["./src/a.txt", "src/../src/a.txt"] {
        assert_eq!(claimable(&e.ws, other).unwrap().0, one.0, "{other}");
    }
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(claimable(&e.ws, "SRC/A.TXT").unwrap().0, one.0);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(e.ws.join("src/a.txt"), e.ws.join("link")).unwrap();
        assert_eq!(claimable(&e.ws, "link").unwrap().0, one.0);
    }
    assert!(claimable(&e.ws, "not/yet/there.txt").is_ok());
    for refused in ["src", "src/", ".", "", "../out.txt", ".git/config", "a/.git/x"] {
        assert!(claimable(&e.ws, refused).is_err(), "{refused:?}");
    }
}
