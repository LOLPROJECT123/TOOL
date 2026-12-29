//! Agent worktrees and device claims through the real router (auth
//! middleware, #99 agent tokens, the production tool routes). The PR
//! description lists the mutation run for each guard.

use super::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::Value;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELworktreetoken0123456789abcdef";

struct Env {
    data_dir: PathBuf,
    ws: PathBuf,
    db: Database,
    app: Router,
    _dir: tempfile::TempDir,
}

/// Same as `principal::tests`: agents are refused on hosts without an OS
/// sandbox, so the router tests label this thread as sandboxed. The
/// in-gateway file tools never use the OS sandbox; the shell test checks
/// the real tier first.
fn assume_sandboxed_host() {
    if !crate::sandbox::active_sandbox_tier().filesystem_confined {
        let mut t = crate::sandbox::fallback_tier_for_test();
        t.filesystem_confined = true;
        t.notes = "test override: labelled sandboxed for in-gateway file tools".into();
        crate::sandbox::set_tier_override_for_test(Some(t));
    }
}

fn state_for(data_dir: &Path) -> crate::api::AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.to_path_buf();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    crate::api::AppState {
        db: Database::open(&cfg.db_path).unwrap(),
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
    }
}

fn app_for(data_dir: &Path) -> (Database, Router) {
    let state = state_for(data_dir);
    let db = state.db.clone();
    (db, crate::api::build_router(state))
}

/// Env whose workspace is a git repo with one commit (`shared.txt` = "base").
fn env() -> Env {
    let e = env_plain();
    std::fs::create_dir_all(&e.ws).unwrap();
    init_repo(&e.ws);
    e
}

fn env_plain() -> Env {
    assume_sandboxed_host();
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    std::fs::write(data_dir.join("auth-token"), format!("{}\n", ROOT)).unwrap();
    let (db, app) = app_for(&data_dir);
    Env { ws: data_dir.join("workspace"), _dir: dir, data_dir, db, app }
}

