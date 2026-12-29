//! An agent writes over a file only as it last read it. Requests go through the
//! sandbox as an agent sends them; a test "at the write" runs the effect of an
//! approved request, after the look made before the owner is asked.

use super::*;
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

fn writes(actor: &str, path: &str, text: &str) -> ToolExecRequest {
    request("s1", actor, "file_write", &format!("{path}\n{text}"))
}

fn edits(actor: &str, path: &str, old: &str, new: &str) -> ToolExecRequest {
    let command = serde_json::json!({ "path": path, "old_string": old, "new_string": new, "replace_all": false });
    request("s1", actor, "file_edit", &command.to_string())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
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

    /// The request as it arrives.
    async fn run(&self, req: &ToolExecRequest, approval_id: Option<&str>) -> ToolExecResult {
        execute_sandboxed_tool_granted(&self.db, &self.ws, req, None, approval_id).await.unwrap()
    }

    /// At the write: the effect of an approved request.
    async fn effect(&self, req: &ToolExecRequest) -> ToolExecResult {
        perform_effect(&self.db, &self.ws, req, active_sandbox_tier(), "WorkspaceWrite", &persisted_command(req), None, None)
            .await
            .unwrap()
    }

    async fn read_as(&self, session: &str, actor: &str, path: &str) {
        let r = self.run(&request(session, actor, "file_read", path), None).await;
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
    }

    async fn read(&self, actor: &str, path: &str) {
        self.read_as("s1", actor, path).await;
    }

    /// Ask for the request and have the owner approve it; the approval's id.
    async fn approved(&self, req: &ToolExecRequest) -> String {
        let asked = self.run(req, None).await;
        assert_eq!(asked.status, "approval_required", "{}", asked.reason);
        let id = asked.approval.unwrap()["id"].as_str().unwrap().to_string();
        let row = self.approval(&id);
        self.db.decide_approval(row["code"].as_str().unwrap(), "approved", "owner", None).unwrap();
        id
    }

    fn approval(&self, id: &str) -> serde_json::Value {
        self.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id).unwrap()
    }
}

// 1
#[tokio::test]
async fn a_file_that_was_not_read_is_not_written_over_and_nobody_is_asked() {
    let e = env();
    e.put("a.txt", "theirs\n");
    let r = e.run(&writes("agent:a", "a.txt", "mine\n"), None).await;
    assert_eq!(r.status, "blocked_not_read", "{}", r.reason);
    assert!(r.reason.starts_with("a.txt already exists"), "{}", r.reason);
    assert_eq!(e.get("a.txt"), "theirs\n");
    assert!(e.db.list_approvals().unwrap().is_empty(), "the owner was asked");
}

// 2
#[tokio::test]
async fn a_change_after_approval_stops_the_write_and_keeps_the_approval() {
    let e = env();
    e.put("a.txt", "base\n");
    e.read("agent:a", "a.txt").await;
    let write = writes("agent:a", "a.txt", "mine\n");
    let id = e.approved(&write).await;
    e.put("a.txt", "theirs\n");

    let r = e.run(&write, Some(&id)).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert_eq!(r.reason, "a.txt changed since you read it. Read it again, then try again. Nothing was changed.");
    assert_eq!(e.get("a.txt"), "theirs\n");
    assert!(e.approval(&id)["consumed_at"].is_null(), "the approval was used up");

    // Read again, the approval covers the approved text and no other.
    e.read("agent:a", "a.txt").await;
    let other = e.run(&writes("agent:a", "a.txt", "something else\n"), Some(&id)).await;
    assert_eq!(other.status, "approval_required", "{}", other.reason);
    assert_eq!(e.get("a.txt"), "theirs\n");
    let r = e.run(&write, Some(&id)).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "mine\n");
}

// 3
#[tokio::test]
async fn at_the_write_a_changed_file_stays_as_it_is() {
    let e = env();
    e.put("a.txt", "base\n");
    e.read("agent:a", "a.txt").await;
    e.put("a.txt", "theirs\n");
    let r = e.effect(&writes("agent:a", "a.txt", "mine\n")).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "theirs\n");
}

// 4
#[tokio::test]
async fn at_the_write_a_file_that_appeared_stays_as_it_is() {
    let e = env();
    let write = writes("agent:a", "a.txt", "mine\n");
    assert_eq!(e.run(&write, None).await.status, "approval_required");
    e.put("a.txt", "theirs\n");
    let r = e.effect(&write).await;
    assert_eq!(r.status, "blocked_not_read", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "theirs\n");
}