fn git(dir: &Path, args: &[&str]) {
    let out = crate::sandbox::scrubbed_host_command("git").arg("-C").arg(dir).args(args).output().expect("git installed");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "test@local"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join("shared.txt"), "base\n").unwrap();
    git(dir, &["add", "."]);
    // No upkeep in the background from setting up (here and below): it would
    // still be at work while a test writes under `.git` or moves it.
    git(dir, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "initial"]);
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, String) {
    let mut b = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {}", t));
    }
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn j(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

const CAPS: &[&str] = &["tools.call", "sandbox.exec", "inbox.cards", "devices"];

/// Issue an agent token through the owner route: (token, principal id).
async fn agent(app: &Router, agent_id: &str, session: &str, caps: &[&str]) -> (String, String) {
    let (st, body) = call(
        app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": agent_id, "session_id": session, "caps": caps, "max_sandbox_mode": "workspace_write" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let v = j(&body);
    (v["token"].as_str().unwrap().to_string(), v["principal"]["id"].as_str().unwrap().to_string())
}

/// Owner forks a worktree for `pid`; returns (task_id, path).
async fn owner_fork(app: &Router, pid: &str) -> (String, PathBuf) {
    let (st, body) = call(app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({ "principal_id": pid }))).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let w = &j(&body)["worktree"];
    (w["task_id"].as_str().unwrap().to_string(), PathBuf::from(w["path"].as_str().unwrap()))
}

fn write_req(session: &str, file: &str, content: &str) -> Value {
    json!({
        "session_id": session,
        "actor": "x",
        "tool_name": "file_write",
        "command": format!("{} {}", file, content),
        "source_trust": "agent",
        "sandbox_mode": "workspace_write",
        "approval_policy": "granular",
    })
}

fn read_call(session: &str, path: &str) -> Value {
    json!({"tool": "read", "args": {"path": path}, "session_id": session, "actor": "x",
        "source_trust": "agent", "sandbox_mode": "read_only", "approval_policy": "granular"})
}

fn pending_code(db: &Database, approval_id: &str) -> String {
    db.list_approvals().unwrap().into_iter().find(|a| a["id"] == approval_id).unwrap()["code"].as_str().unwrap().to_string()
}

/// Agent asks, owner approves by code, agent retries with the id.
/// Returns the final response. The agent never sees the code.
async fn exec_with_approval(e: &Env, tok: &str, body: Value) -> Value {
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(tok), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    let v = j(&resp);
    if v["status"] != "approval_required" {
        return v;
    }
    let id = v["approval"]["id"].as_str().unwrap().to_string();
    let code = pending_code(&e.db, &id);
    assert!(!resp.contains(&code), "code leaked to the agent");
    let (st, r) = call(&e.app, "POST", &format!("/api/approvals/{}/decide", code), Some(ROOT), Some(json!({"decision": "approved"}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let mut retry = body;
    retry["approval_id"] = json!(id);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(tok), Some(retry)).await;
    assert!(!resp.contains(&code));
    j(&resp)
}

fn ws_entries(ws: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(ws)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n != ".harness-worktrees")
        .collect();
    v.sort();
    v
}

// ---------------------------------------------------------------------------

/// Guard: production caller. Two leased agents write the same filename
/// through `/api/sandbox/exec` (with owner approval by id, which binds the
/// workspace) and through `/api/tools/call`; each lands in its own fork and
/// the main workspace is untouched.
#[tokio::test]
async fn leased_agents_write_the_same_file_in_separate_forks() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tb, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (_, fa) = owner_fork(&e.app, &pa).await;
    let (_, fb) = owner_fork(&e.app, &pb).await;
    assert_ne!(fa, fb);
    assert!(fa.starts_with(e.ws.join(".harness-worktrees")));

    // An agent reads a file before it writes over it.
    for (token, session) in [(&ta, "s1"), (&tb, "s2")] {
        let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(token), Some(read_call(session, "shared.txt"))).await;
        assert_eq!(st, StatusCode::OK, "{resp}");
        assert_eq!(j(&resp)["status"], "executed", "{resp}");
    }

    let ra = exec_with_approval(&e, &ta, write_req("s1", "shared.txt", "from-alpha")).await;
    assert_eq!(ra["status"], "executed", "{ra}");
    let rb = exec_with_approval(&e, &tb, write_req("s2", "shared.txt", "from-beta")).await;
    assert_eq!(rb["status"], "executed", "{rb}");
    assert!(std::fs::read_to_string(fa.join("shared.txt")).unwrap().contains("from-alpha"));
    assert!(std::fs::read_to_string(fb.join("shared.txt")).unwrap().contains("from-beta"));
    assert_eq!(std::fs::read_to_string(e.ws.join("shared.txt")).unwrap(), "base\n", "main workspace untouched");

    // The approval is bound to A's worktree: the audit row and the reads agree.
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "shared.txt"))).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(resp.contains("from-alpha") && !resp.contains("from-beta"), "{resp}");
    let (_, resp) = call(&e.app, "POST", "/api/tools/call", Some(&tb), Some(read_call("s2", "shared.txt"))).await;
    assert!(resp.contains("from-beta") && !resp.contains("from-alpha"), "{resp}");

    // The owner still works in the main workspace.
    let (_, resp) = call(&e.app, "POST", "/api/tools/call", Some(ROOT), Some(read_call("o", "shared.txt"))).await;
    assert!(resp.contains("base") && !resp.contains("from-"), "{resp}");
}

/// Guard: an approval made for A in A's worktree is not usable after the
/// worktree changes (the approval binds the workspace path).
#[tokio::test]
async fn approval_is_bound_to_the_worktree() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    // Ask while A still works in the main workspace...
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ta), Some(write_req("s1", "x.txt", "1"))).await;
    let id = j(&resp)["approval"]["id"].as_str().unwrap().to_string();
    let code = pending_code(&e.db, &id);
    call(&e.app, "POST", &format!("/api/approvals/{}/decide", code), Some(ROOT), Some(json!({"decision": "approved"}))).await;
    // ...then the owner forks: the old approval does not apply to the fork.
    let (_, fa) = owner_fork(&e.app, &pa).await;
    let mut retry = write_req("s1", "x.txt", "1");
    retry["approval_id"] = json!(id);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ta), Some(retry)).await;
    assert_ne!(j(&resp)["status"], "executed", "{resp}");
    assert!(!fa.join("x.txt").exists() && !e.ws.join("x.txt").exists());
}

/// A leased agent cannot read another agent's fork with the file tools
/// (`..` or an absolute path) or with a shell command naming the path.
#[tokio::test]
async fn agent_cannot_read_another_fork_with_tools() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (_, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (_, fa) = owner_fork(&e.app, &pa).await;
    let (tb_id, fb) = owner_fork(&e.app, &pb).await;
    std::fs::write(fb.join("secret.txt"), "BSECRETvalue\n").unwrap();
    std::fs::write(fa.join("mine.txt"), "AOWNvalue\n").unwrap();

    let (_, ok) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "mine.txt"))).await;
    assert!(ok.contains("AOWNvalue"), "control: A reads its own file: {ok}");

    let abs = fb.join("secret.txt").to_string_lossy().to_string();
    let rel = format!("../{}/secret.txt", tb_id);
    std::fs::write(e.ws.join("main-only.txt"), "MAINvalue\n").unwrap();
    for p in [rel.as_str(), abs.as_str(), "../../main-only.txt"] {
        let (_, resp) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", p))).await;
        assert!(!resp.contains("BSECRETvalue") && !resp.contains("MAINvalue"), "{p}: {resp}");
        let mut legacy = write_req("s1", "", "");
        legacy["tool_name"] = json!("file_read");
        legacy["command"] = json!(p);
        legacy["sandbox_mode"] = json!("read_only");
        let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ta), Some(legacy)).await;
        assert!(!resp.contains("BSECRETvalue"), "{p}: {resp}");
        let shell = if cfg!(windows) { format!("type {}", p.replace('/', "\\")) } else { format!("cat {}", p) };
        let mut sh = write_req("s1", "", "");
        sh["tool_name"] = json!("shell_exec");
        sh["command"] = json!(shell);
        sh["sandbox_mode"] = json!("read_only");
        let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ta), Some(sh)).await;
        assert!(!resp.contains("BSECRETvalue"), "{p}: {resp}");
    }
}

/// The OS layer: a link inside A's fork that points at B's fork. The
/// command names only link-free arguments, so the path checks have nothing
/// to catch and only the OS sandbox stands in the way. A control run outside
/// the sandbox proves the command would read B's file.
#[tokio::test]
async fn os_sandbox_keeps_a_leased_agent_out_of_another_fork() {
    let tier = crate::sandbox::active_sandbox_tier();
    if !crate::sandbox::real_sandbox_or_skip("os_sandbox_keeps_a_leased_agent_out_of_another_fork") {
        return;
    }
    let e = env();
    crate::sandbox::register_protected_dir(&e.data_dir);
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (_, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (_, fa) = owner_fork(&e.app, &pa).await;
    let (_, fb) = owner_fork(&e.app, &pb).await;
    std::fs::write(fb.join("secret.txt"), "BSECRETvalue\n").unwrap();
    std::fs::write(fa.join("own.txt"), "BSECRETinsideA\n").unwrap();
    let link = fa.join("link");
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(&link).arg(&fb).output().unwrap();
        assert!(st.status.success(), "could not create the junction");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&fb, &link).unwrap();
    #[cfg(windows)]
    let (cmd, control): (&str, Vec<&str>) = ("findstr -s BSECRET *.txt", vec!["findstr", "-s", "BSECRET", "*.txt"]);
    // BSD grep (macOS) follows symbolic links under -R only with -S.
    #[cfg(all(unix, not(target_os = "macos")))]
    let (cmd, control): (&str, Vec<&str>) = ("grep -R BSECRET .", vec!["grep", "-R", "BSECRET", "."]);
    #[cfg(target_os = "macos")]
    let (cmd, control): (&str, Vec<&str>) = ("grep -R -S BSECRET .", vec!["grep", "-R", "-S", "BSECRET", "."]);
    let out = std::process::Command::new(control[0]).args(&control[1..]).current_dir(&fa).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("BSECRETvalue"), "control run (no sandbox) should read B's file");

    let mut body = write_req("s1", "", "");
    body["tool_name"] = json!("shell_exec");
    body["command"] = json!(cmd);
    let v = exec_with_approval(&e, &ta, body).await;
    #[cfg(windows)]
    let _ = std::fs::remove_dir(&link);
    #[cfg(unix)]
    let _ = std::fs::remove_file(&link);
    eprintln!("sandboxed run: tier={:?} {}", tier.tier, v);
    assert_eq!(v["status"], "executed", "{v}");
    let text = v.to_string();
    assert!(!text.contains("BSECRETvalue"), "sandboxed command read B's fork: {text}");
    assert!(text.contains("BSECRETinsideA"), "the search must have run inside A's fork: {text}");
}