// 5
#[test]
fn of_two_approved_writes_at_once_exactly_one_is_made() {
    let e = env();
    e.put("a.txt", "base\n");
    let approved: Vec<(ToolExecRequest, String)> = runtime().block_on(async {
        let mut all = Vec::new();
        for (actor, text) in [("agent:a", "from a\n"), ("agent:b", "from b\n")] {
            e.read(actor, "a.txt").await;
            let write = writes(actor, "a.txt", text);
            let id = e.approved(&write).await;
            all.push((write, id));
        }
        all
    });
    git_guard::pause::watch(&git_guard::resolve_for_write(&e.ws, "a.txt").unwrap());
    let results: Vec<ToolExecResult> = std::thread::scope(|s| {
        let running: Vec<_> = approved
            .iter()
            .map(|(write, id)| {
                let e = &e;
                s.spawn(move || runtime().block_on(e.run(write, Some(id))))
            })
            .collect();
        running.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut statuses: Vec<&str> = results.iter().map(|r| r.status.as_str()).collect();
    statuses.sort_unstable();
    assert_eq!(statuses, ["blocked_file_changed", "executed"]);
    let now = e.get("a.txt");
    assert!(now == "from a\n" || now == "from b\n", "{now:?}");
}

// 6
#[test]
fn of_two_edits_at_once_none_is_lost_without_an_answer() {
    let e = env();
    e.put("a.txt", "one\ntwo\n");
    git_guard::pause::watch(&git_guard::resolve_for_write(&e.ws, "a.txt").unwrap());
    let wanted = [("one", "first"), ("two", "second")];
    let results: Vec<ToolExecResult> = std::thread::scope(|s| {
        let running: Vec<_> = wanted
            .iter()
            .map(|(old, new)| {
                let e = &e;
                s.spawn(move || runtime().block_on(e.effect(&edits("agent:a", "a.txt", old, new))))
            })
            .collect();
        running.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let now = e.get("a.txt");
    assert!(results.iter().any(|r| r.status == "executed"));
    for (r, (_, new)) in results.iter().zip(wanted) {
        if r.status == "executed" {
            assert!(now.contains(new), "{new} was lost: {now:?}");
        } else {
            assert!(r.reason.contains("changed while it was being edited"), "{}", r.reason);
        }
    }
}

// 7
#[tokio::test]
async fn a_read_counts_only_for_the_agent_and_chat_that_made_it() {
    let e = env();
    e.put("a.txt", "base\n");
    e.read("agent:a", "a.txt").await;
    // Another agent, the same name in another chat, and a helper.
    for (session, actor) in [("s1", "agent:b"), ("s2", "agent:a"), ("s1", "agent:sub:1")] {
        let r = e.run(&request(session, actor, "file_write", "a.txt\nmine\n"), None).await;
        assert_eq!(r.status, "blocked_not_read", "{session} {actor}: {}", r.reason);
    }
    let r = e.run(&writes("agent:a", "a.txt", "mine\n"), None).await;
    assert_eq!(r.status, "approval_required", "{}", r.reason);
}

// 8
#[tokio::test]
async fn an_agent_writes_again_after_its_own_write_or_an_edit_of_what_it_read() {
    let e = env();
    e.put("a.txt", "base\n");
    e.read("agent:a", "a.txt").await;
    for text in ["second\n", "third\n"] {
        let r = e.effect(&writes("agent:a", "a.txt", text)).await;
        assert_eq!(r.status, "executed", "{}", r.reason);
        assert_eq!(e.get("a.txt"), text);
    }

    e.put("b.txt", "one\n");
    e.read("agent:a", "b.txt").await;
    assert_eq!(e.effect(&edits("agent:a", "b.txt", "one", "two")).await.status, "executed");
    let r = e.effect(&writes("agent:a", "b.txt", "three\n")).await;
    assert_eq!(r.status, "executed", "{}", r.reason);

    e.put("c.txt", "one\n");
    assert_eq!(e.effect(&edits("agent:a", "c.txt", "one", "two")).await.status, "executed");
    let r = e.effect(&writes("agent:a", "c.txt", "three\n")).await;
    assert_eq!(r.status, "blocked_not_read", "{}", r.reason);
    assert_eq!(e.get("c.txt"), "two\n");

    // Read, then changed by someone else: neither a write nor an edit of it.
    e.put("d.txt", "one\nkept\n");
    e.read("agent:a", "d.txt").await;
    e.put("d.txt", "one\ntheirs\n");
    let r = e.effect(&edits("agent:a", "d.txt", "one", "two")).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    let r = e.effect(&writes("agent:a", "d.txt", "mine\n")).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert_eq!(e.get("d.txt"), "one\ntheirs\n");
}

// 18
#[tokio::test]
async fn a_file_changed_since_the_read_is_not_edited_and_nobody_is_asked() {
    let e = env();
    e.put("a.txt", "one\nkept\n");
    e.read("agent:a", "a.txt").await;
    e.put("a.txt", "one\ntheirs\n");
    let r = e.run(&edits("agent:a", "a.txt", "one", "two"), None).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert_eq!(r.reason, "a.txt changed since you read it. Read it again, then try again. Nothing was changed.");
    assert_eq!(e.get("a.txt"), "one\ntheirs\n");
    assert!(e.db.list_approvals().unwrap().is_empty(), "the owner was asked");
}

// 19
#[tokio::test]
async fn a_change_after_the_owners_yes_stops_the_edit() {
    let e = env();
    e.put("a.txt", "one\nkept\n");
    e.read("agent:a", "a.txt").await;
    let edit = edits("agent:a", "a.txt", "one", "two");
    let id = e.approved(&edit).await;
    e.put("a.txt", "one\ntheirs\n");

    let r = e.run(&edit, Some(&id)).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert!(e.approval(&id)["consumed_at"].is_null(), "the approval was used up");
    // And at the write, for a change made after that first look.
    let r = e.effect(&edit).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "one\ntheirs\n");
    // The same when the text the edit names is gone, or now stands twice.
    for text in ["theirs\n", "one\none\n"] {
        e.put("a.txt", text);
        let r = e.effect(&edit).await;
        assert_eq!(r.status, "blocked_file_changed", "{text:?}: {}", r.reason);
        assert_eq!(e.get("a.txt"), text);
    }
}

// 20
#[tokio::test]
async fn an_edit_by_one_agent_stops_anothers_until_it_reads_again() {
    let e = env();
    e.put("a.txt", "one\ntwo\n");
    e.read("agent:a", "a.txt").await;
    e.read("agent:b", "a.txt").await;
    let r = e.effect(&edits("agent:a", "a.txt", "one", "first")).await;
    assert_eq!(r.status, "executed", "{}", r.reason);

    let stale = edits("agent:b", "a.txt", "two", "second");
    let r = e.run(&stale, None).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    let r = e.effect(&stale).await;
    assert_eq!(r.status, "blocked_file_changed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "first\ntwo\n");

    e.read("agent:b", "a.txt").await;
    let r = e.effect(&stale).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "first\nsecond\n");
}

// 21
#[tokio::test]
async fn an_agent_edits_twice_in_a_row() {
    let e = env();
    e.put("a.txt", "one\ntwo\n");
    e.read("agent:a", "a.txt").await;
    for (old, new) in [("one", "first"), ("two", "second")] {
        let r = e.effect(&edits("agent:a", "a.txt", old, new)).await;
        assert_eq!(r.status, "executed", "{}", r.reason);
    }
    let r = e.run(&edits("agent:a", "a.txt", "first", "third"), None).await;
    assert_eq!(r.status, "approval_required", "{}", r.reason);
}

fn dir_link(link: &Path, target: &Path) {
    // `cmd` reads `/` as the start of a switch.
    let (link, target): (PathBuf, PathBuf) = (link.components().collect(), target.components().collect());
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(&link).arg(&target).output().unwrap();
        assert!(st.status.success(), "could not create the junction: {}", String::from_utf8_lossy(&st.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

// 9
#[tokio::test]
async fn other_spellings_of_a_path_are_the_same_file() {
    let e = env();
    e.put("d/a.txt", "one\n");
    dir_link(&e.ws.join("j"), &e.ws.join("d"));
    let absolute = e.ws.join("d").join("a.txt").to_string_lossy().into_owned();
    let mut spellings = vec!["d/../d/a.txt".to_string(), absolute, "j/a.txt".to_string()];
    if cfg!(windows) {
        spellings.push("D\\A.TXT".into());
        spellings.push("d/a.txt::$DATA".into());
    }
    if cfg!(target_os = "macos") {
        spellings.push("D/A.TXT".into());
    }
    for path in &spellings {
        e.put("d/a.txt", "one\n");
        e.read("agent:a", "d/a.txt").await;
        let r = e.effect(&writes("agent:a", path, "two\n")).await;
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
        assert_eq!(e.get("d/a.txt"), "two\n", "{path}");

        e.put("d/a.txt", "three\n");
        let asked = e.run(&writes("agent:a", path, "four\n"), None).await;
        assert_eq!(asked.status, "blocked_file_changed", "{path}: {}", asked.reason);
        let r = e.effect(&writes("agent:a", path, "four\n")).await;
        assert_eq!(r.status, "blocked_file_changed", "{path}: {}", r.reason);
        assert_eq!(e.get("d/a.txt"), "three\n", "{path}");
    }
    // A new file made under a stream spelling is the same file afterwards.
    if cfg!(windows) {
        for (path, text) in [("n.txt::$DATA", "one\n"), ("n.txt", "two\n")] {
            let r = e.effect(&writes("agent:a", path, text)).await;
            assert_eq!(r.status, "executed", "{path}: {}", r.reason);
            assert_eq!(e.get("n.txt"), text, "{path}");
        }
    }
}

// 10
#[tokio::test]
async fn the_owner_writes_without_reading() {
    let e = env();
    e.put("a.txt", "base\n");
    let write = writes("owner", "a.txt", "mine\n");
    let asked = e.run(&write, None).await;
    assert_eq!(asked.status, "approval_required", "{}", asked.reason);
    let r = e.effect(&write).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "mine\n");
}

// 11
#[tokio::test]
async fn a_file_that_is_gone_since_the_read_is_written_again() {
    let e = env();
    e.put("a.txt", "base\n");
    e.read("agent:a", "a.txt").await;
    std::fs::remove_file(e.ws.join("a.txt")).unwrap();
    let write = writes("agent:a", "a.txt", "mine\n");
    assert_eq!(e.run(&write, None).await.status, "approval_required");
    let r = e.effect(&write).await;
    assert_eq!(r.status, "executed", "{}", r.reason);
    assert_eq!(e.get("a.txt"), "mine\n");
}

// 12
#[tokio::test]
async fn the_oldest_read_is_forgotten_and_has_to_be_made_again() {
    let e = env();
    for i in 0..=MAX_PER_AGENT {
        e.put(&format!("f{i}"), "base\n");
        e.read("agent:many", &format!("f{i}")).await;
    }
    let r = e.run(&writes("agent:many", "f0", "mine\n"), None).await;
    assert_eq!(r.status, "blocked_not_read", "{}", r.reason);
    let r = e.run(&writes("agent:many", "f1", "mine\n"), None).await;
    assert_eq!(r.status, "approval_required", "{}", r.reason);
}

// 13
#[cfg(unix)]
#[test]
fn a_named_pipe_is_answered_without_waiting() {
    use std::os::unix::ffi::OsStrExt;
    let e = env();
    let name = std::ffi::CString::new(e.ws.join("pipe").as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (done, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let target = git_guard::resolve_for_write(&e.ws, "pipe").unwrap();
        use crate::sandbox::project_files::{place, Missing};
        let looked = match place(&e.ws, "pipe", Missing::Leave, &|_| Ok(())) {
            Ok(found) => git_guard::hash_now(&found).is_err(),
            Err(why) => why.to_string().contains("not an ordinary file"),
        };
        let owner = runtime().block_on(e.effect(&writes("owner", "pipe", "mine\n"))).status;
        let agent = writes("agent:a", "pipe", "mine\n");
        note(&agent, &target, b"seen");
        let read_before = runtime().block_on(e.effect(&agent)).status;
        done.send((looked, owner, read_before)).unwrap();
    });
    let (looked, owner, read_before) = answered.recv_timeout(std::time::Duration::from_secs(5)).expect("waited on the pipe");
    assert!(looked, "the pipe was read");
    assert_eq!((owner.as_str(), read_before.as_str()), ("error", "error"));
}

// 14
#[tokio::test]
async fn a_failed_read_a_search_and_a_command_are_not_reading() {
    let e = env();
    std::fs::write(e.ws.join("bin"), [0xff, 0xfe, 0x00]).unwrap();
    let r = e.run(&request("s1", "agent:a", "file_read", "bin"), None).await;
    assert_eq!(r.status, "error", "{}", r.reason);

    e.put("s.txt", "needle\n");
    let search = serde_json::json!({ "query": "needle", "root": null, "case_sensitive": true, "max_matches": null });
    let r = e.effect(&request("s1", "agent:a", "file_search", &search.to_string())).await;
    assert!(r.stdout.contains("needle"), "{}", r.reason);
    e.effect(&request("s1", "agent:a", "shell_exec", "cat s.txt")).await;

    for path in ["bin", "s.txt"] {
        let r = e.run(&writes("agent:a", path, "mine\n"), None).await;
        assert_eq!(r.status, "blocked_not_read", "{path}: {}", r.reason);
    }
}

// 15
mod router {
    use super::env;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use serde_json::{json, Value};
    use std::sync::{Arc, RwLock};
    use tower::ServiceExt;

    const ROOT: &str = "rootSENTINELseenfilestoken0123456789abcdef";

    fn app(data_dir: &std::path::Path) -> Router {
        // Agents are refused on hosts without an OS sandbox; the file tools
        // used here never use it.
        if !crate::sandbox::active_sandbox_tier().filesystem_confined {
            let mut tier = crate::sandbox::fallback_tier_for_test();
            tier.filesystem_confined = true;
            crate::sandbox::set_tier_override_for_test(Some(tier));
        }
        std::fs::write(data_dir.join("auth-token"), format!("{ROOT}\n")).unwrap();
        let mut cfg = crate::config::GatewayConfig::default();
        cfg.data_dir = data_dir.to_path_buf();
        cfg.db_path = data_dir.join("harness.db");
        cfg.auth_token = ROOT.into();
        crate::api::build_router(crate::api::AppState {
            db: crate::db::Database::open(&cfg.db_path).unwrap(),
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
            config: cfg,
            vault: crate::providers::SecretVault::default(),
            warm_pool: crate::runtime::WarmPool::new(1),
            discovery: Arc::new(RwLock::new(None)),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: crate::fleet::FleetState::default(),
            agents: crate::agents::AgentState::default(),
            messaging: crate::messaging::MessagingState::default(),
            blackboard: crate::blackboard::BlackboardState::default(),
            offline: crate::offline::OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        })
    }

    async fn post(app: &Router, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn call(tool: &str, args: Value, actor: &str, mode: &str) -> Value {
        json!({"tool": tool, "args": args, "session_id": "s1", "actor": actor,
            "source_trust": "agent", "sandbox_mode": mode, "approval_policy": "granular"})
    }

    /// A helper works in the same folder as its parent. Who read a file comes
    /// from the token, whatever name the request gives.
    #[tokio::test]
    async fn who_read_a_file_comes_from_the_token() {
        let e = env();
        let data_dir = e.ws.parent().unwrap().join("data");
        let workspace = data_dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("shared.txt"), "base\n").unwrap();
        let app = app(&data_dir);

        let issue = json!({ "agent_id": "lead", "session_id": "s1", "max_sandbox_mode": "workspace_write",
            "caps": ["tools.call", "sandbox.exec", "agents.delegate"], "max_depth": 1 });
        let (status, v) = post(&app, "/api/principals/agents", ROOT, issue).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        let lead = v["token"].as_str().unwrap().to_string();
        let delegate = json!({ "caps": ["tools.call", "sandbox.exec"], "max_sandbox_mode": "workspace_write" });
        let (status, v) = post(&app, "/api/principals/agents/delegate", &lead, delegate).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        let helper = v["token"].as_str().unwrap().to_string();

        let read = call("read", json!({"path": "shared.txt"}), "x", "read_only");
        let (_, v) = post(&app, "/api/tools/call", &lead, read.clone()).await;
        assert_eq!(v["status"], "executed", "{v}");

        let write = |actor: &str| call("write", json!({"path": "shared.txt", "content": "mine\n"}), actor, "workspace_write");
        let legacy = |actor: &str| {
            json!({"session_id": "s1", "actor": actor, "tool_name": "file_write", "command": "shared.txt\nmine\n",
                "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular"})
        };
        for actor in ["agent:lead", "owner"] {
            let (_, v) = post(&app, "/api/tools/call", &helper, write(actor)).await;
            assert_eq!(v["status"], "blocked_not_read", "{actor}: {v}");
            let (_, v) = post(&app, "/api/sandbox/exec", &helper, legacy(actor)).await;
            assert_eq!(v["status"], "blocked_not_read", "{actor}: {v}");
        }
        // The parent's own read counts, under whatever name the body gives.
        let (_, v) = post(&app, "/api/tools/call", &lead, write("agent:nobody")).await;
        assert_eq!(v["status"], "approval_required", "{v}");
        // The helper reads for itself.
        let (_, v) = post(&app, "/api/tools/call", &helper, read).await;
        assert_eq!(v["status"], "executed", "{v}");
        let (_, v) = post(&app, "/api/tools/call", &helper, write("x")).await;
        assert_eq!(v["status"], "approval_required", "{v}");
    }
}

// 17
#[test]
fn a_writer_that_panicked_does_not_stop_the_next() {
    let writer = std::thread::spawn(|| {
        let _turn = git_guard::turn();
        panic!("a writer that stops half way, on purpose");
    });
    assert!(writer.join().is_err());
    drop(git_guard::turn());
}

// 16
#[test]
fn both_refusals_have_a_failure_type() {
    for status in ["blocked_not_read", "blocked_file_changed"] {
        assert_eq!(crate::failure_mining::taxonomy::audit_type("file_write", status), Some("gate_file"), "{status}");
    }
}