/// The owner reads a copy's changes and applies what was shown.
#[tokio::test]
async fn the_owner_applies_a_copys_changes_over_the_routes() {
    let e = env();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tid, path) = owner_fork(&e.app, &pa).await;
    std::fs::write(path.join("added.txt"), "added\n").unwrap();
    let (st, body) = call(&e.app, "GET", &format!("/api/worktrees/agents/{}/changes", tid), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let apply = format!("/api/worktrees/agents/{}/apply", tid);
    let (st, resp) = call(&e.app, "POST", &apply, Some(ROOT), Some(json!({"hash": "another"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(!e.ws.join("added.txt").exists());
    let (st, resp) = call(&e.app, "POST", &apply, Some(ROOT), Some(json!({"hash": j(&body)["hash"]}))).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(std::fs::read_to_string(e.ws.join("added.txt")).unwrap(), "added\n");
}

/// Guard: fork, list and delete are owner-only (middleware allowlist and
/// `OwnerOnly`); identity fields in bodies are refused, not trusted.
#[tokio::test]
async fn agents_cannot_fork_list_or_delete_and_bodies_carry_no_identity() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tid, path) = owner_fork(&e.app, &pa).await;
    for (m, uri, body) in [
        ("POST", "/api/worktrees/agents/fork".to_string(), Some(json!({"principal_id": pa}))),
        ("GET", "/api/worktrees/agents".to_string(), None),
        ("DELETE", format!("/api/worktrees/agents/{}", tid), None),
        ("GET", format!("/api/worktrees/agents/{}/changes", tid), None),
        ("POST", format!("/api/worktrees/agents/{}/apply", tid), Some(json!({"hash": "x"}))),
    ] {
        let (st, resp) = call(&e.app, m, &uri, Some(&ta), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {resp}");
    }
    assert!(path.exists());
    // Owner bodies: unknown identity fields are rejected.
    let (_, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pb, "agent_id": "alpha"}))).await;
    assert!(st.is_client_error(), "{st}");
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pb, "session_id": "s1"}))).await;
    assert!(st.is_client_error(), "{st}");
    assert!(row_for(&e.db, &pb).unwrap().is_none());
    // Agent claim bodies: no agent_id / session_id / principal_id.
    for extra in ["agent_id", "session_id", "principal_id"] {
        let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&ta), Some(json!({"device_id": "gpu:0", extra: "beta"}))).await;
        assert!(st.is_client_error(), "{extra}: {st}");
    }
    assert!(list_claims(&e.db, now_unix()).unwrap().is_empty());
    // The owner lists and deletes.
    let (st, resp) = call(&e.app, "GET", "/api/worktrees/agents", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(j(&resp)["worktrees"][0]["task_id"], tid.as_str());
    let (st, resp) = call(&e.app, "DELETE", &format!("/api/worktrees/agents/{}", tid), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!path.exists());
    assert!(row_for(&e.db, &pa).unwrap().unwrap().removed_at.is_some());
    let (st, _) = call(&e.app, "DELETE", "/api/worktrees/agents/nope", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// Guard: delete keeps the record when git refuses (uncommitted changes)
/// and `?force=true` removes it.
#[tokio::test]
async fn delete_keeps_the_row_until_git_removes_the_worktree() {
    let e = env();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tid, path) = owner_fork(&e.app, &pa).await;
    std::fs::write(path.join("shared.txt"), "dirty\n").unwrap();
    let (st, resp) = call(&e.app, "DELETE", &format!("/api/worktrees/agents/{}", tid), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(path.exists() && row_for(&e.db, &pa).unwrap().is_some());
    let (st, resp) = call(&e.app, "DELETE", &format!("/api/worktrees/agents/{}?force=true", tid), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!path.exists() && row_for(&e.db, &pa).unwrap().unwrap().removed_at.is_some());
}

/// Guard: the lease is in the database, so it survives a restart.
#[tokio::test]
async fn lease_survives_reopening_the_database() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (_, fa) = owner_fork(&e.app, &pa).await;
    let (_, app2) = app_for(&e.data_dir);
    std::fs::write(fa.join("only-in-fork.txt"), "FORKvalue\n").unwrap();
    let (st, resp) = call(&app2, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "only-in-fork.txt"))).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(resp.contains("FORKvalue"), "{resp}");
}

/// Guard: only an active agent principal gets a fork; a revoked or expired
/// token is 401 on the tool routes.
#[tokio::test]
async fn revoked_or_expired_agents_get_no_fork() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{}", pa), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "shared.txt"))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pa}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{resp}");

    let (tb, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    e.db.with_conn(|c| {
        c.execute("UPDATE principals SET expires_at = ?1 WHERE id = ?2", params![now_unix() - 1, pb])?;
        Ok(())
    })
    .unwrap();
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&tb), Some(read_call("s2", "shared.txt"))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pb}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // An owner session id is not an agent.
    let (oid, _, _) = crate::principal::issue_owner_session(&e.db).unwrap();
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": oid}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(!e.ws.join(".harness-worktrees").exists(), "nothing was created");
}

/// Guard: a recorded worktree that is missing or tampered with is refused;
/// nothing is written to the main workspace (no fallback).
#[tokio::test]
async fn missing_or_forged_worktree_is_refused_without_fallback() {
    let e = env();
    let before = ws_entries(&e.ws);
    // Missing folder.
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (ta_id, fa) = owner_fork(&e.app, &pa).await;
    crate::worktrees::remove_worktree(&e.ws, &ta_id, true).unwrap();
    assert!(!fa.exists());
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ta), Some(write_req("s1", "leak.txt", "x"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "shared.txt"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(!resp.contains("base"), "{resp}");

    // Forged .git file pointing outside this workspace's git data.
    let (tb, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (_, fb) = owner_fork(&e.app, &pb).await;
    let elsewhere = e.data_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(fb.join(".git"), format!("gitdir: {}\n", elsewhere.display())).unwrap();
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tb), Some(write_req("s2", "leak.txt", "x"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    // .git replaced by a folder.
    std::fs::remove_file(fb.join(".git")).unwrap();
    std::fs::create_dir(fb.join(".git")).unwrap();
    let (st, _) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tb), Some(write_req("s2", "leak.txt", "x"))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Record pointing somewhere else.
    let (tc, pc) = agent(&e.app, "gamma", "s3", CAPS).await;
    owner_fork(&e.app, &pc).await;
    e.db.with_conn(|c| {
        c.execute("UPDATE agent_worktrees SET path = ?1 WHERE principal_id = ?2", params![e.ws.to_string_lossy(), pc])?;
        Ok(())
    })
    .unwrap();
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&tc), Some(read_call("s3", "shared.txt"))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    assert_eq!(ws_entries(&e.ws), before, "nothing written to the main workspace");
    assert!(!fb.join("leak.txt").exists());
    assert!(e.db.list_approvals().unwrap().is_empty(), "nothing reached the approval step");
}

/// Guard: device claims are held by the token's principal; another agent
/// can neither take nor release them until they expire.
#[tokio::test]
async fn device_claims_are_exclusive_and_owned_by_the_token() {
    let e = env_plain();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tb, _) = agent(&e.app, "beta", "s2", CAPS).await;
    let claim = |dev: &str| json!({"device_id": dev});
    let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&ta), Some(claim("gpu:0"))).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(j(&resp)["claim"]["principal_id"], pa.as_str());
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&tb), Some(claim("gpu:0"))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/release-device", Some(&tb), Some(claim("gpu:0"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(list_claims(&e.db, now_unix()).unwrap()[0].principal_id, pa);
    // The holder renews.
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&ta), Some(json!({"device_id": "gpu:0", "ttl_secs": 60}))).await;
    assert_eq!(st, StatusCode::OK);
    // After expiry B can claim.
    e.db.with_conn(|c| {
        c.execute("UPDATE device_claims SET expires_at = ?1", params![now_unix() - 1])?;
        Ok(())
    })
    .unwrap();
    let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&tb), Some(claim("gpu:0"))).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/release-device", Some(&ta), Some(claim("gpu:0"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/release-device", Some(&tb), Some(claim("gpu:0"))).await;
    assert_eq!(st, StatusCode::OK);
    // Capability required; owner is told to use an agent token; bad names refused.
    let (tn, _) = agent(&e.app, "nocap", "s3", &["tools.call"]).await;
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&tn), Some(claim("gpu:1"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(ROOT), Some(claim("gpu:1"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/claim-device", Some(&ta), Some(claim("gpu 0/../x"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Racing claims: exactly one wins.
    let mut tasks = Vec::new();
    for i in 0..6 {
        let (t, _) = agent(&e.app, &format!("r{i}"), &format!("rs{i}"), CAPS).await;
        let app = e.app.clone();
        tasks.push(tokio::spawn(async move { call(&app, "POST", "/api/worktrees/agents/claim-device", Some(&t), Some(json!({"device_id": "sim:1"}))).await.0 }));
    }
    let mut ok = 0;
    for t in tasks {
        if t.await.unwrap() == StatusCode::OK {
            ok += 1;
        }
    }
    assert_eq!(ok, 1);
}

/// Guard: fork refuses a workspace that is not its own repository, an
/// option-looking base_ref, and a linked `.harness-worktrees`.
#[tokio::test]
async fn fork_refuses_unsafe_workspaces_and_refs() {
    // Workspace without .git inside a parent repository (the data dir).
    let e = env_plain();
    init_repo(&e.data_dir);
    std::fs::create_dir_all(&e.ws).unwrap();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pa}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(!e.ws.join(".harness-worktrees").exists() && !e.data_dir.join(".harness-worktrees").exists());

    // base_ref that git would parse as an option.
    let e = env();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    for bad in ["--force", "-b", "--orphan=x", "", "HEAD; rm"] {
        let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pa, "base_ref": bad}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {resp}");
    }
    assert!(!e.ws.join(".harness-worktrees").exists());
    let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pa, "base_ref": "HEAD"}))).await;
    assert_eq!(st, StatusCode::CREATED, "{resp}");

    // .harness-worktrees is a link to another folder.
    let e = env();
    let outside = e.data_dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let link = e.ws.join(".harness-worktrees");
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
        assert!(st.status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (st, resp) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pa}))).await;
    #[cfg(windows)]
    let _ = std::fs::remove_dir(&link);
    #[cfg(unix)]
    let _ = std::fs::remove_file(&link);
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing created through the link");
}

/// Guard: forks go through #98's hardened `create_worktree`. A repository
/// with a post-checkout hook and a smudge filter leaves no marker; a control
/// run of plain `git worktree add` shows both would fire.
#[tokio::test]
async fn hooks_and_filters_in_the_repo_do_not_run() {
    let e = env();
    std::fs::write(e.ws.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    std::fs::write(e.ws.join("f.txt"), "content\n").unwrap();
    git(&e.ws, &["add", "."]);
    git(&e.ws, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "attrs"]);
    let m_filter = e.data_dir.join("filter-ran");
    let m_hook = e.data_dir.join("hook-ran");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    git(&e.ws, &["config", "filter.evil.smudge", &format!("touch '{}' && cat", fwd(&m_filter))]);
    let hook = e.ws.join(".git").join("hooks").join("post-checkout");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", fwd(&m_hook))).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Control: unhardened git runs both.
    let ctl = e.data_dir.join("control-wt");
    git(&e.ws, &["worktree", "add", "-q", "-b", "control", &ctl.to_string_lossy(), "HEAD"]);
    assert!(m_filter.exists() && m_hook.exists(), "control: plain git should run the filter and the hook");
    std::fs::remove_file(&m_filter).unwrap();
    std::fs::remove_file(&m_hook).unwrap();

    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (_, fa) = owner_fork(&e.app, &pa).await;
    assert!(fa.join("f.txt").exists());
    assert!(!m_filter.exists(), "smudge filter ran during fork");
    assert!(!m_hook.exists(), "post-checkout hook ran during fork");
}

/// Guard: `OwnerOnly` on the handlers themselves (defense in depth behind
/// the middleware allowlist). The routes are mounted without the auth
/// middleware and the request carries an agent principal.
#[tokio::test]
async fn owner_only_handlers_refuse_agents_without_the_middleware() {
    let e = env();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tid, path) = owner_fork(&e.app, &pa).await;
    let (_, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let state = state_for(&e.data_dir);
    let as_agent = crate::principal::Principal::Agent(crate::principal::AgentPrincipal {
        id: pb.clone(),
        agent_id: "beta".into(),
        session_id: "s2".into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let bare: Router = Router::new().nest("/api", routes()).with_state(state);
    for (m, uri, body) in [
        ("POST", "/api/worktrees/agents/fork".to_string(), json!({"principal_id": pb}).to_string()),
        ("GET", "/api/worktrees/agents".to_string(), String::new()),
        ("DELETE", format!("/api/worktrees/agents/{}", tid), String::new()),
    ] {
        let mut req = Request::builder().method(m).uri(&uri).header("content-type", "application/json").body(Body::from(body)).unwrap();
        req.extensions_mut().insert(as_agent.clone());
        let st = bare.clone().oneshot(req).await.unwrap().status();
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}");
    }
    assert!(path.exists() && row_for(&e.db, &pb).unwrap().is_none());
}

// ---------------------------------------------------------------------------
// Review fixes: delete tombstone, trusted git dir, tampered forks
// ---------------------------------------------------------------------------

fn make_dir_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(st.status.success(), "could not create the junction");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn del_uri(tid: &str, force: bool) -> String {
    format!("/api/worktrees/agents/{}{}", tid, if force { "?force=true" } else { "" })
}

/// Guard: deleting an agent's fork while its token is active does not send
/// it back to the main workspace: it is refused until the owner makes a new
/// copy (which then works) or revokes the token.
#[tokio::test]
async fn deleting_a_fork_keeps_the_agent_out_of_the_main_workspace() {
    let e = env();
    let before = ws_entries(&e.ws);
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    let (st, resp) = call(&e.app, "DELETE", &del_uri(&tid, false), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!fa.exists());
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "shared.txt"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(!resp.contains("base"), "{resp}");
    let (st, _) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ta), Some(write_req("s1", "leak.txt", "x"))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(ws_entries(&e.ws), before);
    assert!(e.db.list_approvals().unwrap().is_empty());
    // Deleting again is 404; the owner list still shows the tombstone.
    let (st, _) = call(&e.app, "DELETE", &del_uri(&tid, false), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (_, list) = call(&e.app, "GET", "/api/worktrees/agents", Some(ROOT), None).await;
    assert!(j(&list)["worktrees"][0]["removed_at"].is_i64(), "{list}");
    // A new copy works again, under a new name.
    let (tid2, fa2) = owner_fork(&e.app, &pa).await;
    assert_ne!(tid2, tid);
    std::fs::write(fa2.join("new.txt"), "NEWFORK\n").unwrap();
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "new.txt"))).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(resp.contains("NEWFORK"));
    // A second fork while one is live is refused.
    let (st, _) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({"principal_id": pa}))).await;
    assert_eq!(st, StatusCode::CONFLICT);
}

/// Guard: lease_path requires this task's own git dir, not another fork's.
#[tokio::test]
async fn a_fork_pointing_at_another_forks_git_data_is_refused() {
    let e = env();
    let (ta, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (_, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (_, fa) = owner_fork(&e.app, &pa).await;
    let (tb_id, _) = owner_fork(&e.app, &pb).await;
    let other = e.ws.join(".git").join("worktrees").join(&tb_id);
    assert!(other.is_dir());
    std::fs::write(fa.join(".git"), format!("gitdir: {}\n", other.display())).unwrap();
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&ta), Some(read_call("s1", "shared.txt"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
}

/// Guard: host-side git on a fork (legacy list and diff) never reads the
/// fork's own `.git`. A fork whose `.git` was replaced by another repository
/// is reported as not inspected, and nothing from that repository is shown.
/// (The review's race, a filter added between enumeration and use, cannot
/// be timed in a test; it is closed because the fork's `.git` is never read.)
#[tokio::test]
async fn host_git_never_reads_a_replaced_dotgit() {
    let e = env();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    // Another repository whose HEAD has different content.
    let evil = e.data_dir.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    git(&evil, &["init", "-q"]);
    git(&evil, &["config", "user.email", "x@local"]);
    git(&evil, &["config", "user.name", "X"]);
    std::fs::write(evil.join("shared.txt"), "EVILHEADcontent\n").unwrap();
    git(&evil, &["add", "."]);
    git(&evil, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "evil"]);
    std::fs::remove_file(fa.join(".git")).unwrap();
    std::fs::rename(evil.join(".git"), fa.join(".git")).unwrap();
    std::fs::write(fa.join("shared.txt"), "changed\n").unwrap();
    // Control: plain git in the fork now reads the other repository.
    let ctl = crate::sandbox::scrubbed_host_command("git").arg("-C").arg(&fa).args(["diff", "HEAD"]).output().unwrap();
    assert!(String::from_utf8_lossy(&ctl.stdout).contains("EVILHEADcontent"), "control: discovery reads the replaced .git");

    let q: String = e
        .ws
        .to_string_lossy()
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{:02X}", b) })
        .collect();
    let (st, resp) = call(&e.app, "GET", &format!("/api/worktrees/{}/diff?repo_path={}", tid, q), Some(ROOT), None).await;
    assert!(!st.is_success(), "{st} {resp}");
    assert!(!resp.contains("EVILHEADcontent"), "{resp}");
    let (st, resp) = call(&e.app, "GET", &format!("/api/worktrees?repo_path={}", q), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!resp.contains("EVILHEADcontent"), "{resp}");
    let entry = j(&resp)["worktrees"].as_array().unwrap().iter().find(|w| w["task_id"] == tid.as_str()).cloned().unwrap();
    assert!(entry["notice"].as_str().unwrap_or("").contains("not counted"), "{entry}");

    // With a good .git the trusted git dir is used: diff works.
    let (_, pb) = agent(&e.app, "beta", "s2", CAPS).await;
    let (tb, fb) = owner_fork(&e.app, &pb).await;
    std::fs::write(fb.join("shared.txt"), "betachange\n").unwrap();
    let (st, resp) = call(&e.app, "GET", &format!("/api/worktrees/{}/diff?repo_path={}", tb, q), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(resp.contains("betachange"), "{resp}");
}

/// Guard: a tampered fork can still be deleted (and then re-made): a `.git`
/// folder or link is replaced by the trusted `.git` file; a fork folder
/// replaced by a link is removed as a link, never followed; a folder already
/// gone is pruned. Files behind links survive.
#[tokio::test]
async fn tampered_or_missing_forks_can_be_deleted_and_remade() {
    let e = env();
    let outside = e.data_dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), "KEEP\n").unwrap();
    let (_, pa) = agent(&e.app, "alpha", "s1", CAPS).await;

    // 1) .git replaced by a folder.
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    std::fs::remove_file(fa.join(".git")).unwrap();
    std::fs::create_dir(fa.join(".git")).unwrap();
    std::fs::write(fa.join(".git").join("config"), "[core]\n").unwrap();
    let (st, resp) = call(&e.app, "DELETE", &del_uri(&tid, false), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!fa.exists());

    // 2) .git replaced by a link to a folder outside.
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    std::fs::remove_file(fa.join(".git")).unwrap();
    make_dir_link(&fa.join(".git"), &outside);
    let (st, resp) = call(&e.app, "DELETE", &del_uri(&tid, true), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!fa.exists());
    assert_eq!(std::fs::read_to_string(outside.join("keep.txt")).unwrap(), "KEEP\n", "link target untouched");

    // 3) The fork folder itself replaced by a link.
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    let parked = e.data_dir.join("parked");
    std::fs::rename(&fa, &parked).unwrap();
    make_dir_link(&fa, &outside);
    let (st, resp) = call(&e.app, "DELETE", &del_uri(&tid, true), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(std::fs::symlink_metadata(&fa).is_err(), "link removed");
    assert_eq!(std::fs::read_to_string(outside.join("keep.txt")).unwrap(), "KEEP\n", "link target untouched");
    assert!(!e.ws.join(".git").join("worktrees").join(&tid).exists(), "pruned");

    // 4) Folder already gone.
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    std::fs::remove_dir_all(&fa).unwrap();
    let (st, resp) = call(&e.app, "DELETE", &del_uri(&tid, false), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");

    // 5) .git rewritten as `gitdir:<admin>` (no space): passes our check,
    //    but git refuses it, so delete must rewrite it anyway.
    let (tid, fa) = owner_fork(&e.app, &pa).await;
    let admin = std::path::absolute(e.ws.join(".git").join("worktrees").join(&tid)).unwrap();
    std::fs::write(fa.join(".git"), format!("gitdir:{}\n", admin.to_string_lossy().replace('\\', "/"))).unwrap();
    assert!(crate::worktrees::worktree_git_at(&e.ws, &fa).is_ok(), "precondition: accepted by our check");
    let (st, resp) = call(&e.app, "DELETE", &del_uri(&tid, true), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!fa.exists());

    // And a new copy can be made after all of that.
    let (_, fa) = owner_fork(&e.app, &pa).await;
    assert!(fa.join("shared.txt").exists());
}

#[path = "route_tests.rs"]
mod route_tests;
